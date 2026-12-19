//! Development tool: injects pointer and keyboard input into a KWin session
//! through `org_kde_kwin_fake_input`, to drive ShareL end to end in a nested
//! compositor (`kwin_wayland --virtual`, with
//! `KWIN_WAYLAND_NO_PERMISSION_CHECKS=1`).
//!
//! Usage: `fakeinput move 300 200 sleep 100 down move 600 400 up key 1`
//!
//! Commands: `move X Y`, `down [left|right]`, `up [left|right]`, `click`,
//! `rclick`, `scroll N` (positive scrolls up), `key EVDEV_CODE`,
//! `chord CODE CODE...` (hold all, then release), `sleep MS`.

use std::{thread::sleep, time::Duration};

use wayland_client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::wl_registry,
};
use wayland_protocols_plasma::fake_input::client::org_kde_kwin_fake_input::OrgKdeKwinFakeInput;

struct State;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<OrgKdeKwinFakeInput, ()> for State {
    fn event(
        _: &mut Self,
        _: &OrgKdeKwinFakeInput,
        _: <OrgKdeKwinFakeInput as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let handle = queue.handle();
    let input: OrgKdeKwinFakeInput = globals.bind(&handle, 4..=5, ())?;
    input.authenticate("sharel-fakeinput".into(), "driving tests".into());
    queue.roundtrip(&mut State)?;
    // KWin creates the virtual devices after authenticating; events sent
    // before they exist are dropped.
    sleep(Duration::from_millis(150));

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut index = 0;
    let button_at = |index: &mut usize| -> u32 {
        match args.get(*index).map(String::as_str) {
            Some("left") => {
                *index += 1;
                BTN_LEFT
            }
            Some("right") => {
                *index += 1;
                BTN_RIGHT
            }
            _ => BTN_LEFT,
        }
    };
    while index < args.len() {
        let command = args[index].as_str();
        index += 1;
        match command {
            "move" => {
                let x: f64 = args[index].parse()?;
                let y: f64 = args[index + 1].parse()?;
                index += 2;
                input.pointer_motion_absolute(x, y);
            }
            "down" => input.button(button_at(&mut index), 1),
            "up" => input.button(button_at(&mut index), 0),
            "click" | "rclick" => {
                let button = if command == "click" {
                    BTN_LEFT
                } else {
                    BTN_RIGHT
                };
                input.button(button, 1);
                queue.roundtrip(&mut State)?;
                sleep(Duration::from_millis(30));
                input.button(button, 0);
            }
            "scroll" => {
                let steps: f64 = args[index].parse()?;
                index += 1;
                // Axis 0 is vertical; negative values scroll up.
                input.axis(0, -15.0 * steps);
            }
            "key" => {
                let code: u32 = args[index].parse()?;
                index += 1;
                input.keyboard_key(code, 1);
                queue.roundtrip(&mut State)?;
                sleep(Duration::from_millis(30));
                input.keyboard_key(code, 0);
            }
            "chord" => {
                let mut codes = Vec::new();
                while let Some(code) = args.get(index).and_then(|arg| arg.parse::<u32>().ok()) {
                    codes.push(code);
                    index += 1;
                }
                for code in &codes {
                    input.keyboard_key(*code, 1);
                    queue.roundtrip(&mut State)?;
                    sleep(Duration::from_millis(20));
                }
                for code in codes.iter().rev() {
                    input.keyboard_key(*code, 0);
                    queue.roundtrip(&mut State)?;
                    sleep(Duration::from_millis(20));
                }
            }
            "sleep" => {
                let millis: u64 = args[index].parse()?;
                index += 1;
                queue.roundtrip(&mut State)?;
                sleep(Duration::from_millis(millis));
            }
            other => return Err(format!("unknown command `{other}`").into()),
        }
        queue.roundtrip(&mut State)?;
    }
    queue.roundtrip(&mut State)?;
    Ok(())
}
