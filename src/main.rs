use std::process::ExitCode;

use anyhow::{Result, anyhow, bail};
use sharel::{
    app, bitmap::Rect, clipboard, command::Command, config::Config, desktop, ipc, kde, paths,
    sound, video,
};

const HELP: &str = "\
ShareL — instant region screenshots, GIF and video recordings

Usage: sharel [COMMAND]

With no command, ShareL starts and stays in the system tray, waiting for its
shortcuts (Ctrl+Print for a screenshot, Ctrl+Shift+Print for a GIF and
Ctrl+Alt+Print for a video, unless changed in the settings). If it is
already running, its settings open.

Commands (sent to the running ShareL, starting it if needed):
  capture     Pick a region and save a screenshot of it
  gif         Pick a region and record it as a GIF; run again to stop
  video       Pick a region and record it as a video; run again to stop
  stop        Stop the current recording
  settings    Open the settings window
  folder      Open the captures folder
  quit        Quit ShareL

Setup:
  check       Report what works on this desktop
  install     Install the launcher entry (also done on every start)
  uninstall   Remove the launcher entry and the autostart entry

Options:
  -h, --help     Show this help
  -V, --version  Show the version
";

fn main() -> ExitCode {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,zbus=warn,tracing=warn"),
    )
    .init();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match run(&arguments) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("sharel: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: &[String]) -> Result<()> {
    let command = match arguments {
        [] => None,
        [word] => match word.as_str() {
            "-h" | "--help" | "help" => {
                print!("{HELP}");
                return Ok(());
            }
            "-V" | "--version" | "version" => {
                println!("sharel {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "check" => return check(),
            "install" => {
                desktop::install()?;
                println!("Installed {}", desktop::entry_path().display());
                return Ok(());
            }
            "uninstall" => {
                desktop::uninstall()?;
                println!("Removed ShareL's launcher and autostart entries.");
                return Ok(());
            }
            name => Some(
                Command::from_name(name)
                    .ok_or_else(|| anyhow!("unknown command “{name}”. Try `sharel --help`."))?,
            ),
        },
        _ => bail!("expected at most one command. Try `sharel --help`."),
    };

    // Hand the command to the ShareL that is already running, if one is.
    let socket = paths::socket_path();
    if ipc::send(&socket, command.unwrap_or(Command::OpenSettings))? {
        if command.is_none() {
            println!("ShareL is already running; opened its settings.");
        }
        return Ok(());
    }
    if matches!(command, Some(Command::Quit | Command::StopRecording)) {
        println!("ShareL is not running.");
        return Ok(());
    }

    app::run(app::Options {
        first_run: command.is_none() && app::is_first_run(),
        command,
    })
}

/// `sharel check`: what works here, without changing anything.
fn check() -> Result<()> {
    println!("ShareL {}", env!("CARGO_PKG_VERSION"));

    let session = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        "Wayland"
    } else if std::env::var_os("DISPLAY").is_some() {
        "X11"
    } else {
        "none found"
    };
    let desktop_name = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_else(|_| "unknown".into());
    line("Session", &format!("{session}, desktop {desktop_name}"));

    let running = ipc::is_running(&paths::socket_path());
    line("Running", if running { "yes" } else { "no" });

    let installed = desktop::entry_path().exists();
    line(
        "Launcher",
        &if installed {
            desktop::entry_path().display().to_string()
        } else {
            "not installed yet (ShareL installs it when it starts)".to_owned()
        },
    );

    // An unnamed connection: the running ShareL owns the bus name.
    match kde::Kde::connect_as(None) {
        Ok(kde) => match kde.capture_area(Rect::new(0, 0, 1, 1), false) {
            Ok(_) => line("Capture", "KWin — working"),
            Err(error) => line("Capture", &format!("KWin — refused: {error:#}")),
        },
        Err(error) => line("Capture", &format!("unavailable: {error:#}")),
    }

    match zbus::blocking::Connection::session() {
        Ok(bus) => {
            let has = |name: &str| -> bool {
                bus.call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "NameHasOwner",
                    &(name,),
                )
                .ok()
                .and_then(|reply| reply.body().deserialize::<bool>().ok())
                .unwrap_or(false)
            };
            line(
                "Shortcuts",
                if has("org.kde.kglobalaccel") {
                    "KDE global shortcuts"
                } else {
                    "unavailable — bind `sharel capture`, `sharel gif` and `sharel video` in your desktop's settings"
                },
            );
            line(
                "Tray",
                if has("org.kde.StatusNotifierWatcher") {
                    "available"
                } else {
                    "no tray host is running"
                },
            );
        }
        Err(error) => line("D-Bus", &format!("no session bus: {error}")),
    }

    line(
        "Video",
        &match video::encoder() {
            Ok(encoder) => format!(
                "{} via {}",
                encoder.codec.label(),
                encoder.program.display()
            ),
            Err(problem) => problem,
        },
    );
    line(
        "Sound",
        sound::Player::new()
            .program()
            .unwrap_or("no player found (pw-play, paplay, aplay)"),
    );
    line(
        "Clipboard",
        clipboard::helper().unwrap_or("through the toolkit (install wl-clipboard on Wayland)"),
    );

    let config_file = paths::config_file();
    line(
        "Settings",
        &format!(
            "{}{}",
            config_file.display(),
            if config_file.exists() {
                ""
            } else {
                " (not created yet)"
            }
        ),
    );
    line(
        "Captures",
        &Config::load().output.folder.display().to_string(),
    );
    Ok(())
}

fn line(label: &str, value: &str) {
    println!("  {:<10} {value}", format!("{label}:"));
}
