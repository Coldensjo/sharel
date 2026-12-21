<img src="assets/icon.svg" width="64" height="64" alt="">

# ShareL

Instant region screenshots, GIF and video recordings for KDE Plasma, in the
spirit of ShareX. Written in Rust with [GPUI](https://gpui.rs/).

Press a shortcut and the screen freezes into a region picker:

- The window or box under the cursor is highlighted. Click to take it, or
  drag a rectangle of your own. Scroll (or the arrow keys) grows and shrinks
  the highlighted region; Esc or a right click cancels.
- A magnifier beside the cursor shows the exact pixels, their color and
  coordinates.
- Letting go of the mouse takes the capture: a shutter sound plays, the file
  lands in the captures folder, it is copied to the clipboard and a
  notification offers to open it.

| Shortcut             | What it does                                         |
| -------------------- | ---------------------------------------------------- |
| `Ctrl+Print`         | Screenshot of a region (PNG)                         |
| `Ctrl+Shift+Print`   | Record a region as a GIF; press again to stop        |
| `Ctrl+Alt+Print`     | Record a region as a video (MP4); press again to stop |

While recording, a red frame marks the region and a small pill next to it
shows the time and a Stop button. Neither appears in the recording.

ShareL lives in the system tray. Left click opens the settings (or stops a
recording), middle click starts a capture, and the menu has everything else.
The settings window changes the shortcuts, the picker (snapping, magnifier
size and zoom, crosshair), the captures folder and file names, clipboard,
sound and notifications, GIF and video frame rate and maximum length, and
starting at login.

Captures go to `~/Pictures/ShareL` unless changed. Settings are stored in
`~/.config/sharel/config.toml`.

## Requirements

- KDE Plasma 6. Screen capture and global shortcuts go through KWin, so
  other desktops are not supported. Developed and tested on Wayland.
- `ffmpeg` on the `PATH` for video recording (H.264 in MP4 when ffmpeg has
  an H.264 encoder, otherwise VP9 in WebM or AV1 in MP4). Videos have no
  sound.
- Optional: `wl-clipboard` for copying to the clipboard on Wayland, and
  `pw-play`, `paplay` or `aplay` for the sounds.

## Building

A recent stable Rust (built here with 1.100), plus the development packages
GPUI links against. On Fedora:

```sh
sudo dnf install libxkbcommon-devel libxkbcommon-x11-devel libxcb-devel \
    fontconfig-devel freetype-devel wayland-devel alsa-lib-devel
cargo build --release
```

The program is `target/release/sharel`. Run it once and it adds itself to
the application launcher; "Start ShareL when I log in" in the settings keeps
it running.

## Command line

```
sharel              Start ShareL in the tray (opens the settings if already running)
sharel capture      Pick a region and save a screenshot
sharel gif          Pick a region and record a GIF; run again to stop
sharel video        Pick a region and record a video; run again to stop
sharel stop         Stop the current recording
sharel settings     Open the settings window
sharel folder       Open the captures folder
sharel quit         Quit ShareL
sharel check        Report what works on this desktop
sharel install      Install the launcher entry (also done on every start)
sharel uninstall    Remove the launcher entry and the autostart entry
```

The commands talk to the running ShareL and start it when needed, so they
can be bound to keys or buttons anywhere.

## Good to know

- If another application already holds a shortcut, ShareL says so at
  startup and in the settings instead of fighting over it. On a stock
  Plasma, `Print` and `Shift+Print` belong to Spectacle.
- ShareL's own windows are left out of recordings (that is what keeps the
  red frame out), so the settings window cannot be recorded. Screenshots
  include them.
- GIFs and videos are put on the clipboard as a file, ready to paste into a
  file manager or a chat; screenshots as an image.

## Development

`cargo test` runs the unit tests; the video tests need `ffmpeg` and
`ffprobe` and encode a few tiny clips.

`examples/` holds tools for driving ShareL inside a throwaway nested
compositor (`kwin_wayland --virtual`) rather than the real desktop:
`fakeinput` injects pointer and keyboard input, `shot` saves what the
nested screen shows, and `regions` prints what the region detector finds in
an image. `profile` times the screen grab and the region search on the
current desktop.

Created in [T3 Code](https://t3.codes).
