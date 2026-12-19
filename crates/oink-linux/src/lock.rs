//! 锁屏状态观察：`org.gnome.ScreenSaver`（GNOME Shell）。
//!
//! 只读查询并订阅 `ActiveChanged` 信号；观察线程在总线断开后自动重连。
//! 保留系统正常锁屏行为——Oink 只观察锁屏状态并暂停注入/截获，不尝试解锁。
//!
//! 本模块为 Linux 移植新增（GPL-3.0-only，遵循项目许可）。

use crate::bus::Bus;
use dbus::arg::messageitem::MessageItem;
use dbus::message::Message;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::Duration;

const DEST: &str = "org.gnome.ScreenSaver";
const PATH: &str = "/org/gnome/ScreenSaver";
const IFACE: &str = "org.gnome.ScreenSaver";

/// 0 = 未知，1 = 未锁屏，2 = 已锁屏。
static STATE: AtomicU8 = AtomicU8::new(0);
static STARTED: Once = Once::new();

type Handler = Arc<dyn Fn() + Send + Sync>;

fn handlers() -> &'static Mutex<Vec<Handler>> {
    static HANDLERS: OnceLock<Mutex<Vec<Handler>>> = OnceLock::new();
    HANDLERS.get_or_init(|| Mutex::new(Vec::new()))
}

fn set_locked(locked: bool) {
    publish(if locked { 2 } else { 1 });
}
fn publish(next: u8) {
    if STATE.swap(next, Ordering::AcqRel) == next {
        return;
    }
    let list: Vec<Handler> = handlers().lock().unwrap_or_else(|error| error.into_inner()).clone();
    for handler in list {
        handler();
    }
}

fn parse_bool_reply(reply: &Message) -> Option<bool> {
    match reply.get_items().into_iter().next()? {
        MessageItem::Bool(value) => Some(value),
        _ => None,
    }
}

fn spawn_observer() {
    let _ = std::thread::Builder::new().name("oink-lock".into()).spawn(|| {
        loop {
            let Ok(bus) = Bus::connect() else {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            };
            if bus
                .add_signal(IFACE, "ActiveChanged", |msg| {
                    if let Some(MessageItem::Bool(active)) = msg.get_items().into_iter().next() {
                        set_locked(active);
                    }
                })
                .is_err()
            {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            loop {
                if let Ok(msg) = Message::new_method_call(DEST, PATH, IFACE, "GetActive") {
                    match bus.call_method(msg, Duration::from_secs(2)) {
                        Ok(reply) => {
                            if let Some(locked) = parse_bool_reply(&reply) {
                                set_locked(locked);
                            } else {
                                break;
                            }
                        }
                        Err(error) => {
                            tracing::debug!(%error, "查询 GNOME ScreenSaver 失败，稍后重试");
                            break;
                        }
                    }
                }
                // 每隔几秒用只读查询兜底（信号丢失/总线重连）；状态未变化时不会触发回调。
                std::thread::sleep(Duration::from_secs(5));
            }
            publish(0);
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

fn ensure_started() {
    STARTED.call_once(|| {
        spawn_observer();
    });
}

/// 当前是否锁屏；`None` 表示尚无可靠观测（按已锁屏保守处理）。
pub fn locked() -> Option<bool> {
    ensure_started();
    match STATE.load(Ordering::Acquire) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// 注册锁屏状态变化回调。回调在观察线程执行。
pub fn watch(handler: Handler) {
    ensure_started();
    let mut list = handlers().lock().unwrap_or_else(|error| error.into_inner());
    if !list.iter().any(|existing| Arc::ptr_eq(existing, &handler)) {
        list.push(handler);
    }
}

#[test]
#[ignore = "requires a real GNOME desktop session"]
fn live_lock_query() {
    let bus = Bus::connect().unwrap();
    let msg = Message::new_method_call(DEST, PATH, IFACE, "GetActive").unwrap();
    let reply = bus.call_method(msg, Duration::from_secs(2)).unwrap();
    assert!(parse_bool_reply(&reply).is_some());
}
