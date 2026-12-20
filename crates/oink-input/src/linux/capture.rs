//! InputCapture + libei 接收循环。
//!
//! 本模块为 Linux 移植新增（GPL-3.0-only，遵循项目许可）。

use super::State;
use crate::capture_loop;
use dbus::arg::messageitem::MessageItem;
use dbus::message::Message;
use oink_foundation::Point;
use oink_foundation::input::{CaptureMode, Disposition};
use oink_foundation::input::{CapturedEvent, InputEvent, ScrollPhase, ScrollUnit, SourceKind};
use oink_linux::bus::{self, Bus, as_array, as_f64, as_i32, as_u32, dict_get, object_path};
use oink_linux::ei;
use std::sync::{atomic::Ordering, mpsc};
use std::time::{Duration, Instant};

const IFACE: &str = "org.freedesktop.portal.InputCapture";
const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const CAP_KEYBOARD: u32 = 1;
const CAP_POINTER: u32 = 2;

struct Session {
    bus: Bus,
    path: String,
    signals: mpsc::Receiver<Signal>,
    ei: ei::EiContext,
    activation: Option<(u32, Instant)>,
    enabled: bool,
    seat_bound: bool,
    zones: Vec<Zone>,
    sequences: std::collections::HashMap<usize, u32>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(msg) = Message::new_method_call(DEST, self.path.as_str(), "org.freedesktop.portal.Session", "Close") {
            let _ = self.bus.send_no_reply(msg);
        }
    }
}

impl Session {
    // Only this worker waits for Request responses. It never enables capture.
    fn authorize() -> Result<Self, String> {
        let bus = Bus::connect()?;
        let version = capture_version(&bus)?;
        tracing::info!(version, "InputCapture portal version");
        let path = create_session(&bus, version)?;
        let (tx, signals) = mpsc::channel();
        install_signals(&bus, &path, tx)?;
        let mut session = Self {
            bus,
            path,
            signals,
            ei: ei::EiContext::new_receiver().ok_or("libei receiver")?,
            activation: None,
            enabled: false,
            seat_bound: false,
            zones: Vec::new(),
            sequences: Default::default(),
        };
        if version >= 2 {
            start_session(&session.bus, &session.path)?;
        }
        let fd = connect_eis(&session.bus, &session.path)?;
        session
            .ei
            .setup_fd(fd)
            .map_err(|code| format!("libei EIS fd: {code}"))?;
        session.configure()
    }

    fn configure(mut self) -> Result<Self, String> {
        let (zones, zone_set) = get_zones(&self.bus, &self.path)?;
        set_barriers(&self.bus, &self.path, &zones, zone_set)?;
        self.zones = zones;
        Ok(self)
    }

    fn release(&mut self, state: &State, at: Option<Point>) -> Result<(), String> {
        state.receiving.store(false, Ordering::Release);
        let Some((id, _)) = self.activation.take() else {
            return Ok(());
        };
        self.release_at(id, at)
    }

    fn release_at(&self, id: u32, at: Option<Point>) -> Result<(), String> {
        let mut options = vec![("activation_id", MessageItem::UInt32(id))];
        if let Some(p) = at.and_then(|p| constrain(p, &self.zones)) {
            options.push((
                "cursor_position",
                MessageItem::Struct(vec![MessageItem::Double(p.x), MessageItem::Double(p.y)]),
            ));
        }
        let msg = Message::new_method_call(DEST, PATH, IFACE, "Release")
            .map_err(|e| e.to_string())?
            .append1(object_path(&self.path))
            .append1(bus::dict_sv(options));
        self.bus.call_method(msg, Duration::from_millis(500)).map(|_| ())
    }

    fn tick(&mut self, state: &State, requested: bool) -> Result<(), String> {
        let requested = requested && self.seat_bound;
        if requested != self.enabled {
            if requested {
                enable(&self.bus, &self.path)?;
                tracing::info!("InputCapture barriers enabled");
                state.attached.store(true, Ordering::Release);
                capture_loop::capture_available(true);
            } else {
                state.attached.store(false, Ordering::Release);
                self.release(state, None)?;
                disable_or_release(&self.bus, &self.path, "Disable")?;
                capture_loop::capture_detached();
            }
            self.enabled = requested;
        }
        while let Ok(signal) = self.signals.try_recv() {
            match signal {
                Signal::Activated(id, point) if requested => {
                    state.return_requested.store(false, Ordering::Release);
                    state.set_cursor(constrain(point, &self.zones).ok_or("Invalid activation position")?);
                    state.receiving.store(true, Ordering::Release);
                    self.activation = Some((id, Instant::now()));
                }
                Signal::Activated(..) => {}
                Signal::Deactivated(id) => {
                    if self.activation.is_some_and(|(active, _)| active == id) {
                        self.activation = None;
                        state.receiving.store(false, Ordering::Release);
                        capture_loop::capture_detached();
                        if requested {
                            capture_loop::capture_available(true);
                        }
                    }
                }
                Signal::Closed => return Err("InputCapture closed".into()),
                Signal::Disabled if !requested => {}
                Signal::Disabled => return Err("InputCapture disabled".into()),
                Signal::ZonesChanged => return Err("InputCapture zones changed".into()),
            }
        }
        if state.return_requested.swap(false, Ordering::AcqRel) {
            self.release(state, Some(state.cursor()))?;
        }
        self.ei.dispatch();
        // Bound each batch so a busy mouse cannot starve router deadlines.
        for _ in 0..256 {
            let Some(event) = self.ei.next_event() else { break };
            match event.kind() {
                ei::EVENT_SEAT_ADDED => {
                    if !event.bind_seat() {
                        return Err("EIS seat missing".into());
                    }
                    self.seat_bound = true;
                    state.authorized.store(true, Ordering::Release);
                }
                ei::EVENT_DISCONNECT | ei::EVENT_SEAT_REMOVED => return Err("EIS disconnected".into()),
                ei::EVENT_DEVICE_START_EMULATING => {
                    self.sequences
                        .insert(event.device() as usize, event.emulating_sequence());
                }
                ei::EVENT_DEVICE_STOP_EMULATING | ei::EVENT_DEVICE_REMOVED | ei::EVENT_DEVICE_PAUSED => {
                    self.sequences.remove(&(event.device() as usize));
                }
                _ if self
                    .activation
                    .is_some_and(|(id, _)| self.sequences.get(&(event.device() as usize)) == Some(&id))
                    && requested
                    && state.safety.snapshot().active()
                    && super::unlocked() =>
                {
                    let local = matches!(
                        *state.mode.lock().unwrap_or_else(|e| e.into_inner()),
                        CaptureMode::Local
                    );
                    let result = translate_event(&event, local.then(|| state.cursor()));
                    if state.return_requested.swap(false, Ordering::AcqRel)
                        || result == Some(Disposition::Pass)
                            && matches!(
                                *state.mode.lock().unwrap_or_else(|e| e.into_inner()),
                                CaptureMode::Local
                            )
                    {
                        self.release(state, Some(state.cursor()))?;
                    }
                }
                _ => {}
            }
        }
        // A barrier with no matching peer must never trap the desktop.
        if self
            .activation
            .is_some_and(|(_, start)| start.elapsed() >= Duration::from_millis(150))
            && matches!(
                *state.mode.lock().unwrap_or_else(|e| e.into_inner()),
                CaptureMode::Local
            )
        {
            self.release(state, Some(state.cursor()))?;
        }
        Ok(())
    }
}

pub(super) fn run(state: &State) {
    let mut session: Option<Session> = None;
    let mut pending = None;
    let mut failed = false;
    let mut was_available = false;
    let portal = oink_linux::portal::Portal::global();
    let mut retry_generation = portal.retry_generation();
    while !state.capture_stop.load(Ordering::Acquire) {
        let (deadline, stopped) = capture_loop::poll(Instant::now());
        if stopped {
            break;
        }
        let safe = super::unlocked();
        let available = safe && portal.is_ready();
        if was_available && !available {
            state.release_held();
        }
        was_available = available;
        let requested = available && state.safety.snapshot().active() && capture_loop::capture_requested();
        // Both rights are required before the router requests capture. Authorize
        // independently, then leave barriers disabled until it actually asks.
        let may_authorize = available && state.safety.snapshot().active();
        let generation = portal.retry_generation();
        if retry_generation != generation {
            retry_generation = generation;
            failed = false;
        }
        if may_authorize && !failed && session.is_none() && pending.is_none() {
            let (tx, rx) = mpsc::channel();
            let thread = std::thread::current();
            pending = Some(rx);
            let _ = std::thread::Builder::new()
                .name("oink-capture-auth".into())
                .spawn(move || {
                    let _ = tx.send(Session::authorize());
                    thread.unpark();
                });
        }
        if let Some(rx) = &pending {
            match rx.try_recv() {
                Ok(Ok(ready)) => {
                    session = Some(ready);
                    pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                other => {
                    if let Ok(Err(error)) = other {
                        tracing::warn!(%error,"InputCapture authorization failed");
                    }
                    pending = None;
                    state.authorized.store(false, Ordering::Release);
                    failed = true;
                    capture_loop::capture_available(false);
                }
            }
        }
        if let Some(current) = &mut session
            && let Err(error) = current.tick(state, requested)
        {
            tracing::warn!(%error,"Wayland InputCapture unavailable");
            state.receiving.store(false, Ordering::Release);
            state.attached.store(false, Ordering::Release);
            state.release_held();
            capture_loop::capture_detached();
            if error == "InputCapture zones changed" {
                // Reconfigure the same grant. A monitor hotplug cannot authorize
                // a second session or prompt the user to grant access again.
                let mut current = session.take().expect("active session");
                let _ = current.release(state, None);
                current.sequences.clear();
                current.enabled = false;
                let (tx, rx) = mpsc::channel();
                pending = Some(rx);
                let thread = std::thread::current();
                let _ = std::thread::Builder::new()
                    .name("oink-capture-zones".into())
                    .spawn(move || {
                        let _ = tx.send(current.configure());
                        thread.unpark();
                    });
            } else {
                state.authorized.store(false, Ordering::Release);
                session = None;
                failed = true;
                capture_loop::capture_available(false);
            }
        }
        let interval = if session.is_some() {
            Duration::from_millis(2)
        } else {
            Duration::from_millis(25)
        };
        std::thread::park_timeout(
            deadline.map_or(interval, |d| d.saturating_duration_since(Instant::now()).min(interval)),
        );
    }
    state.attached.store(false, Ordering::Release);
    state.authorized.store(false, Ordering::Release);
    if let Some(mut session) = session {
        let _ = session.release(state, None);
    }
    state.receiving.store(false, Ordering::Release);
}

enum Signal {
    Activated(u32, Point),
    Deactivated(u32),
    Disabled,
    ZonesChanged,
    Closed,
}

fn install_signals(bus: &Bus, session: &str, tx: mpsc::Sender<Signal>) -> Result<(), String> {
    let expected_path = session.to_owned();
    let closed = tx.clone();
    bus.add_signal("org.freedesktop.portal.Session", "Closed", move |msg| {
        if msg.path().is_some_and(|path| &*path == expected_path) {
            let _ = closed.send(Signal::Closed);
        }
    })?;
    for name in ["Activated", "Deactivated", "Disabled", "ZonesChanged"] {
        let expected = session.to_string();
        let sender = tx.clone();
        bus.add_signal(IFACE, name, move |msg| {
            let items = msg.get_items();
            if items.first().and_then(bus::as_str) != Some(expected.as_str()) {
                return;
            }
            let option = |key| items.get(1).and_then(|options| dict_get(options, key));
            let id = option("activation_id").and_then(as_u32);
            let signal = match name {
                "Activated" => match (id, option("cursor_position").and_then(pair_f64)) {
                    (Some(id), Some((x, y))) => Signal::Activated(id, Point::new(x, y)),
                    _ => Signal::Disabled,
                },
                "Deactivated" => id.map_or(Signal::Disabled, Signal::Deactivated),
                "ZonesChanged" => Signal::ZonesChanged,
                _ => Signal::Disabled,
            };
            let _ = sender.send(signal);
        })?;
    }
    Ok(())
}

// The dispatcher may list v2 methods even if the GNOME backend only implements v1.
fn capture_version(bus: &Bus) -> Result<u32, String> {
    let msg = Message::new_method_call(DEST, PATH, "org.freedesktop.DBus.Properties", "Get")
        .map_err(|e| e.to_string())?
        .append2(IFACE, "version");
    let reply = bus.call_method(msg, Duration::from_secs(5))?;
    match reply.get_items().first().map(MessageItem::peel) {
        Some(MessageItem::UInt32(version)) if *version > 0 => Ok(*version),
        _ => Err("InputCapture version unavailable".into()),
    }
}

fn create_session(bus: &Bus, version: u32) -> Result<String, String> {
    if version == 1 {
        // v1 creates and authorizes in one request. Never retry a denial via another API.
        let result =
            oink_linux::portal::portal_request(bus, IFACE, "CreateSession", Duration::from_secs(120), |msg, token| {
                let options = oink_linux::portal::options_dict(
                    vec![
                        ("session_handle_token", MessageItem::Str("oink_input_capture".into())),
                        ("capabilities", MessageItem::UInt32(CAP_KEYBOARD | CAP_POINTER)),
                    ],
                    Some(token),
                );
                Ok(msg.append2("", options))
            })
            .map_err(|e| e.to_string())?;
        validate_grant(&result)?;
        return dict_get(&result, "session_handle")
            .and_then(bus::as_str)
            .filter(|path| dbus::Path::new(*path).is_ok())
            .map(str::to_owned)
            .ok_or_else(|| "InputCapture v1 invalid session_handle".into());
    }
    let options = bus::dict_sv(vec![(
        "session_handle_token",
        MessageItem::Str("oink_input_capture".into()),
    )]);
    let msg = Message::new_method_call(DEST, PATH, IFACE, "CreateSession2")
        .map_err(|e| e.to_string())?
        .append1(options);
    let reply = bus.call_method(msg, Duration::from_secs(10))?;
    let result = reply
        .get_items()
        .into_iter()
        .next()
        .ok_or("InputCapture CreateSession2 没有返回结果")?;
    bus::as_str(&result)
        .or_else(|| dict_get(&result, "session_handle").and_then(bus::as_str))
        .map(str::to_string)
        .ok_or_else(|| "InputCapture 没有 session_handle".to_string())
}

fn start_session(bus: &Bus, session: &str) -> Result<(), String> {
    let results = oink_linux::portal::portal_request(bus, IFACE, "Start", Duration::from_secs(120), |msg, token| {
        Ok(msg
            .append1(object_path(session))
            .append1(MessageItem::Str(String::new()))
            .append1(oink_linux::portal::options_dict(
                vec![("capabilities", MessageItem::UInt32(CAP_KEYBOARD | CAP_POINTER))],
                Some(token),
            )))
    })
    .map_err(|e| e.to_string())?;
    validate_grant(&results)
}

fn validate_grant(results: &MessageItem) -> Result<(), String> {
    let required = CAP_POINTER | CAP_KEYBOARD;
    if !matches!(dict_get(results, "capabilities"), Some(MessageItem::UInt32(caps)) if caps & required == required) {
        return Err("InputCapture requires keyboard and pointer access".into());
    }
    Ok(())
}

fn connect_eis(bus: &Bus, session: &str) -> Result<std::os::unix::io::RawFd, String> {
    let msg = Message::new_method_call(DEST, PATH, IFACE, "ConnectToEIS")
        .map_err(|e| e.to_string())?
        .append1(object_path(session))
        .append1(bus::empty_dict());
    let reply = bus.call_method(msg, Duration::from_secs(10))?;
    match reply.get_items().into_iter().next() {
        Some(MessageItem::UnixFd(fd)) => Ok(fd.into_fd()),
        _ => Err("InputCapture ConnectToEIS 没有返回 fd".into()),
    }
}

fn get_zones(bus: &Bus, session: &str) -> Result<(Vec<(u32, u32, i32, i32)>, u32), String> {
    let results = oink_linux::portal::portal_request(bus, IFACE, "GetZones", Duration::from_secs(10), |msg, token| {
        Ok(msg
            .append1(object_path(session))
            .append1(oink_linux::portal::options_dict(Vec::new(), Some(token))))
    })
    .map_err(|e| e.to_string())?;
    let zones = dict_get(&results, "zones")
        .and_then(as_array)
        .ok_or("InputCapture GetZones 缺少 zones")?;
    let mut out = Vec::new();
    for zone in zones {
        let f = as_array(zone).ok_or("InputCapture zone 类型错误")?;
        if f.len() >= 4 {
            out.push((
                as_u32(&f[0]).unwrap_or(0),
                as_u32(&f[1]).unwrap_or(0),
                as_i32(&f[2]).unwrap_or(0),
                as_i32(&f[3]).unwrap_or(0),
            ));
        }
    }
    if out.is_empty() {
        return Err("InputCapture 没有可用屏幕区域".into());
    }
    let zone_set = dict_get(&results, "zone_set")
        .and_then(as_u32)
        .ok_or("InputCapture GetZones 缺少 zone_set")?;
    Ok((out, zone_set))
}

type Zone = (u32, u32, i32, i32);
type Barrier = (i32, i32, i32, i32);

// Activated can report a point beyond a barrier. Project it onto the nearest
// logical monitor, never into a gap or onto a neighbouring shared edge.
fn constrain(p: Point, zones: &[Zone]) -> Option<Point> {
    if !p.x.is_finite() || !p.y.is_finite() {
        return None;
    }
    let distance = |q: &Point| (q.x - p.x).hypot(q.y - p.y);
    zones
        .iter()
        .filter_map(|&(w, h, x, y)| {
            if w == 0 || h == 0 {
                return None;
            }
            let (x, y) = (f64::from(x), f64::from(y));
            Some(Point::new(
                p.x.clamp(x, x + f64::from(w - 1)),
                p.y.clamp(y, y + f64::from(h - 1)),
            ))
        })
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
}

#[test]
fn capture_needs_both_grants() {
    assert!(validate_grant(&bus::empty_dict()).is_err());
    for caps in 0..=7 {
        let grant = bus::dict_sv(vec![("capabilities", MessageItem::UInt32(caps))]);
        assert_eq!(validate_grant(&grant).is_ok(), caps & 3 == 3);
    }
}

#[test]
fn activation_and_return_remain_in_logical_zones() {
    let zones = [(1920, 1200, 0, 0), (800, 600, -800, 100)];
    assert_eq!(
        constrain(Point::new(1942.5, 42.5), &zones),
        Some(Point::new(1919.0, 42.5))
    );
    assert_eq!(
        constrain(Point::new(-812.0, 70.0), &zones),
        Some(Point::new(-800.0, 100.0))
    );
    assert!(constrain(Point::new(f64::NAN, 0.0), &zones).is_none());
    assert!(constrain(Point::new(0.0, 0.0), &[]).is_none());
}

// The fixed coordinate is the edge. The two endpoints along it are inclusive.
// Remove the parts shared with another monitor so ordinary local travel is free.
fn outside_edges(zones: &[Zone]) -> Vec<Barrier> {
    let mut edges = Vec::new();
    for &(w, h, x, y) in zones {
        if w == 0 || h == 0 {
            continue;
        }
        let right = x.saturating_add_unsigned(w);
        let bottom = y.saturating_add_unsigned(h);
        for (vertical, fixed, start, end, far) in [
            (true, x, y, bottom, false),
            (true, right, y, bottom, true),
            (false, y, x, right, false),
            (false, bottom, x, right, true),
        ] {
            let mut spans = vec![(start, end)];
            for &(ow, oh, ox, oy) in zones {
                let (origin, size, a, b) = if vertical {
                    (ox, ow, oy, oy.saturating_add_unsigned(oh))
                } else {
                    (oy, oh, ox, ox.saturating_add_unsigned(ow))
                };
                if fixed
                    != (if far {
                        origin
                    } else {
                        origin.saturating_add_unsigned(size)
                    })
                {
                    continue;
                }
                spans = spans
                    .into_iter()
                    .flat_map(|(lo, hi)| [(lo, hi.min(a)), (lo.max(b), hi)])
                    .filter(|(lo, hi)| lo < hi)
                    .collect();
            }
            for (lo, hi) in spans {
                if hi.saturating_sub(lo) < 2 {
                    continue;
                }
                edges.push(if vertical {
                    (fixed, lo, fixed, hi - 1)
                } else {
                    (lo, fixed, hi - 1, fixed)
                });
            }
        }
    }
    edges
}

#[test]
fn barriers_skip_shared_edges_and_include_last_pixel() {
    let edges = outside_edges(&[(100, 100, -100, 0), (100, 50, 0, 25)]);
    assert!(edges.contains(&(-100, 0, -100, 99)));
    assert!(edges.contains(&(0, 0, 0, 24)));
    assert!(edges.contains(&(0, 75, 0, 99)));
    assert!(!edges.contains(&(0, 25, 0, 74)));
    assert!(edges.contains(&(0, 75, 99, 75)));
}

fn set_barriers(bus: &Bus, session: &str, zones: &[(u32, u32, i32, i32)], zone_set: u32) -> Result<(), String> {
    let mut barriers = Vec::new();
    let mut id = 1u32;
    for (a, b, c, d) in outside_edges(zones) {
        barriers.push(bus::dict_sv(vec![
            ("barrier_id", MessageItem::UInt32(id)),
            (
                "position",
                MessageItem::Struct(vec![
                    MessageItem::Int32(a),
                    MessageItem::Int32(b),
                    MessageItem::Int32(c),
                    MessageItem::Int32(d),
                ]),
            ),
        ]));
        id += 1;
    }
    let array = MessageItem::new_array(barriers).map_err(|_| "构造 InputCapture barriers 失败".to_string())?;
    let results = oink_linux::portal::portal_request(
        bus,
        IFACE,
        "SetPointerBarriers",
        Duration::from_secs(10),
        |msg, token| {
            Ok(msg
                .append1(object_path(session))
                .append1(oink_linux::portal::options_dict(Vec::new(), Some(token)))
                .append1(array)
                .append1(MessageItem::UInt32(zone_set)))
        },
    )
    .map_err(|e| e.to_string())?;
    if dict_get(&results, "failed_barriers")
        .and_then(as_array)
        .is_some_and(|failed| failed.len() == (id - 1) as usize)
    {
        return Err("InputCapture rejected all barriers".into());
    }
    Ok(())
}

fn enable(bus: &Bus, session: &str) -> Result<(), String> {
    disable_or_release(bus, session, "Enable")
}
fn disable_or_release(bus: &Bus, session: &str, method: &str) -> Result<(), String> {
    let msg = Message::new_method_call(DEST, PATH, IFACE, method)
        .map_err(|e| e.to_string())?
        .append1(object_path(session))
        .append1(bus::empty_dict());
    bus.call_method(msg, Duration::from_millis(500)).map(|_| ())
}

fn pair_f64(item: &MessageItem) -> Option<(f64, f64)> {
    let f = as_array(item)?;
    Some((as_f64(f.first()?)?, as_f64(f.get(1)?)?))
}

fn translate_event(event: &oink_linux::ei::EiEvent, cursor: Option<Point>) -> Option<Disposition> {
    let kind = event.kind();
    static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let now = ORIGIN.get_or_init(Instant::now).elapsed().as_micros() as u64;
    let translated = match kind {
        oink_linux::ei::EVENT_POINTER_MOTION => {
            let (dx, dy) = event.pointer_delta();
            Some(InputEvent::PointerDelta { dx, dy })
        }
        oink_linux::ei::EVENT_BUTTON_BUTTON => {
            let (b, p) = event.button();
            Some(InputEvent::Button {
                button: oink_linux::keymap::evdev_to_button(b),
                pressed: p,
            })
        }
        oink_linux::ei::EVENT_SCROLL_DELTA => {
            let (dx, dy) = event.scroll_delta();
            Some(InputEvent::Scroll {
                dx: -dx,
                dy: -dy,
                unit: ScrollUnit::Pixel,
                phase: ScrollPhase::None,
                wheel_steps: None,
            })
        }
        oink_linux::ei::EVENT_SCROLL_DISCRETE => {
            let (dx, dy) = event.scroll_discrete();
            Some(InputEvent::Scroll {
                dx: -f64::from(dx) / 120.0,
                dy: -f64::from(dy) / 120.0,
                unit: ScrollUnit::Line,
                phase: ScrollPhase::None,
                wheel_steps: None,
            })
        }
        oink_linux::ei::EVENT_KEYBOARD_KEY => {
            let (k, p) = event.key();
            oink_linux::keymap::evdev_to_hid(k).map(|code| InputEvent::Key { code, pressed: p })
        }
        _ => None,
    };
    if let Some(input) = translated {
        let source = if kind == oink_linux::ei::EVENT_KEYBOARD_KEY {
            SourceKind::Keyboard
        } else {
            SourceKind::Mouse
        };
        let event = CapturedEvent {
            physical: true,
            event: input,
            source,
            time_us: now,
            cursor,
        };
        Some(crate::capture_loop::event(&event))
    } else {
        None
    }
}

#[test]
#[ignore = "run through tests/portal/mock.py on a private D-Bus only"]
fn private_portal_roundtrip() {
    use oink_linux::portal::{Portal, Status};
    let check = dbus::blocking::Connection::new_session().unwrap();
    let daemon = check.with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", Duration::from_secs(1));
    let owner = |name: &str| -> (String,) {
        daemon
            .method_call("org.freedesktop.DBus", "GetNameOwner", (name,))
            .expect("private fixture missing")
    };
    let fixture = owner("org.oink.PrivateFixture");
    assert_eq!(fixture, owner(DEST));
    assert_eq!(fixture, owner("org.gnome.ScreenSaver"));
    let portal = Portal::global();
    let wait = |condition: &dyn Fn() -> bool| {
        let start = Instant::now();
        while !condition() {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "portal status: {:?}",
                portal.status()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait(&|| matches!(portal.status(), Status::Unavailable(_)));
    assert!(!portal.clipboard_ready());
    portal.request_access();
    wait(&|| portal.clipboard_ready() && !portal.selection_mimes().is_empty());
    assert!(portal.pointer_motion_absolute(0.0, 0.0).is_err());
    portal.pointer_motion_absolute(-1908.0, 48.0).unwrap();
    portal.pointer_motion(1.0, 2.0).unwrap();
    portal.pointer_axis(0.0, 2.0).unwrap();
    portal.pointer_axis_discrete(1, -1).unwrap();
    assert!(portal.keyboard_keycode(999, true).is_err());
    use crate::InputBackend;
    use std::sync::Arc;
    let input = super::new_input();
    let key = oink_linux::keymap::evdev_to_hid(30).unwrap();
    input
        .inject(&oink_foundation::input::InjectEvent::Key {
            code: key,
            pressed: true,
        })
        .unwrap();
    input
        .inject(&oink_foundation::input::InjectEvent::Button {
            button: oink_linux::keymap::evdev_to_button(272),
            pressed: true,
        })
        .unwrap();
    input.set_input_paused(true);
    assert!(input.held_session_keys().is_empty());
    input.set_input_paused(false);
    let (tx, rx) = mpsc::channel();
    capture_loop::install(
        Box::new(super::HandlerOwner(Arc::new(move |e| {
            tx.send(e.clone()).unwrap();
            Disposition::Swallow
        }))),
        Arc::new(|| {}),
    );
    let mut session = Session::authorize().unwrap();
    let state = &input.state;
    let start = Instant::now();
    while !session.seat_bound {
        assert!(start.elapsed() < Duration::from_secs(3));
        session.tick(state, false).unwrap();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(session.tick(state, true).is_err());
    assert!(!state.attached.load(Ordering::Acquire));
    let mut events = Vec::new();
    while events.len() < 3 {
        assert!(start.elapsed() < Duration::from_secs(3));
        session.tick(state, true).unwrap();
        events.extend(rx.try_iter());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(events.len(), 3);
    let at = Point::new(-1.0, 91.0);
    assert_eq!(events[0].cursor, Some(at));
    assert_eq!(events[0].event, InputEvent::PointerDelta { dx: 7.0, dy: -2.0 });
    assert_eq!(
        events[1].event,
        InputEvent::Key {
            code: key,
            pressed: true
        }
    );
    assert_eq!(
        events[2].event,
        InputEvent::Key {
            code: key,
            pressed: false
        }
    );
    input.set_mode(CaptureMode::Remote { park: at }).unwrap();
    input.restore_local(at).unwrap();
    session.tick(state, true).unwrap();
    assert!(!state.receiving.load(Ordering::Acquire));
    session.tick(state, false).unwrap();
    capture_loop::clear();
    assert_eq!(portal.selection_read("text/plain").unwrap(), "本地 mock".as_bytes());
    portal
        .set_selection([("text/plain".into(), "远端 mock".as_bytes().to_vec())].into())
        .unwrap();
    wait(&|| !portal.is_ready());
    assert!(!portal.clipboard_ready());
    assert!(portal.selection_read("text/plain").is_err());
    assert!(portal.pointer_motion(1.0, 0.0).is_err());
}
