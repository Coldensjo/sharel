//! One ShareL runs per session. Later `sharel …` invocations hand their
//! command to it over a Unix socket and exit.

use std::{
    io::{BufRead as _, BufReader, Write as _},
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    time::Duration,
};

use anyhow::{Context as _, Result};

use crate::command::Command;

/// Sends `command` to a running instance. Returns `false` when none is
/// running.
pub fn send(socket: &Path, command: Command) -> Result<bool> {
    let mut stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        Err(_) => return Ok(false),
    };
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    writeln!(stream, "{}", command.name()).context("talking to the running ShareL")?;
    let mut reply = String::new();
    BufReader::new(stream)
        .read_line(&mut reply)
        .context("waiting for the running ShareL")?;
    Ok(reply.trim() == "ok")
}

/// Whether an instance is listening on `socket`.
pub fn is_running(socket: &Path) -> bool {
    UnixStream::connect(socket).is_ok()
}

/// Starts listening for commands. Fails if another instance already is.
pub fn serve(socket: &Path, on_command: impl Fn(Command) + Send + 'static) -> Result<()> {
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let listener = match UnixListener::bind(socket) {
        Ok(listener) => listener,
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
            // Either an instance is running or a crashed one left its socket.
            if UnixStream::connect(socket).is_ok() {
                anyhow::bail!("ShareL is already running");
            }
            std::fs::remove_file(socket)
                .with_context(|| format!("removing stale {}", socket.display()))?;
            UnixListener::bind(socket)
                .with_context(|| format!("listening on {}", socket.display()))?
        }
        Err(error) => {
            return Err(error).with_context(|| format!("listening on {}", socket.display()));
        }
    };

    std::thread::Builder::new()
        .name("sharel-ipc".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                // A stuck client must not block the next one for long.
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut line = String::new();
                let read = stream
                    .try_clone()
                    .map(BufReader::new)
                    .and_then(|mut reader| reader.read_line(&mut line));
                if read.is_err() {
                    continue;
                }
                let reply = match Command::from_name(line.trim()) {
                    Some(command) => {
                        on_command(command);
                        "ok"
                    }
                    None => "unknown",
                };
                let _ = writeln!(stream, "{reply}");
            }
        })
        .context("starting the command listener")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    fn socket(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sharel-ipc-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        dir.join("sharel.sock")
    }

    #[test]
    fn delivers_commands_to_the_running_instance() {
        let path = socket("deliver");
        let (sender, received) = mpsc::channel();
        serve(&path, move |command| sender.send(command).unwrap()).unwrap();

        assert!(send(&path, Command::CaptureRegion).unwrap());
        assert!(send(&path, Command::Quit).unwrap());
        assert_eq!(received.recv().unwrap(), Command::CaptureRegion);
        assert_eq!(received.recv().unwrap(), Command::Quit);
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn reports_when_nothing_is_running() {
        let path = socket("absent");
        assert!(!send(&path, Command::CaptureRegion).unwrap());
    }

    #[test]
    fn second_instance_is_refused_but_stale_sockets_are_reclaimed() {
        let path = socket("single");
        serve(&path, |_| {}).unwrap();
        let error = serve(&path, |_| {}).unwrap_err();
        assert!(error.to_string().contains("already running"));

        // A socket file nobody listens on is left over from a crash.
        let stale = socket("stale");
        std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
        drop(UnixListener::bind(&stale).unwrap());
        assert!(stale.exists());
        serve(&stale, |_| {}).unwrap();
        assert!(send(&stale, Command::OpenSettings).unwrap());

        std::fs::remove_dir_all(path.parent().unwrap()).ok();
        std::fs::remove_dir_all(stale.parent().unwrap()).ok();
    }
}
