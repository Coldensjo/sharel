//! Capture sounds. The sounds are synthesized here (no audio assets to ship)
//! and played through whichever command-line player the system has, which
//! avoids linking an audio stack for three short clicks.

use std::{
    f32::consts::TAU,
    path::PathBuf,
    process::{Command, Stdio},
};

use crate::paths;

const SAMPLE_RATE: u32 = 44_100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    /// A camera shutter, for screenshots.
    Shutter,
    RecordStart,
    RecordStop,
}

impl Sound {
    fn file_name(self) -> &'static str {
        match self {
            Sound::Shutter => "shutter.wav",
            Sound::RecordStart => "record-start.wav",
            Sound::RecordStop => "record-stop.wav",
        }
    }

    fn samples(self) -> Vec<f32> {
        match self {
            Sound::Shutter => shutter(),
            Sound::RecordStart => chirp(&[587.33, 880.0]),
            Sound::RecordStop => chirp(&[880.0, 587.33]),
        }
    }
}

pub struct Player {
    /// Program and leading arguments, e.g. `["pw-play"]`.
    command: Option<Vec<String>>,
    directory: PathBuf,
}

impl Player {
    /// Finds a player and writes the sound files to the runtime directory.
    pub fn new() -> Player {
        let directory = paths::runtime_dir();
        let command = [
            vec!["pw-play"],
            vec!["paplay"],
            vec!["aplay", "-q"],
            vec!["ffplay", "-nodisp", "-autoexit", "-loglevel", "quiet"],
        ]
        .into_iter()
        .find(|candidate| paths::find_program(candidate[0]).is_some())
        .map(|candidate| candidate.into_iter().map(str::to_owned).collect());
        if command.is_none() {
            log::warn!("no audio player found (pw-play, paplay, aplay); sounds are off");
        }

        let player = Player { command, directory };
        if player.command.is_some() {
            if let Err(error) = player.write_files() {
                log::warn!("could not prepare sound files: {error}");
            }
        }
        player
    }

    fn write_files(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.directory)?;
        for sound in [Sound::Shutter, Sound::RecordStart, Sound::RecordStop] {
            std::fs::write(
                self.directory.join(sound.file_name()),
                wav(&sound.samples()),
            )?;
        }
        Ok(())
    }

    /// The player program in use, if one was found.
    pub fn program(&self) -> Option<&str> {
        self.command.as_ref().map(|command| command[0].as_str())
    }

    /// Starts playing and returns immediately.
    pub fn play(&self, sound: Sound) {
        let Some(command) = &self.command else {
            return;
        };
        let file = self.directory.join(sound.file_name());
        let mut process = Command::new(&command[0]);
        process
            .args(&command[1..])
            .arg(&file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match process.spawn() {
            // Reap the player when it finishes so it does not linger as a zombie.
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(error) => log::warn!("could not play {}: {error}", file.display()),
        }
    }
}

impl Default for Player {
    fn default() -> Self {
        Self::new()
    }
}

/// Deterministic white noise in `-1.0..1.0`.
struct Noise(u32);

impl Noise {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

/// Two mechanical clicks: the shutter opening, then closing with a thud.
fn shutter() -> Vec<f32> {
    let length = (SAMPLE_RATE as f32 * 0.17) as usize;
    let mut samples = vec![0.0f32; length];
    let mut noise = Noise(0x9e37_79b9);
    let mut add_click = |start_seconds: f32, decay_seconds: f32, gain: f32| {
        let start = (start_seconds * SAMPLE_RATE as f32) as usize;
        let mut low = 0.0f32;
        for (offset, sample) in samples[start..].iter_mut().enumerate() {
            let time = offset as f32 / SAMPLE_RATE as f32;
            let envelope = (-time / decay_seconds).exp();
            if envelope < 0.001 {
                break;
            }
            // Subtracting a smoothed copy leaves the crisp upper band.
            let white = noise.next();
            low += (white - low) * 0.18;
            *sample += (white - low) * envelope * gain;
        }
    };
    add_click(0.0, 0.006, 0.55);
    add_click(0.062, 0.014, 0.42);

    // Body of the closing click.
    let start = (0.062 * SAMPLE_RATE as f32) as usize;
    for (offset, sample) in samples[start..].iter_mut().enumerate() {
        let time = offset as f32 / SAMPLE_RATE as f32;
        *sample += (TAU * 170.0 * time).sin() * (-time / 0.022).exp() * 0.28;
    }
    samples
}

/// Short soft tones played one after another.
fn chirp(frequencies: &[f32]) -> Vec<f32> {
    let note = (SAMPLE_RATE as f32 * 0.075) as usize;
    let mut samples = Vec::with_capacity(note * frequencies.len());
    for frequency in frequencies {
        for index in 0..note {
            let time = index as f32 / SAMPLE_RATE as f32;
            let position = index as f32 / note as f32;
            // Quick fade in and a longer fade out avoid clicks at the seams.
            let envelope = (position / 0.08).min(1.0) * (1.0 - position).powf(1.5);
            samples.push((TAU * frequency * time).sin() * envelope * 0.32);
        }
    }
    samples
}

/// Encodes mono samples as a 16-bit PCM WAV file.
fn wav(samples: &[f32]) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // bytes per second
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_matches_its_data() {
        let samples = shutter();
        let bytes = wav(&samples);
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        let riff_size = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        let data_size = u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize;
        assert_eq!(riff_size, bytes.len() - 8);
        assert_eq!(data_size, samples.len() * 2);
        assert_eq!(bytes.len(), 44 + data_size);
    }

    #[test]
    fn sounds_are_short_audible_and_never_clip() {
        for sound in [Sound::Shutter, Sound::RecordStart, Sound::RecordStop] {
            let samples = sound.samples();
            let seconds = samples.len() as f32 / SAMPLE_RATE as f32;
            assert!((0.05..0.5).contains(&seconds), "{sound:?} lasts {seconds}s");
            let peak = samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
            assert!(peak > 0.1, "{sound:?} is nearly silent (peak {peak})");
            assert!(peak <= 1.0, "{sound:?} clips (peak {peak})");
            // Ends quietly, so playback does not finish on a pop.
            assert!(samples.last().unwrap().abs() < 0.02);
        }
    }

    #[test]
    fn start_and_stop_sounds_differ() {
        assert_ne!(Sound::RecordStart.samples(), Sound::RecordStop.samples());
    }
}
