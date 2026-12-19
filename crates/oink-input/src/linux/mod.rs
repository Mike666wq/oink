//! Linux Wayland 输入后端。
//!
//! 远程注入走 xdg-desktop-portal RemoteDesktop，并用原子 session gate 与
//! GNOME ScreenSaver 观察阻止暂停或锁屏时的新输入，清理时仅尝试释放已记录的键。
//! InputCapture/libei 的捕获线程保留独立生命周期，门户不可用时报告不可用而不
//! 伪造物理事件。
//!
//! 本模块为 Linux 移植新增（GPL-3.0-only，遵循项目许可）。

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
mod capture;
mod settings;
use crate::win_actions::{GestureMapper, WinAction};
use oink_linux::portal::Portal;

use oink_foundation::Point;
use oink_foundation::input::{
    CaptureMode, CapturedEvent, Disposition, FeelProfile, InjectEvent, InputPermissions, KeyCode, MouseButton,
    PermissionState, ScrollPhase, ScrollUnit, SourceKind,
};

use crate::{EventHandler, InputBackend, InputError};

// ScreenSaver.Lock can return before ActiveChanged. Close the input gate
// throughout that interval, without claiming an unobserved lock as fact.
static LOCK_PENDING: AtomicBool = AtomicBool::new(false);

fn unlocked() -> bool {
    !LOCK_PENDING.load(Ordering::Acquire) && oink_linux::lock::locked() == Some(false)
}

struct State {
    safety: Arc<crate::session_gate::SessionGate>,
    mode: Mutex<CaptureMode>,
    cursor_x: AtomicU64,
    cursor_y: AtomicU64,
    held_keys: Mutex<HashSet<KeyCode>>,
    held_buttons: Mutex<HashSet<MouseButton>>,
    injection: Mutex<GestureMapper>,
    authorized: AtomicBool,
    attached: AtomicBool,
    receiving: AtomicBool,
    return_requested: AtomicBool,
    capture_stop: AtomicBool,
    capture: Mutex<Option<JoinHandle<()>>>,
}

impl State {
    fn cursor(&self) -> Point {
        Point::new(
            f64::from_bits(self.cursor_x.load(Ordering::Acquire)),
            f64::from_bits(self.cursor_y.load(Ordering::Acquire)),
        )
    }
    fn set_cursor(&self, p: Point) {
        self.cursor_x.store(p.x.to_bits(), Ordering::Release);
        self.cursor_y.store(p.y.to_bits(), Ordering::Release);
    }
    fn release_held(&self) {
        let mut mapper = self.injection.lock().unwrap_or_else(|e| e.into_inner());
        *mapper = GestureMapper::default();
        if self.held_buttons.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
            && self.held_keys.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
        {
            return;
        }
        let portal = oink_linux::portal::Portal::global();
        if portal.is_ready() {
            let mut buttons = self.held_buttons.lock().unwrap_or_else(|e| e.into_inner());
            for button in buttons.drain() {
                let _ = portal.pointer_button(oink_linux::keymap::button_to_evdev(button), false);
            }
            let mut keys = self.held_keys.lock().unwrap_or_else(|e| e.into_inner());
            for key in keys.drain() {
                if let Some(code) = oink_linux::keymap::hid_to_evdev(key) {
                    let _ = portal.keyboard_keycode(code, false);
                }
            }
        } else {
            self.held_buttons.lock().unwrap_or_else(|e| e.into_inner()).clear();
            self.held_keys.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }
}

pub(crate) fn backend() -> Result<Box<dyn InputBackend>, InputError> {
    let p = Point::new(0.0, 0.0);
    Ok(Box::new(LinuxInput {
        state: Arc::new(State {
            safety: Arc::new(crate::session_gate::SessionGate::default()),
            mode: Mutex::new(CaptureMode::Local),
            cursor_x: AtomicU64::new(p.x.to_bits()),
            cursor_y: AtomicU64::new(p.y.to_bits()),
            held_keys: Mutex::new(HashSet::new()),
            held_buttons: Mutex::new(HashSet::new()),
            injection: Mutex::new(GestureMapper::default()),
            authorized: AtomicBool::new(false),
            attached: AtomicBool::new(false),
            receiving: AtomicBool::new(false),
            return_requested: AtomicBool::new(false),
            capture_stop: AtomicBool::new(false),
            capture: Mutex::new(None),
        }),
    }))
}

struct LinuxInput {
    state: Arc<State>,
}

struct HandlerOwner(EventHandler);

impl crate::capture_loop::CaptureLoop for HandlerOwner {
    fn set_wake(&mut self, _wake: crate::capture_loop::Wake) {}
    fn event(&mut self, event: &CapturedEvent) -> Disposition {
        (self.0)(event)
    }
    fn poll(&mut self, _now: std::time::Instant) -> Option<std::time::Instant> {
        None
    }
    fn stopped(&self) -> bool {
        false
    }
}

impl LinuxInput {
    fn check_injection(&self) -> Result<Arc<oink_linux::portal::Portal>, InputError> {
        if !self.state.safety.snapshot().active() || self.state.capture_stop.load(Ordering::Acquire) || !unlocked() {
            return Err(InputError::NotStarted);
        }
        let portal = oink_linux::portal::Portal::global();
        if !portal.is_ready() {
            return Err(InputError::PermissionDenied(format!(
                "Wayland 门户尚未授权：{:?}",
                portal.status()
            )));
        }
        Ok(portal)
    }

    // The caller serializes this with ordinary injection and pause cleanup.
    fn gesture_chord(&self, portal: &Portal, keys: &[KeyCode], wheel: Option<i32>) -> Result<(), InputError> {
        let mut held = self.state.held_keys.lock().unwrap_or_else(|e| e.into_inner());
        let mut added = Vec::new();
        let mut result = (|| {
            for &key in keys {
                if held.contains(&key) {
                    continue;
                }
                let code = oink_linux::keymap::hid_to_evdev(key).ok_or(InputError::Unsupported)?;
                self.check_injection()?;
                portal.keyboard_keycode(code, true).map_err(InputError::Platform)?;
                held.insert(key);
                added.push((key, code));
            }
            if let Some(steps) = wheel {
                self.check_injection()?;
                portal
                    .pointer_axis_discrete(0, steps.saturating_neg())
                    .map_err(InputError::Platform)?;
            }
            Ok(())
        })();
        for (key, code) in added.into_iter().rev() {
            match portal.keyboard_keycode(code, false) {
                Ok(()) => {
                    held.remove(&key);
                }
                Err(error) => {
                    result = Err(InputError::Platform(error));
                }
            }
        }
        result
    }

    fn inject_inner(&self, event: &InjectEvent) -> Result<(), InputError> {
        let queued = self.state.safety.snapshot();
        let mut mapper = self.state.injection.lock().unwrap_or_else(|e| e.into_inner());
        if !self.state.safety.snapshot().accepts(queued) {
            return Err(InputError::NotStarted);
        }
        let portal = self.check_injection()?;
        let fallback;
        let event = if let InjectEvent::TouchpadScroll { wheel, .. } = event {
            fallback = InjectEvent::Scroll {
                dx: wheel.dx,
                dy: wheel.dy,
                unit: wheel.unit,
                phase: wheel.phase,
            };
            &fallback
        } else {
            event
        };
        match event {
            InjectEvent::MoveTo { pos } | InjectEvent::MoveToWithDelta { pos, .. } => {
                portal
                    .pointer_motion_absolute(pos.x, pos.y)
                    .map_err(InputError::Platform)?;
                self.state.set_cursor(*pos);
            }
            InjectEvent::MoveRelative { dx, dy } => portal.pointer_motion(*dx, *dy).map_err(InputError::Platform)?,
            InjectEvent::Button { button, pressed } => {
                portal
                    .pointer_button(oink_linux::keymap::button_to_evdev(*button), *pressed)
                    .map_err(InputError::Platform)?;
                let mut held = self.state.held_buttons.lock().unwrap_or_else(|e| e.into_inner());
                if *pressed {
                    held.insert(*button);
                } else {
                    held.remove(button);
                }
            }
            InjectEvent::Scroll { dx, dy, unit, .. } => match unit {
                ScrollUnit::Line => {
                    let sx = (-*dx).round() as i32;
                    let sy = (-*dy).round() as i32;
                    if sx != 0 {
                        portal.pointer_axis_discrete(1, sx).map_err(InputError::Platform)?;
                    }
                    if sy != 0 {
                        portal.pointer_axis_discrete(0, sy).map_err(InputError::Platform)?;
                    }
                }
                ScrollUnit::Pixel => portal.pointer_axis(-*dx, -*dy).map_err(InputError::Platform)?,
            },
            InjectEvent::Key { code, pressed }
            | InjectEvent::KeyWithoutLock { code, pressed }
            | InjectEvent::Volume { code, pressed, .. } => {
                let evdev = oink_linux::keymap::hid_to_evdev(*code)
                    .ok_or_else(|| InputError::Platform(format!("未映射 HID 键：{code:?}")))?;
                portal.keyboard_keycode(evdev, *pressed).map_err(InputError::Platform)?;
                let mut held = self.state.held_keys.lock().unwrap_or_else(|e| e.into_inner());
                if *pressed {
                    held.insert(*code);
                } else {
                    held.remove(code);
                }
            }
            InjectEvent::Gesture(gesture) => {
                if matches!(gesture, crate::Gesture::Rotate { .. } | crate::Gesture::SmartMagnify) {
                    return Err(InputError::Unsupported);
                }
                for action in mapper.map(gesture) {
                    let (keys, wheel) = match action {
                        WinAction::CtrlWheel(steps) => (vec![KeyCode::LEFT_CTRL], Some(steps)),
                        WinAction::Shortcut(keys) => (gnome_shortcut(&keys)?, None),
                    };
                    self.gesture_chord(&portal, &keys, wheel)?;
                }
            }
            InjectEvent::TouchpadContacts(_) | InjectEvent::TouchpadScroll { .. } => {
                return Err(InputError::Unsupported);
            }
        }
        Ok(())
    }
}

// Reuse the common swipe thresholds and magnification accumulator, then
// substitute the GNOME defaults for the mapper’s Windows-only chords.
fn gnome_shortcut(keys: &[KeyCode]) -> Result<Vec<KeyCode>, InputError> {
    let super_key = KeyCode::LEFT_GUI;
    let k = KeyCode::keyboard;
    if keys == [KeyCode::LEFT_CTRL, super_key, k(0x50)] {
        Ok(vec![super_key, k(0x4b)])
    } else if keys == [KeyCode::LEFT_CTRL, super_key, k(0x4f)] {
        Ok(vec![super_key, k(0x4e)])
    } else if keys == [super_key, k(0x2b)] {
        Ok(vec![super_key])
    } else if keys == [super_key, k(0x07)] {
        Ok(vec![k(0x29)])
    } else if keys == [super_key] {
        Ok(vec![super_key, k(0x04)])
    } else {
        Err(InputError::Unsupported)
    }
}

impl InputBackend for LinuxInput {
    fn set_input_paused(&self, paused: bool) {
        self.state.safety.set_paused(paused);
        if paused {
            self.state.release_held();
        }
    }
    fn input_safety(&self) -> crate::session_gate::InputSafety {
        self.state.safety.snapshot()
    }
    fn watch_input_safety(&self, wake: &crate::capture_loop::Wake) {
        self.state.safety.watch(wake);
    }
    fn injection_available(&self) -> Option<bool> {
        Some(
            self.state.safety.snapshot().active()
                && !self.state.capture_stop.load(Ordering::Acquire)
                && unlocked()
                && Portal::global().is_ready(),
        )
    }

    fn lock_workstation(&self) -> Result<(), InputError> {
        // Only this explicit operation may lock. Neither input nor display
        // observation ever simulates user activity or changes the lock state.
        let queued = self.state.safety.snapshot();
        self.check_injection()?;
        static WATCH: std::sync::Once = std::sync::Once::new();
        WATCH.call_once(|| {
            oink_linux::lock::watch(Arc::new(|| {
                if oink_linux::lock::locked() == Some(true) {
                    LOCK_PENDING.store(false, Ordering::Release);
                }
            }))
        });
        let bus = dbus::blocking::Connection::new_session().map_err(|e| InputError::Platform(e.to_string()))?;
        if LOCK_PENDING.swap(true, Ordering::AcqRel) {
            return Err(InputError::NotStarted);
        }
        self.state.release_held();
        let result = (|| {
            if !self.state.safety.snapshot().accepts(queued)
                || self.state.capture_stop.load(Ordering::Acquire)
                || oink_linux::lock::locked() != Some(false)
                || !Portal::global().is_ready()
            {
                return Err(InputError::NotStarted);
            }
            let proxy = bus.with_proxy(
                "org.gnome.ScreenSaver",
                "/org/gnome/ScreenSaver",
                std::time::Duration::from_secs(2),
            );
            proxy
                .method_call("org.gnome.ScreenSaver", "Lock", ())
                .map_err(|e| InputError::Platform(e.to_string()))
        })();
        if result.is_err() {
            LOCK_PENDING.store(false, Ordering::Release);
        }
        result
    }

    fn session_locked(&self) -> Option<bool> {
        oink_linux::lock::locked()
    }
    fn session_lock_observation(&self) -> crate::SessionLockObservation {
        crate::SessionLockObservation {
            state: self.session_locked(),
            error_code: None,
        }
    }

    fn start(&self, handler: EventHandler) -> Result<(), InputError> {
        if !self.state.safety.snapshot().active() {
            return Err(InputError::NotStarted);
        }
        self.start_loop(Box::new(HandlerOwner(handler)))
    }
    fn start_loop(&self, owner: Box<dyn crate::capture_loop::CaptureLoop>) -> Result<(), InputError> {
        let mut slot = self.state.capture.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Err(InputError::Platform("capture already started".into()));
        }
        self.state.capture_stop.store(false, Ordering::Release);
        let state = self.state.clone();
        *slot = Some(
            std::thread::Builder::new()
                .name("oink-input-wayland".into())
                .spawn(move || {
                    let thread = std::thread::current();
                    let wake: crate::capture_loop::Wake = Arc::new(move || thread.unpark());
                    crate::capture_loop::install(owner, wake);
                    capture::run(&state);
                    crate::capture_loop::clear();
                })
                .map_err(|e| InputError::Platform(format!("创建 Wayland 输入线程失败：{e}")))?,
        );
        Ok(())
    }
    fn capture_active(&self) -> Option<bool> {
        Some(self.state.attached.load(Ordering::Acquire) && self.state.safety.snapshot().active() && unlocked())
    }
    fn stop(&self) {
        self.state.capture_stop.store(true, Ordering::Release);
        self.state.attached.store(false, Ordering::Release);
        self.state.release_held();
        let handle = self.state.capture.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(thread) = handle {
            thread.thread().unpark();
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
    fn set_mode(&self, mode: CaptureMode) -> Result<(), InputError> {
        if !self.state.safety.snapshot().active() {
            return Ok(());
        }
        let mut current = self.state.mode.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*current, CaptureMode::Remote { .. }) && matches!(mode, CaptureMode::Local) {
            self.state.return_requested.store(true, Ordering::Release);
        }
        *current = mode;
        Ok(())
    }
    fn restore_local(&self, at: Point) -> Result<(), InputError> {
        if !unlocked() || !self.state.safety.snapshot().active() {
            return Err(InputError::NotStarted);
        }
        if self.state.receiving.load(Ordering::Acquire) {
            self.state.set_cursor(at);
            self.state.return_requested.store(true, Ordering::Release);
        } else {
            self.inject_inner(&InjectEvent::MoveTo { pos: at })?;
        }
        self.set_mode(CaptureMode::Local)
    }
    fn inject(&self, event: &InjectEvent) -> Result<(), InputError> {
        self.inject_inner(event)
    }
    fn cursor_position(&self) -> Result<Point, InputError> {
        Ok(self.state.cursor())
    }
    fn cursor_injection_target(&self, event: &InjectEvent) -> Option<(Point, f64)> {
        match event {
            InjectEvent::MoveTo { pos } | InjectEvent::MoveToWithDelta { pos, .. } => Some((*pos, 0.0)),
            _ => None,
        }
    }
    fn held_session_keys(&self) -> Vec<KeyCode> {
        self.state
            .held_keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .copied()
            .collect()
    }
    fn feel_profile(&self) -> FeelProfile {
        settings::feel_profile()
    }
    fn permissions(&self) -> InputPermissions {
        let accessibility = if Portal::global().is_ready() {
            PermissionState::Granted
        } else {
            PermissionState::NotGranted
        };
        let input_monitoring = if self.state.authorized.load(Ordering::Acquire) {
            PermissionState::Granted
        } else {
            PermissionState::NotGranted
        };
        InputPermissions {
            accessibility,
            input_monitoring,
            secure_input_active: false,
        }
    }
}

impl Drop for LinuxInput {
    fn drop(&mut self) {
        self.stop();
    }
}

#[allow(dead_code)]
fn _event_type_check(_: CapturedEvent, _: Disposition, _: SourceKind, _: ScrollPhase) {}
