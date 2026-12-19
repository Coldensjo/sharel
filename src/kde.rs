//! KDE Plasma integration over the session bus: KWin's screenshot interface
//! and a tiny KWin script that reports screen and window geometry.

use std::{
    collections::HashMap,
    io::Read,
    os::fd::OwnedFd,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::Deserialize;
use zbus::{
    blocking::{Connection, connection::Builder},
    zvariant::{Fd, OwnedValue, Value},
};

use crate::bitmap::{Bitmap, Rect};

/// Well-known bus name ShareL owns; KWin scripts call back into it.
pub const BUS_NAME: &str = "org.sharel.ShareL";
const OBJECT_PATH: &str = "/org/sharel/ShareL";

const KWIN: &str = "org.kde.KWin";
const SCREENSHOT_PATH: &str = "/org/kde/KWin/ScreenShot2";
const SCREENSHOT_IFACE: &str = "org.kde.KWin.ScreenShot2";

/// Reports the compositor's layout as JSON. Runs inside KWin (Plasma 6 API).
const LAYOUT_SCRIPT: &str = r#"
(function () {
    var result = { screens: [], windows: [], cursor: null };
    try {
        var pos = workspace.cursorPos;
        result.cursor = [Math.round(pos.x), Math.round(pos.y)];
    } catch (e) {}
    try {
        var screens = workspace.screens;
        for (var i = 0; i < screens.length; i++) {
            var g = screens[i].geometry;
            result.screens.push({
                name: String(screens[i].name),
                x: Math.round(g.x), y: Math.round(g.y),
                w: Math.round(g.width), h: Math.round(g.height),
                scale: screens[i].devicePixelRatio
            });
        }
    } catch (e) {}
    try {
        var desktop = workspace.currentDesktop;
        var stack = workspace.stackingOrder;
        // Topmost first, so the first hit under the cursor is the visible one.
        for (var j = stack.length - 1; j >= 0; j--) {
            var w = stack[j];
            if (!w || w.deleted || w.minimized || w.hidden) continue;
            if (w.desktopWindow) continue;
            if (!w.onAllDesktops && w.desktops && w.desktops.length > 0
                && w.desktops.indexOf(desktop) === -1) continue;
            var f = w.frameGeometry;
            if (f.width < 1 || f.height < 1) continue;
            result.windows.push({
                x: Math.round(f.x), y: Math.round(f.y),
                w: Math.round(f.width), h: Math.round(f.height),
                title: String(w.caption || ""),
                class: String(w.resourceClass || ""),
                pid: w.pid || 0
            });
        }
    } catch (e) {}
    callDBus("org.sharel.ShareL", "/org/sharel/ShareL", "org.sharel.ShareL",
             "Layout", JSON.stringify(result));
})();
"#;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Layout {
    #[serde(default)]
    pub screens: Vec<ScreenInfo>,
    #[serde(default)]
    pub windows: Vec<WindowInfo>,
    #[serde(default)]
    pub cursor: Option<(i32, i32)>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ScreenInfo {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    #[serde(default = "one")]
    pub scale: f64,
}

fn one() -> f64 {
    1.0
}

#[derive(Clone, Debug, Deserialize)]
pub struct WindowInfo {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub pid: i64,
}

impl WindowInfo {
    pub fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, self.h)
    }
}

impl ScreenInfo {
    pub fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, self.h)
    }
}

/// Receives the layout script's callback.
struct Callback {
    reply: Mutex<Option<mpsc::Sender<String>>>,
}

#[zbus::interface(name = "org.sharel.ShareL")]
impl Callback {
    fn layout(&self, json: &str) {
        if let Some(reply) = self.reply.lock().unwrap().take() {
            let _ = reply.send(json.to_owned());
        }
    }
}

pub struct Kde {
    connection: Connection,
    script_path: PathBuf,
    sequence: AtomicU64,
    /// Serializes layout queries: the callback carries no request id.
    query_lock: Mutex<()>,
}

impl Kde {
    /// Connects to the session bus and claims ShareL's bus name. Fails when
    /// there is no session bus or KWin is not running on it.
    pub fn connect() -> Result<Kde> {
        Self::connect_as(Some(BUS_NAME))
    }

    /// Like [`Kde::connect`], optionally without claiming the bus name. An
    /// unnamed connection can take screenshots but [`Kde::layout`] gets no
    /// answer, since the layout script calls back by name.
    pub fn connect_as(name: Option<&str>) -> Result<Kde> {
        let callback = Callback {
            reply: Mutex::new(None),
        };
        let mut builder = Builder::session().context("no D-Bus session bus")?;
        if let Some(name) = name {
            builder = builder.name(name)?;
        }
        let connection = builder
            .serve_at(OBJECT_PATH, callback)?
            .build()
            .context("connecting to the session bus")?;

        let has_kwin: bool = connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "NameHasOwner",
                &(KWIN,),
            )?
            .body()
            .deserialize()?;
        if !has_kwin {
            bail!("KWin is not running on the session bus");
        }

        let dir = crate::paths::runtime_dir();
        std::fs::create_dir_all(&dir).ok();
        let script_path = dir.join("layout.js");
        std::fs::write(&script_path, LAYOUT_SCRIPT)
            .with_context(|| format!("writing {}", script_path.display()))?;

        Ok(Kde {
            connection,
            script_path,
            sequence: AtomicU64::new(0),
            query_lock: Mutex::new(()),
        })
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Asks KWin for screens, visible windows (topmost first) and the cursor
    /// position, all in compositor (logical) coordinates.
    pub fn layout(&self, timeout: Duration) -> Result<Layout> {
        let _guard = self.query_lock.lock().unwrap();
        let (tx, rx) = mpsc::channel();
        let callback = self
            .connection
            .object_server()
            .interface::<_, Callback>(OBJECT_PATH)?;
        *callback.get().reply.lock().unwrap() = Some(tx);

        let name = format!(
            "sharel-layout-{}-{}",
            std::process::id(),
            self.sequence.fetch_add(1, Ordering::Relaxed)
        );
        let script = self.script_path.to_string_lossy().into_owned();
        let id: i32 = self
            .connection
            .call_method(
                Some(KWIN),
                "/Scripting",
                Some("org.kde.kwin.Scripting"),
                "loadScript",
                &(script.as_str(), name.as_str()),
            )
            .context("loading the KWin layout script")?
            .body()
            .deserialize()?;
        if id < 0 {
            bail!("KWin refused to load the layout script");
        }

        let run = self.connection.call_method(
            Some(KWIN),
            format!("/Scripting/Script{id}").as_str(),
            Some("org.kde.kwin.Script"),
            "run",
            &(),
        );
        let reply = match run {
            Ok(_) => rx
                .recv_timeout(timeout)
                .map_err(|_| anyhow!("KWin layout script did not answer")),
            Err(error) => Err(anyhow!(error).context("running the KWin layout script")),
        };
        // Always unload, or the script lingers in KWin until logout.
        let _ = self.connection.call_method(
            Some(KWIN),
            "/Scripting",
            Some("org.kde.kwin.Scripting"),
            "unloadScript",
            &(name.as_str(),),
        );
        callback.get().reply.lock().unwrap().take();

        let json = reply?;
        serde_json::from_str(&json).context("parsing the KWin layout")
    }

    /// Captures every screen as one image covering the whole workspace,
    /// exactly as it looks, ShareL's own windows included.
    pub fn capture_workspace(&self, include_cursor: bool) -> Result<Bitmap> {
        self.screenshot(
            "CaptureWorkspace",
            |options, fd| {
                self.connection.call_method(
                    Some(KWIN),
                    SCREENSHOT_PATH,
                    Some(SCREENSHOT_IFACE),
                    "CaptureWorkspace",
                    &(options, fd),
                )
            },
            include_cursor,
            false,
        )
    }

    /// Captures `rect`, given in compositor (logical) coordinates, leaving
    /// out ShareL's own windows where KWin can (recent releases), so the
    /// recording frame and stop button never end up in a recording.
    pub fn capture_area(&self, rect: Rect, include_cursor: bool) -> Result<Bitmap> {
        self.screenshot(
            "CaptureArea",
            |options, fd| {
                self.connection.call_method(
                    Some(KWIN),
                    SCREENSHOT_PATH,
                    Some(SCREENSHOT_IFACE),
                    "CaptureArea",
                    &(
                        rect.x,
                        rect.y,
                        rect.w.max(1) as u32,
                        rect.h.max(1) as u32,
                        options,
                        fd,
                    ),
                )
            },
            include_cursor,
            true,
        )
    }

    fn screenshot(
        &self,
        method: &str,
        call: impl FnOnce(HashMap<&str, Value<'_>>, Fd<'_>) -> zbus::Result<zbus::Message>,
        include_cursor: bool,
        hide_own_windows: bool,
    ) -> Result<Bitmap> {
        let (mut reader, writer) = std::io::pipe().context("creating a pipe")?;
        let writer: OwnedFd = writer.into();

        let mut options: HashMap<&str, Value<'_>> = HashMap::new();
        options.insert("include-cursor", Value::from(include_cursor));
        options.insert("native-resolution", Value::from(true));
        // KWin hides the caller's windows unless told otherwise; releases
        // without the option ignore it and never hide them.
        options.insert("hide-caller-windows", Value::from(hide_own_windows));

        let reply = call(options, Fd::from(&writer)).map_err(|error| {
            let hint = match &error {
                zbus::Error::MethodError(name, ..) if name.as_str().contains("NoAuthorized") => {
                    " (KWin only allows screenshots from apps whose installed .desktop file \
                     lists org.kde.KWin.ScreenShot2; run `sharel install`)"
                }
                _ => "",
            };
            anyhow!("KWin {method} failed: {error}{hint}")
        })?;
        // KWin holds its own copy of the write end; ours must close so the
        // read below ends if KWin aborts midway.
        drop(writer);

        let meta: HashMap<String, OwnedValue> = reply.body().deserialize()?;
        let number = |key: &str| -> Result<u32> {
            let value = meta
                .get(key)
                .with_context(|| format!("KWin screenshot reply has no `{key}`"))?;
            u32::try_from(value).map_err(|_| anyhow!("KWin screenshot `{key}` is not a number"))
        };
        let width = number("width")?;
        let height = number("height")?;
        let stride = number("stride")? as usize;
        let format = number("format")?;
        if width == 0 || height == 0 || stride < width as usize * 4 {
            bail!("KWin returned an empty screenshot ({width}x{height}, stride {stride})");
        }

        let mut raw = vec![0u8; stride * height as usize];
        reader
            .read_exact(&mut raw)
            .context("reading screenshot pixels from KWin")?;

        decode_qimage(width, height, stride, format, raw)
    }
}

/// Converts raw `QImage` bytes into a [`Bitmap`]. `format` is a
/// `QImage::Format` value; KWin uses the 32-bit ones.
fn decode_qimage(
    width: u32,
    height: u32,
    stride: usize,
    format: u32,
    raw: Vec<u8>,
) -> Result<Bitmap> {
    // QImage::Format: 4 = RGB32, 5 = ARGB32, 6 = ARGB32_Premultiplied
    // (all B,G,R,A in memory on little endian); 16 = RGBX8888,
    // 17 = RGBA8888, 18 = RGBA8888_Premultiplied (R,G,B,A in memory).
    let swap_red_blue = match format {
        4 | 5 | 6 => false,
        16 | 17 | 18 => true,
        other => bail!("unsupported KWin screenshot pixel format {other}"),
    };
    let row_bytes = width as usize * 4;
    let mut data = if stride == row_bytes {
        raw
    } else {
        let mut packed = Vec::with_capacity(row_bytes * height as usize);
        for row in raw.chunks_exact(stride) {
            packed.extend_from_slice(&row[..row_bytes]);
        }
        packed
    };
    for px in data.chunks_exact_mut(4) {
        if swap_red_blue {
            px.swap(0, 2);
        }
        px[3] = 255;
    }
    Ok(Bitmap::new(width, height, data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_padded_bgra_rows() {
        // 2x1 image with 4 bytes of row padding.
        let raw = vec![1, 2, 3, 0, 4, 5, 6, 0, 9, 9, 9, 9];
        let bitmap = decode_qimage(2, 1, 12, 6, raw).unwrap();
        assert_eq!(bitmap.rgb(0, 0), Some([3, 2, 1]));
        assert_eq!(bitmap.rgb(1, 0), Some([6, 5, 4]));
    }

    #[test]
    fn decodes_rgba_order() {
        let bitmap = decode_qimage(1, 1, 4, 17, vec![10, 20, 30, 40]).unwrap();
        assert_eq!(bitmap.rgb(0, 0), Some([10, 20, 30]));
        assert_eq!(bitmap.data[3], 255);
    }

    #[test]
    fn rejects_unknown_formats() {
        assert!(decode_qimage(1, 1, 4, 99, vec![0; 4]).is_err());
    }

    #[test]
    fn parses_layout_json() {
        let layout: Layout = serde_json::from_str(
            r#"{"screens":[{"name":"DP-1","x":0,"y":0,"w":1920,"h":1080,"scale":1.5}],
                "windows":[{"x":10,"y":20,"w":300,"h":200,"title":"t","class":"c","pid":42}],
                "cursor":[5,6]}"#,
        )
        .unwrap();
        assert_eq!(layout.screens[0].rect(), Rect::new(0, 0, 1920, 1080));
        assert_eq!(layout.windows[0].rect(), Rect::new(10, 20, 300, 200));
        assert_eq!(layout.cursor, Some((5, 6)));
    }
}
