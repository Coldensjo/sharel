//! Records an area of the screen, to a GIF or a video, on background
//! threads: one grabs the screen at a steady pace, the other encodes.

use std::{
    fs::File,
    io::BufWriter,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, anyhow};

use crate::{
    bitmap::Bitmap,
    capture::{Area, Backend},
    config,
    gif::GifWriter,
    video::{self, VideoWriter},
};

/// Give up when the screen cannot be grabbed this many times in a row.
const MAX_CONSECUTIVE_FAILURES: u32 = 15;

/// Frames waiting for the encoder. When it falls behind, new frames are
/// dropped (the previous one stays up longer) instead of piling up.
const QUEUE_DEPTH: usize = 2;

/// What a recording is saved as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Format {
    Gif,
    Video(video::Encoder),
}

impl Format {
    pub fn extension(&self) -> &'static str {
        match self {
            Format::Gif => "gif",
            Format::Video(encoder) => encoder.codec.extension(),
        }
    }

    /// What to call the finished file when telling the user about it.
    pub fn noun(&self) -> &'static str {
        match self {
            Format::Gif => "GIF",
            Format::Video(_) => "Video",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub format: Format,
    pub fps: u32,
    pub include_cursor: bool,
    /// Recording stops by itself after this long.
    pub limit: Duration,
}

impl Settings {
    pub fn gif(settings: &config::Gif) -> Settings {
        Settings {
            format: Format::Gif,
            fps: settings.fps,
            include_cursor: settings.include_cursor,
            limit: Duration::from_secs(settings.max_seconds as u64),
        }
    }

    pub fn video(settings: &config::Video, encoder: video::Encoder) -> Settings {
        Settings {
            format: Format::Video(encoder),
            fps: settings.fps,
            include_cursor: settings.include_cursor,
            limit: Duration::from_secs(settings.max_minutes as u64 * 60),
        }
    }
}

/// A finished recording.
#[derive(Clone, Debug)]
pub struct Finished {
    pub path: PathBuf,
    pub format: Format,
    pub frames: u64,
    pub duration: Duration,
    pub bytes: u64,
}

enum Message {
    Frame(Bitmap, Duration),
    End(Duration),
}

/// A recording in progress. Dropping it stops the recording.
pub struct Recording {
    stop: Arc<AtomicBool>,
    started: Instant,
    area: Area,
}

impl Recording {
    /// Starts capturing `area` to `path`. `done` runs on a background thread
    /// once the file is complete (or recording failed).
    pub fn start(
        backend: Arc<dyn Backend>,
        area: Area,
        settings: Settings,
        path: PathBuf,
        done: impl FnOnce(Result<Finished>) + Send + 'static,
    ) -> Result<Recording> {
        let stop = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let flag = stop.clone();
        std::thread::Builder::new()
            .name("sharel-recorder".into())
            .spawn(move || done(record(backend, area, settings, path, flag, started)))
            .context("starting the recorder thread")?;
        Ok(Recording {
            stop,
            started,
            area,
        })
    }

    /// Asks the recording to finish; the `done` callback follows shortly.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn area(&self) -> &Area {
        &self.area
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Where a recording is written until it is complete: `name.ext.part`.
fn partial_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    path.with_file_name(name)
}

fn record(
    backend: Arc<dyn Backend>,
    area: Area,
    settings: Settings,
    path: PathBuf,
    stop: Arc<AtomicBool>,
    started: Instant,
) -> Result<Finished> {
    let interval = Duration::from_secs_f64(1.0 / settings.fps.max(1) as f64);

    // Encode on a second thread so a slow frame never delays the next grab.
    let (frames, queue) = mpsc::sync_channel::<Message>(QUEUE_DEPTH);
    let partial = partial_path(&path);
    let encoder = {
        let partial = partial.clone();
        let format = settings.format.clone();
        let fps = settings.fps;
        std::thread::Builder::new()
            .name("sharel-encoder".into())
            .spawn(move || encode(queue, &partial, &format, fps))
            .context("starting the encoder thread")?
    };

    let mut failures = 0;
    let mut capture_error = None;
    let mut tick = 0u32;
    loop {
        let now = started.elapsed();
        if stop.load(Ordering::Relaxed) || now >= settings.limit {
            break;
        }
        match backend.capture_area(&area, settings.include_cursor) {
            Ok(frame) => {
                failures = 0;
                match frames.try_send(Message::Frame(frame, now)) {
                    Ok(()) | Err(mpsc::TrySendError::Full(_)) => {}
                    // The encoder stopped; its error is reported below.
                    Err(mpsc::TrySendError::Disconnected(_)) => break,
                }
            }
            Err(error) => {
                failures += 1;
                if failures >= MAX_CONSECUTIVE_FAILURES {
                    capture_error = Some(error.context("the screen could not be captured"));
                    break;
                }
            }
        }
        // Aim at fixed points in time so a slow grab does not shift the rest.
        tick += 1;
        let mut next = interval * tick;
        let now = started.elapsed();
        if next <= now {
            // Fell behind: skip the missed ticks rather than bursting.
            tick = (now.as_secs_f64() / interval.as_secs_f64()).ceil() as u32;
            next = interval * tick;
        }
        // Sleep in short steps so a stop request is honored promptly.
        while started.elapsed() < next && !stop.load(Ordering::Relaxed) {
            let remaining = next.saturating_sub(started.elapsed());
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }

    let duration = started.elapsed().min(settings.limit.max(interval));
    let _ = frames.send(Message::End(duration));
    drop(frames);
    let encoded = encoder.join().map_err(|_| anyhow!("the encoder crashed"))?;

    let frame_count = match (encoded, capture_error) {
        (Ok(frame_count), None) => frame_count,
        (encoded, capture_error) => {
            std::fs::remove_file(&partial).ok();
            return Err(capture_error
                .or(encoded.err())
                .unwrap_or_else(|| anyhow!("recording failed")));
        }
    };
    std::fs::rename(&partial, &path).with_context(|| format!("saving {}", path.display()))?;
    let bytes = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    Ok(Finished {
        path,
        format: settings.format,
        frames: frame_count,
        duration,
        bytes,
    })
}

/// The file being written, in whichever format.
enum Sink {
    Gif(GifWriter<BufWriter<File>>),
    Video(VideoWriter),
}

impl Sink {
    /// Opens the file. The first frame fixes the size of the recording.
    fn open(path: &Path, format: &Format, first: &Bitmap, fps: u32) -> Result<Sink> {
        match format {
            Format::Gif => {
                let file =
                    File::create(path).with_context(|| format!("creating {}", path.display()))?;
                Ok(Sink::Gif(GifWriter::new(
                    BufWriter::new(file),
                    first.width,
                    first.height,
                )?))
            }
            Format::Video(encoder) => Ok(Sink::Video(VideoWriter::start(
                encoder,
                path,
                first.width,
                first.height,
                fps,
            )?)),
        }
    }

    fn size(&self) -> (u32, u32) {
        match self {
            Sink::Gif(writer) => writer.size(),
            Sink::Video(writer) => writer.size(),
        }
    }

    fn push(&mut self, frame: Bitmap, at: Duration) -> Result<()> {
        match self {
            Sink::Gif(writer) => writer.push(&frame, at),
            Sink::Video(writer) => writer.push(frame, at),
        }
    }

    /// Completes the file; returns how many frames it holds.
    fn finish(self, end: Duration) -> Result<u64> {
        match self {
            Sink::Gif(writer) => {
                let frames = writer.frames();
                let mut file = writer.finish(end)?;
                std::io::Write::flush(&mut file).context("writing the GIF")?;
                Ok(frames as u64)
            }
            Sink::Video(writer) => writer.finish(end),
        }
    }
}

/// Drains the queue into a file at `path`; returns the frame count.
fn encode(queue: mpsc::Receiver<Message>, path: &Path, format: &Format, fps: u32) -> Result<u64> {
    let mut sink: Option<Sink> = None;
    let mut end = Duration::ZERO;
    for message in queue {
        match message {
            Message::Frame(frame, at) => {
                let sink = match &mut sink {
                    Some(sink) => sink,
                    None => sink.insert(Sink::open(path, format, &frame, fps)?),
                };
                if (frame.width, frame.height) != sink.size() {
                    // The compositor rounded differently for one grab; skip it.
                    continue;
                }
                sink.push(frame, at)?;
                end = end.max(at);
            }
            Message::End(at) => end = end.max(at),
        }
    }
    sink.context("nothing was recorded")?.finish(end)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;

    use super::*;
    use crate::{bitmap::Rect, capture::Shot};

    /// A fake screen: a dot that moves one pixel per grab.
    struct MovingDot {
        grabs: AtomicU32,
        fail: bool,
    }

    impl Backend for MovingDot {
        fn name(&self) -> &'static str {
            "test"
        }

        fn capture(&self) -> Result<Shot> {
            Ok(Shot::plain(Bitmap::filled(32, 32, [0, 0, 0])))
        }

        fn can_record(&self) -> bool {
            true
        }

        fn capture_area(&self, area: &Area, _: bool) -> Result<Bitmap> {
            if self.fail {
                anyhow::bail!("no screen");
            }
            let grab = self.grabs.fetch_add(1, Ordering::Relaxed) as i32;
            let mut frame =
                Bitmap::filled(area.pixels.w as u32, area.pixels.h as u32, [10, 10, 10]);
            frame.set_rgb(grab % area.pixels.w, 2, [250, 250, 250]);
            Ok(frame)
        }
    }

    fn area() -> Area {
        let pixels = Rect::new(0, 0, 24, 16);
        Area {
            pixels,
            logical: pixels,
        }
    }

    fn settings() -> Settings {
        Settings {
            format: Format::Gif,
            fps: 30,
            include_cursor: false,
            limit: Duration::from_secs(60),
        }
    }

    fn temp_gif(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sharel-rec-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("out.gif")
    }

    #[test]
    fn records_until_stopped() {
        let path = temp_gif("stop");
        let (sender, result) = mpsc::channel();
        let backend = Arc::new(MovingDot {
            grabs: AtomicU32::new(0),
            fail: false,
        });
        let recording = Recording::start(backend, area(), settings(), path.clone(), move |r| {
            sender.send(r).unwrap();
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(400));
        recording.stop();
        let finished = result
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();

        assert_eq!(finished.path, path);
        assert!(
            finished.frames >= 5,
            "only {} frames in 0.4s at 30fps",
            finished.frames
        );
        assert!(finished.duration >= Duration::from_millis(390));
        assert_eq!(finished.bytes, std::fs::metadata(&path).unwrap().len());
        assert!(!partial_path(&path).exists());
        assert_eq!(finished.format, Format::Gif);

        // The file is a valid GIF of the right size whose delays roughly
        // add up to the time recorded.
        let bytes = std::fs::read(&path).unwrap();
        let mut decoder = gif::DecodeOptions::new().read_info(&bytes[..]).unwrap();
        assert_eq!((decoder.width(), decoder.height()), (24, 16));
        let mut total_cs = 0u32;
        let mut count = 0;
        while let Some(frame) = decoder.read_next_frame().unwrap() {
            total_cs += frame.delay as u32;
            count += 1;
        }
        assert_eq!(count, finished.frames);
        assert_eq!(
            partial_path(Path::new("/a/b/shot 1.gif")),
            Path::new("/a/b/shot 1.gif.part")
        );
        let recorded_cs = (finished.duration.as_secs_f64() * 100.0) as u32;
        assert!(
            total_cs.abs_diff(recorded_cs) <= 12,
            "GIF runs {total_cs}cs, recording ran {recorded_cs}cs"
        );
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn stops_by_itself_at_the_time_limit() {
        let path = temp_gif("limit");
        let (sender, result) = mpsc::channel();
        let backend = Arc::new(MovingDot {
            grabs: AtomicU32::new(0),
            fail: false,
        });
        let mut short = settings();
        short.limit = Duration::from_secs(1);
        let _recording = Recording::start(backend, area(), short, path.clone(), move |r| {
            sender.send(r).unwrap();
        })
        .unwrap();
        let finished = result
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert!(finished.duration >= Duration::from_secs(1));
        assert!(finished.duration < Duration::from_millis(1500));
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn records_video_through_ffmpeg() {
        let Ok(encoder) = video::encoder() else {
            eprintln!("skipped: no usable ffmpeg on this machine");
            return;
        };
        let path = temp_gif("video").with_extension(encoder.codec.extension());
        let (sender, result) = mpsc::channel();
        let backend = Arc::new(MovingDot {
            grabs: AtomicU32::new(0),
            fail: false,
        });
        let settings = Settings {
            format: Format::Video(encoder),
            fps: 20,
            include_cursor: false,
            limit: Duration::from_secs(60),
        };
        let recording =
            Recording::start(backend, area(), settings.clone(), path.clone(), move |r| {
                sender.send(r).unwrap();
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(600));
        recording.stop();
        let finished = result
            .recv_timeout(Duration::from_secs(20))
            .unwrap()
            .unwrap();

        assert_eq!(finished.path, path);
        assert_eq!(finished.format, settings.format);
        assert!(!partial_path(&path).exists());
        assert!(finished.bytes > 0);
        // One frame per twentieth of a second recorded, however the grabs fell.
        let expected = (finished.duration.as_secs_f64() * 20.0).round() as u64;
        assert_eq!(finished.frames, expected);
        assert!(
            (12..=16).contains(&finished.frames),
            "{} frames in ~0.6s",
            finished.frames
        );
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn a_video_that_cannot_be_written_reports_ffmpeg_and_leaves_nothing() {
        let Ok(encoder) = video::encoder() else {
            return;
        };
        let path = PathBuf::from("/nonexistent-sharel-dir/out.mp4");
        let (sender, result) = mpsc::channel();
        let backend = Arc::new(MovingDot {
            grabs: AtomicU32::new(0),
            fail: false,
        });
        let settings = Settings {
            format: Format::Video(encoder),
            fps: 30,
            include_cursor: false,
            limit: Duration::from_secs(2),
        };
        let _recording = Recording::start(backend, area(), settings, path.clone(), move |r| {
            sender.send(r).unwrap();
        })
        .unwrap();
        let error = result
            .recv_timeout(Duration::from_secs(20))
            .unwrap()
            .unwrap_err();
        assert!(format!("{error:#}").contains("ffmpeg"), "{error:#}");
        assert!(!path.exists());
    }

    #[test]
    fn capture_failure_is_reported_and_leaves_no_file() {
        let path = temp_gif("fail");
        let (sender, result) = mpsc::channel();
        let backend = Arc::new(MovingDot {
            grabs: AtomicU32::new(0),
            fail: true,
        });
        let _recording = Recording::start(backend, area(), settings(), path.clone(), move |r| {
            sender.send(r).unwrap();
        })
        .unwrap();
        let error = result
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("could not be captured"),
            "{error:#}"
        );
        assert!(!path.exists());
        assert!(!partial_path(&path).exists());
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }
}
