//! Video recording through `ffmpeg`: frames go in raw over a pipe and come
//! out as an MP4 (or WebM where no H.264 encoder is installed).
//!
//! Frames arrive when the screen could be grabbed, which is not perfectly
//! regular, while the file plays at a fixed frame rate. The writer bridges
//! the two by repeating the latest frame into every slot of the timeline
//! that passes before the next one arrives, so the video runs exactly as
//! long as the recording did.

use std::{
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::OnceLock,
    thread::JoinHandle,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};

use crate::{bitmap::Bitmap, paths};

/// The video encoders ShareL knows how to drive, best first: H.264 plays
/// everywhere, the others are for systems whose ffmpeg lacks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    X264,
    OpenH264,
    Vp9,
    SvtAv1,
}

impl Codec {
    pub const ALL: [Codec; 4] = [Codec::X264, Codec::OpenH264, Codec::Vp9, Codec::SvtAv1];

    /// The encoder's name in ffmpeg.
    pub fn encoder(self) -> &'static str {
        match self {
            Codec::X264 => "libx264",
            Codec::OpenH264 => "libopenh264",
            Codec::Vp9 => "libvpx-vp9",
            Codec::SvtAv1 => "libsvtav1",
        }
    }

    /// What to call the format in the interface.
    pub fn label(self) -> &'static str {
        match self {
            Codec::X264 | Codec::OpenH264 => "H.264 (MP4)",
            Codec::Vp9 => "VP9 (WebM)",
            Codec::SvtAv1 => "AV1 (MP4)",
        }
    }

    /// File extension, which is also ffmpeg's name for the container.
    pub fn extension(self) -> &'static str {
        match self {
            Codec::X264 | Codec::OpenH264 | Codec::SvtAv1 => "mp4",
            Codec::Vp9 => "webm",
        }
    }

    /// Encoder options: fast enough to keep up with the screen, at a
    /// quality where text stays crisp.
    fn arguments(self, width: u32, height: u32, fps: u32) -> Vec<String> {
        let fixed: &[&str] = match self {
            Codec::X264 => &["-preset", "veryfast", "-crf", "20"],
            // OpenH264 has no quality mode, only a bit rate.
            Codec::OpenH264 => &[],
            Codec::Vp9 => &[
                "-deadline",
                "realtime",
                "-cpu-used",
                "8",
                "-row-mt",
                "1",
                "-crf",
                "30",
                "-b:v",
                "0",
            ],
            Codec::SvtAv1 => &["-preset", "10", "-crf", "32"],
        };
        let mut arguments: Vec<String> = vec!["-c:v".into(), self.encoder().into()];
        arguments.extend(fixed.iter().map(|argument| argument.to_string()));
        if self == Codec::OpenH264 {
            let bits = (width as u64 * height as u64 * fps as u64 / 8).clamp(1_000_000, 24_000_000);
            arguments.extend(["-b:v".to_owned(), bits.to_string()]);
        }
        arguments
    }
}

/// An ffmpeg on this system and the best codec it offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encoder {
    pub program: PathBuf,
    pub codec: Codec,
}

/// Finds ffmpeg and picks a codec. The answer is worked out once.
pub fn encoder() -> Result<Encoder, String> {
    static FOUND: OnceLock<Result<Encoder, String>> = OnceLock::new();
    FOUND.get_or_init(detect).clone()
}

fn detect() -> Result<Encoder, String> {
    let program = paths::find_program("ffmpeg")
        .ok_or("Recording video needs ffmpeg, which is not installed.")?;
    let listing = Command::new(&program)
        .args(["-hide_banner", "-loglevel", "error", "-encoders"])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("Could not run ffmpeg: {error}"))?;
    let listing = String::from_utf8_lossy(&listing.stdout);
    let codec = pick_codec(&listing).ok_or(
        "The installed ffmpeg has no H.264, VP9 or AV1 encoder (libx264, libopenh264, \
         libvpx-vp9 or libsvtav1).",
    )?;
    Ok(Encoder { program, codec })
}

/// Picks the best codec named in the output of `ffmpeg -encoders`.
fn pick_codec(listing: &str) -> Option<Codec> {
    // Lines look like ` V....D libx264   libx264 H.264 / AVC …`.
    let available: Vec<&str> = listing
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .collect();
    Codec::ALL
        .into_iter()
        .find(|codec| available.contains(&codec.encoder()))
}

/// How many frames of the timeline lie wholly before `at`.
fn slots_before(at: Duration, fps: u32) -> u64 {
    (at.as_secs_f64() * fps as f64).floor() as u64
}

/// How many frames a recording of this length holds: at least one.
fn slots_in(length: Duration, fps: u32) -> u64 {
    ((length.as_secs_f64() * fps as f64).round() as u64).max(1)
}

/// A video file being written.
pub struct VideoWriter {
    child: Child,
    input: Option<ChildStdin>,
    errors: Option<JoinHandle<String>>,
    width: u32,
    height: u32,
    fps: u32,
    /// The newest frame, repeated until the next one arrives.
    held: Option<Bitmap>,
    written: u64,
}

impl VideoWriter {
    /// Starts ffmpeg writing `path`. Frames must all be `width` × `height`.
    pub fn start(
        encoder: &Encoder,
        path: &Path,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Result<Self> {
        if width == 0 || height == 0 {
            bail!("cannot make a {width}x{height} video");
        }
        let fps = fps.max(1);
        let mut command = Command::new(&encoder.program);
        command
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
            // Input: raw frames exactly as the screen grabber delivers them.
            .args(["-f", "rawvideo", "-pixel_format", "bgr0"])
            .args(["-video_size", &format!("{width}x{height}")])
            .args(["-framerate", &fps.to_string()])
            .args(["-i", "pipe:0"]);
        if width % 2 == 1 || height % 2 == 1 {
            // These codecs need even sizes; add a black line rather than
            // cut one off.
            command.args(["-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2"]);
        }
        command
            .args(encoder.codec.arguments(width, height, fps))
            .args(["-pix_fmt", "yuv420p"]);
        if encoder.codec.extension() == "mp4" {
            // Put the index first so the file starts playing while it loads.
            command.args(["-movflags", "+faststart"]);
        }
        // The file name may carry a temporary suffix; name the container.
        command.args(["-f", encoder.codec.extension()]).arg(path);

        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting {}", encoder.program.display()))?;
        let input = child.stdin.take();
        // Drain ffmpeg's messages as they come so it can never block on us.
        let mut stderr = child.stderr.take().expect("stderr was piped");
        let errors = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        });
        Ok(Self {
            child,
            input,
            errors: Some(errors),
            width,
            height,
            fps,
            held: None,
            written: 0,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Adds what the screen looked like `at` this time since the start.
    pub fn push(&mut self, frame: Bitmap, at: Duration) -> Result<()> {
        if (frame.width, frame.height) != (self.width, self.height) {
            bail!(
                "frame is {}x{}, the recording is {}x{}",
                frame.width,
                frame.height,
                self.width,
                self.height
            );
        }
        // The previous frame was on screen until now.
        self.fill(slots_before(at, self.fps))?;
        self.held = Some(frame);
        Ok(())
    }

    /// Writes the held frame until the file holds `target` frames.
    fn fill(&mut self, target: u64) -> Result<()> {
        let Some(frame) = &self.held else {
            return Ok(());
        };
        while self.written < target {
            let input = self
                .input
                .as_mut()
                .context("the video is already finished")?;
            if let Err(error) = input.write_all(&frame.data) {
                return Err(self.failure(Some(error)));
            }
            self.written += 1;
        }
        Ok(())
    }

    /// Completes the file. `end` is how long the recording ran. Returns the
    /// number of frames written.
    pub fn finish(mut self, end: Duration) -> Result<u64> {
        if self.held.is_none() {
            self.abandon();
            bail!("nothing was recorded");
        }
        self.fill(slots_in(end, self.fps))?;
        // Closing the pipe tells ffmpeg the video is complete.
        drop(self.input.take());
        let status = self.child.wait().context("waiting for ffmpeg")?;
        if !status.success() {
            return Err(self.failure(None));
        }
        Ok(self.written)
    }

    /// Stops ffmpeg without caring about the file.
    fn abandon(&mut self) {
        drop(self.input.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Describes why ffmpeg gave up, in its own words where it said any.
    fn failure(&mut self, cause: Option<std::io::Error>) -> anyhow::Error {
        self.abandon();
        let said = self
            .errors
            .take()
            .and_then(|errors| errors.join().ok())
            .unwrap_or_default();
        let said = said.trim();
        match (said.is_empty(), cause) {
            (false, _) => anyhow!("ffmpeg failed: {said}"),
            (true, Some(cause)) => anyhow!("ffmpeg stopped unexpectedly: {cause}"),
            (true, None) => anyhow!("ffmpeg failed without saying why"),
        }
    }
}

impl Drop for VideoWriter {
    fn drop(&mut self) {
        // Reached only when a recording is given up on midway.
        if self.input.is_some() {
            self.abandon();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn picks_the_most_compatible_codec_on_offer() {
        let both = " V....D libvpx-vp9           libvpx VP9 (codec vp9)\n \
                    V....D libx264              libx264 H.264 / AVC (codec h264)\n";
        assert_eq!(pick_codec(both), Some(Codec::X264));
        let free_only =
            "Encoders:\n ------\n V....D libopenh264 OpenH264 H.264\n V..... libsvtav1 SVT-AV1\n";
        assert_eq!(pick_codec(free_only), Some(Codec::OpenH264));
        // `libx264rgb` or a mention in a description is not `libx264`.
        let lookalikes = " V....D libx264rgb  libx264 H.264 RGB\n V....D h264_nvenc  NVIDIA NVENC H.264 encoder\n";
        assert_eq!(pick_codec(lookalikes), None);
        assert_eq!(pick_codec(""), None);
    }

    #[test]
    fn timeline_slots() {
        // At 10 fps a frame lasts 100ms.
        assert_eq!(slots_before(ms(0), 10), 0);
        assert_eq!(slots_before(ms(99), 10), 0);
        assert_eq!(slots_before(ms(100), 10), 1);
        assert_eq!(slots_before(ms(1234), 10), 12);
        assert_eq!(
            slots_in(ms(0), 10),
            1,
            "even an instant recording has a frame"
        );
        assert_eq!(slots_in(ms(1000), 10), 10);
        assert_eq!(slots_in(ms(1060), 10), 11);
    }

    /// Asks ffprobe about a finished file: (codec, width, height, frames, seconds).
    fn probe(path: &Path) -> Option<(String, u32, u32, u64, f64)> {
        let ffprobe = paths::find_program("ffprobe")?;
        let output = Command::new(ffprobe)
            .args(["-v", "error", "-select_streams", "v:0", "-count_frames"])
            .args([
                "-show_entries",
                "stream=codec_name,width,height,nb_read_frames:format=duration",
            ])
            .args(["-of", "default=noprint_wrappers=1"])
            .arg(path)
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let field = |name: &str| -> Option<String> {
            text.lines()
                .find_map(|line| line.strip_prefix(&format!("{name}=")).map(str::to_owned))
        };
        Some((
            field("codec_name")?,
            field("width")?.parse().ok()?,
            field("height")?.parse().ok()?,
            field("nb_read_frames")?.parse().ok()?,
            field("duration")?.parse().ok()?,
        ))
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sharel-video-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Every codec this machine's ffmpeg offers.
    fn installed_codecs() -> Vec<Encoder> {
        let Some(program) = paths::find_program("ffmpeg") else {
            return Vec::new();
        };
        let listing = Command::new(&program)
            .args(["-hide_banner", "-encoders"])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        Codec::ALL
            .into_iter()
            .filter(|codec| {
                pick_codec(&listing).is_some()
                    && listing.contains(&format!(" {} ", codec.encoder()))
            })
            .map(|codec| Encoder {
                program: program.clone(),
                codec,
            })
            .collect()
    }

    #[test]
    fn writes_a_playable_file_that_runs_as_long_as_the_recording() {
        let encoders = installed_codecs();
        if encoders.is_empty() {
            eprintln!("skipped: no ffmpeg with a supported encoder on this machine");
            return;
        }
        let dir = temp_dir("codecs");
        for encoder in encoders {
            let path = dir.join(format!(
                "out-{}.{}",
                encoder.codec.encoder(),
                encoder.codec.extension()
            ));
            // Odd dimensions, and frames at uneven times: 0, 0.1, 0.45, 0.5s.
            let mut writer = VideoWriter::start(&encoder, &path, 97, 55, 20).unwrap();
            for (shade, at) in [(20u8, 0), (90, 100), (160, 450), (230, 500)] {
                writer
                    .push(Bitmap::filled(97, 55, [shade, 255 - shade, 128]), ms(at))
                    .unwrap();
            }
            let frames = writer.finish(ms(1000)).unwrap();
            assert_eq!(frames, 20, "{:?}: one second at 20 fps", encoder.codec);

            let Some((codec, width, height, read, seconds)) = probe(&path) else {
                eprintln!("ffprobe is missing; {:?} file not inspected", encoder.codec);
                continue;
            };
            let expected = match encoder.codec {
                Codec::X264 | Codec::OpenH264 => "h264",
                Codec::Vp9 => "vp9",
                Codec::SvtAv1 => "av1",
            };
            assert_eq!(codec, expected);
            // Padded up to even numbers.
            assert_eq!((width, height), (98, 56), "{:?}", encoder.codec);
            assert_eq!(read, 20, "{:?}", encoder.codec);
            assert!(
                (seconds - 1.0).abs() < 0.11,
                "{:?} runs {seconds}s",
                encoder.codec
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn repeats_frames_across_gaps_and_keeps_their_order() {
        let Ok(encoder) = encoder() else {
            eprintln!("skipped: no usable ffmpeg on this machine");
            return;
        };
        let Some(ffmpeg) = paths::find_program("ffmpeg") else {
            return;
        };
        let dir = temp_dir("gaps");
        let path = dir.join(format!("out.{}", encoder.codec.extension()));
        // 10 fps: black for 0.5s, then white for 0.5s.
        let mut writer = VideoWriter::start(&encoder, &path, 64, 48, 10).unwrap();
        writer
            .push(Bitmap::filled(64, 48, [0, 0, 0]), ms(0))
            .unwrap();
        writer
            .push(Bitmap::filled(64, 48, [255, 255, 255]), ms(500))
            .unwrap();
        assert_eq!(writer.finish(ms(1000)).unwrap(), 10);

        // Decode back to one gray byte per frame.
        let decoded = Command::new(ffmpeg)
            .args(["-v", "error", "-i"])
            .arg(&path)
            .args([
                "-vf",
                "scale=1:1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "gray",
                "pipe:1",
            ])
            .output()
            .unwrap();
        let levels = decoded.stdout;
        assert_eq!(levels.len(), 10, "one byte per frame: {levels:?}");
        assert!(levels[..5].iter().all(|level| *level < 40), "{levels:?}");
        assert!(levels[5..].iter().all(|level| *level > 215), "{levels:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mismatched_frames_and_empty_recordings_are_errors() {
        let Ok(encoder) = encoder() else {
            return;
        };
        let dir = temp_dir("errors");
        let path = dir.join("out.mp4");
        let mut writer = VideoWriter::start(&encoder, &path, 32, 32, 10).unwrap();
        assert!(
            writer
                .push(Bitmap::filled(16, 16, [0, 0, 0]), ms(0))
                .is_err()
        );
        let error = writer.finish(ms(100)).unwrap_err();
        assert!(
            error.to_string().contains("nothing was recorded"),
            "{error:#}"
        );
        assert!(VideoWriter::start(&encoder, &path, 0, 32, 10).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ffmpeg_failures_carry_its_message() {
        let Ok(encoder) = encoder() else {
            return;
        };
        // A folder that does not exist: ffmpeg cannot open the output.
        let path = Path::new("/nonexistent-sharel-dir/out.mp4");
        let mut writer = VideoWriter::start(&encoder, path, 32, 32, 10).unwrap();
        let result = writer
            .push(Bitmap::filled(32, 32, [1, 2, 3]), ms(0))
            .and_then(|()| writer.push(Bitmap::filled(32, 32, [3, 2, 1]), ms(3000)))
            .and_then(|()| writer.finish(ms(4000)).map(|_| ()));
        let error = result.unwrap_err();
        assert!(format!("{error:#}").contains("ffmpeg"), "{error:#}");
    }
}
