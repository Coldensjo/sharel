//! KDE Plasma's global shortcut daemon, spoken to directly over D-Bus.
//!
//! It lets ShareL set and change the key combinations itself, so the
//! settings window is the one place to configure them.

use std::collections::HashMap;

use anyhow::{Context as _, Result, bail};
use zbus::blocking::{Connection, Proxy};

use super::{Action, Hotkey, Status, Trigger};

const SERVICE: &str = "org.kde.kglobalaccel";
const PATH: &str = "/kglobalaccel";
const INTERFACE: &str = "org.kde.KGlobalAccel";
const COMPONENT_INTERFACE: &str = "org.kde.kglobalaccel.Component";

/// Internal and displayed names of ShareL's shortcut group.
const COMPONENT: &str = "sharel";
const COMPONENT_LABEL: &str = "ShareL";

// KGlobalAccel's SetShortcutFlag values.
const SET_PRESENT: u32 = 2;
const NO_AUTOLOADING: u32 = 4;
const IS_DEFAULT: u32 = 8;

/// A `QKeySequence` on the wire: a struct holding four key codes.
type KeySequence = (Vec<i32>,);

pub struct KGlobalAccel {
    connection: Connection,
}

impl KGlobalAccel {
    pub fn connect(trigger: Trigger) -> Result<Self> {
        let connection = Connection::session().context("no D-Bus session bus")?;
        // Ask the bus rather than the service: calling it would start
        // kglobalacceld on desktops that merely have it installed.
        let running: bool = connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "NameHasOwner",
                &(SERVICE,),
            )?
            .body()
            .deserialize()?;
        if !running {
            bail!("kglobalaccel is not running");
        }

        let this = KGlobalAccel { connection };
        // The component object only exists once an action is registered.
        for action in Action::ALL {
            this.call("doRegister", &(action_id(action),))?;
            let default: Hotkey = action
                .default_hotkey()
                .parse()
                .expect("default hotkeys are valid");
            this.call(
                "setShortcutKeys",
                &(
                    action_id(action),
                    key_sequences(Some(&default)),
                    NO_AUTOLOADING | IS_DEFAULT,
                ),
            )?;
        }
        let component: zbus::zvariant::OwnedObjectPath = this
            .call("getComponent", &(COMPONENT,))?
            .body()
            .deserialize()?;

        let proxy = Proxy::new(&this.connection, SERVICE, component, COMPONENT_INTERFACE)?;
        let signals = proxy.receive_signal("globalShortcutPressed")?;
        std::thread::Builder::new()
            .name("sharel-kglobalaccel".into())
            .spawn(move || {
                for message in signals {
                    let Ok((_component, action, _timestamp)) =
                        message.body().deserialize::<(String, String, i64)>()
                    else {
                        continue;
                    };
                    if let Some(action) = Action::from_id(&action) {
                        trigger(action);
                    }
                }
            })?;
        Ok(this)
    }

    fn call<B>(&self, method: &str, body: &B) -> Result<zbus::Message>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        self.connection
            .call_method(Some(SERVICE), PATH, Some(INTERFACE), method, body)
            .with_context(|| format!("KGlobalAccel.{method}"))
    }
}

/// KGlobalAccel identifies an action by four strings: component and action
/// ids, then their display names.
fn action_id(action: Action) -> Vec<&'static str> {
    vec![COMPONENT, action.id(), COMPONENT_LABEL, action.label()]
}

fn key_sequences(hotkey: Option<&Hotkey>) -> Vec<KeySequence> {
    match hotkey.and_then(Hotkey::qt_code) {
        Some(code) => vec![(vec![code, 0, 0, 0],)],
        None => Vec::new(),
    }
}

impl KGlobalAccel {
    /// Replaces all registrations with `bindings`.
    pub fn bind(&mut self, bindings: &[(Action, Option<Hotkey>)]) -> HashMap<Action, Status> {
        let mut statuses = HashMap::new();
        for (action, hotkey) in bindings {
            let wanted = key_sequences(hotkey.as_ref());
            if hotkey.is_some() && wanted.is_empty() {
                statuses.insert(
                    *action,
                    Status::Failed("KDE cannot bind this key".to_owned()),
                );
                continue;
            }
            let result = self
                .call("doRegister", &(action_id(*action),))
                .and_then(|_| {
                    // NoAutoloading: use these keys, not ones KDE saved earlier.
                    // KGlobalAccel answers with the keys it actually granted.
                    self.call(
                        "setShortcutKeys",
                        &(action_id(*action), &wanted, SET_PRESENT | NO_AUTOLOADING),
                    )
                })
                .and_then(|reply| {
                    reply
                        .body()
                        .deserialize::<Vec<KeySequence>>()
                        .context("KGlobalAccel.setShortcutKeys reply")
                });
            let status = match result {
                Ok(_) if wanted.is_empty() => Status::Unset,
                Ok(granted) => {
                    let got = granted
                        .iter()
                        .any(|sequence| sequence.0.first() == wanted[0].0.first());
                    match self.other_owner(wanted[0].0[0]) {
                        // KGlobalAccel may hand the same keys to two
                        // actions, and the older one then gets the presses.
                        Some(owner) => {
                            self.release(*action);
                            Status::Conflict(owner)
                        }
                        None if got => Status::Bound,
                        None => Status::Conflict("another application".to_owned()),
                    }
                }
                Err(error) => Status::Failed(format!("{error:#}")),
            };
            statuses.insert(*action, status);
        }
        statuses
    }

    /// Who else holds `key`, as "Application (action)".
    fn other_owner(&self, key: i32) -> Option<String> {
        type Info = (
            String,
            String,
            String,
            String,
            String,
            String,
            Vec<i32>,
            Vec<i32>,
        );
        let owners: Vec<Info> = self
            .call("getGlobalShortcutsByKey", &(key,))
            .ok()?
            .body()
            .deserialize()
            .ok()?;
        owners
            .into_iter()
            .find(|owner| owner.2 != COMPONENT && owner.6.contains(&key))
            .map(|owner| format!("{} ({})", owner.3, owner.1))
    }

    /// Gives up the keys of one action.
    fn release(&self, action: Action) {
        let none: Vec<KeySequence> = Vec::new();
        if let Err(error) = self.call(
            "setShortcutKeys",
            &(action_id(action), &none, SET_PRESENT | NO_AUTOLOADING),
        ) {
            log::warn!("could not release shortcut: {error:#}");
        }
    }

    /// Releases every shortcut until the next [`KGlobalAccel::bind`], so
    /// the settings window can see the keys while recording a new one.
    pub fn suspend(&mut self) {
        for action in Action::ALL {
            if let Err(error) = self.call("setInactive", &(action_id(action),)) {
                log::warn!("could not release shortcut: {error:#}");
            }
        }
    }
}

impl Drop for KGlobalAccel {
    fn drop(&mut self) {
        // Leave the keys free for other applications while ShareL is closed.
        self.suspend();
    }
}
