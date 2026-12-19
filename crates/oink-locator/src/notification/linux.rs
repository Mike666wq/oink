//! Freedesktop notifications work without global window positioning, including
//! native Wayland sessions. Only the worker owns the session bus connection.
use std::{collections::HashMap, sync::mpsc, time::Duration};

use dbus::{arg::PropMap, blocking::Connection, message::MatchRule};
use oink_foundation::display::DisplayInfo;

use super::{Click, LIFETIME, Surface, Toast};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const TIMEOUT: Duration = Duration::from_secs(2);

pub(super) fn scale_for(_display: &DisplayInfo) -> f64 {
    // Monitor scale is already included in DisplayInfo::pixels_per_unit.
    1.0
}

pub(super) struct Backend {
    conn: Connection,
    signals: mpsc::Receiver<(u32, bool, String)>,
    // Desktop IDs are assigned by the service, independent of Queue IDs.
    active: HashMap<u32, u64>,
}

impl Backend {
    pub fn new() -> Option<Self> {
        Self::connect()
            .map_err(|error| tracing::warn!(%error, "desktop notifications unavailable"))
            .ok()
    }

    fn connect() -> Result<Self, dbus::Error> {
        let conn = Connection::new_session()?;
        let (send, signals) = mpsc::channel();
        let action = send.clone();
        let rule = |name| {
            MatchRule::new_signal(SERVICE, name)
                .with_path(PATH)
                .with_sender(SERVICE)
        };
        conn.add_match(rule("ActionInvoked"), move |(id, key): (u32, String), _, message| {
            if matches!(key.as_str(), "default" | "undo")
                && let Some(sender) = message.sender()
            {
                let _ = action.send((id, key == "undo", sender.to_string()));
            }
            true
        })?;
        conn.add_match(rule("NotificationClosed"), move |(id, _): (u32, u32), _, message| {
            if let Some(sender) = message.sender() {
                let _ = send.send((id, false, sender.to_string()));
            }
            true
        })?;
        Ok(Self {
            conn,
            signals,
            active: HashMap::new(),
        })
    }

    fn notify(&self, toast: &Toast) -> Result<u32, dbus::Error> {
        let mut actions = vec!["default".to_owned(), "Oink".to_owned()];
        if let Some(label) = &toast.undo {
            actions.extend(["undo".to_owned(), label.replace('\0', "�")]);
        }
        let timeout = if toast.persistent {
            0
        } else {
            LIFETIME.as_millis() as i32
        };
        let (id,): (u32,) = self.conn.with_proxy(SERVICE, PATH, TIMEOUT).method_call(
            SERVICE,
            "Notify",
            (
                "Oink",
                0u32,
                "",
                toast.title.replace('\0', "�"),
                escape(&toast.description),
                actions,
                PropMap::new(),
                timeout,
            ),
        )?;
        Ok(id)
    }
}

fn escape(body: &str) -> String {
    body.replace('\0', "�")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl Surface<(u64, Toast)> for Backend {
    fn present(&mut self, frames: Vec<(u64, Toast)>) {
        let proxy = self.conn.with_proxy(SERVICE, PATH, TIMEOUT);
        self.active.retain(|&desktop, local| {
            if frames.iter().any(|(id, _)| id == local) {
                return true;
            }
            let result: Result<(), _> = proxy.method_call(SERVICE, "CloseNotification", (desktop,));
            if let Err(error) = result {
                tracing::debug!(%error, "notification already closed");
            }
            false
        });
        for (local, toast) in frames {
            if self.active.values().any(|id| *id == local) {
                continue;
            }
            match self.notify(&toast) {
                Ok(id) => {
                    self.active.insert(id, local);
                }
                Err(error) => tracing::warn!(%error, "desktop notification failed"),
            }
        }
    }

    fn clicks(&mut self) -> Vec<Click> {
        for _ in 0..64 {
            if !matches!(self.conn.process(Duration::ZERO), Ok(true)) {
                break;
            }
        }
        let signals: Vec<_> = self.signals.try_iter().collect();
        if signals.is_empty() {
            return Vec::new();
        }
        // Directed signals may bypass the bus match rule. Verify the unique
        // sender before allowing a notification to undo a device operation.
        let bus = self
            .conn
            .with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", TIMEOUT);
        let owner: Result<(String,), _> = bus.method_call("org.freedesktop.DBus", "GetNameOwner", (SERVICE,));
        let Ok((owner,)) = owner else { return Vec::new() };
        dispatch(&mut self.active, &owner, signals)
    }

    fn reduced_motion(&self) -> bool {
        // The compositor owns all transitions, including accessibility settings.
        true
    }
}

fn dispatch(active: &mut HashMap<u32, u64>, owner: &str, signals: Vec<(u32, bool, String)>) -> Vec<Click> {
    signals
        .into_iter()
        .filter(|(_, _, sender)| sender == owner)
        .filter_map(|(desktop, undo, _)| active.remove(&desktop).map(|id| Click { id, undo }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_current_service_actions_only_once() {
        let mut active = HashMap::from([(15, 300), (17, 301)]);
        let signals = vec![
            (15, true, ":1.2".to_owned()),
            (14, true, ":1.1".to_owned()),
            (17, true, ":1.1".to_owned()),
            (17, false, ":1.1".to_owned()),
        ];
        assert_eq!(
            dispatch(&mut active, ":1.1", signals),
            vec![Click { id: 301, undo: true }]
        );
        assert_eq!(active, HashMap::from([(15, 300)]));
    }

    #[test]
    fn desktop_markup_is_escaped() {
        assert_eq!(escape("<b> & 设备\0"), "&lt;b&gt; &amp; 设备�");
    }
}
