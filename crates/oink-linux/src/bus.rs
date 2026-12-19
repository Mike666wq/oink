//! 会话 D-Bus 工作线程。
//!
//! `dbus` crate 的阻塞连接只适合在一个线程里 `process()` 与调用方法，所以这里用单个
//! 工作线程拥有连接：外部线程把闭包投递过去执行；portal 的 `Request::Response` 信号
//! 由匹配回调按请求对象路径投递到等待方。信号回调在 D-Bus 线程里执行，禁止在回调里
//! 再调用会进入该线程的阻塞接口。

use dbus::Signature;
use dbus::arg::messageitem::{MessageItem, MessageItemDict};
use dbus::blocking::SyncConnection;
use dbus::message::{MatchRule, Message};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

thread_local! {
    static ON_BUS_THREAD: Cell<bool> = const { Cell::new(false) };
}

type Job = Box<dyn FnOnce(&SyncConnection) + Send>;

pub struct PortalResponse {
    pub status: u32,
    pub results: MessageItem,
}

impl std::fmt::Debug for PortalResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortalResponse").field("status", &self.status).finish()
    }
}

struct Inner {
    tx: Sender<Job>,
    pending: Arc<Mutex<HashMap<String, SyncSender<PortalResponse>>>>,
    unique: String,
}

#[derive(Clone)]
pub struct Bus {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Bus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bus").field("unique", &self.inner.unique).finish()
    }
}

impl Bus {
    /// 连接会话总线并启动工作线程。工作线程与 `Bus` 同生命周期（所有克隆释放后退出）。
    pub fn connect() -> Result<Self, String> {
        let conn = SyncConnection::new_session().map_err(|error| format!("连接会话 D-Bus 失败：{error}"))?;
        let unique = conn.unique_name().to_string();
        let pending: Arc<Mutex<HashMap<String, SyncSender<PortalResponse>>>> = Arc::new(Mutex::new(HashMap::new()));
        {
            let pending = pending.clone();
            conn.add_match::<(), _>(
                MatchRule::new_signal("org.freedesktop.portal.Request", "Response").with_sender(PORTAL_DEST),
                move |_, _conn, msg| {
                    let Some(path) = msg.path().map(|path| path.to_string()) else {
                        return true;
                    };
                    let mut items = msg.get_items().into_iter();
                    let status = match items.next() {
                        Some(MessageItem::UInt32(value)) => value,
                        _ => 2,
                    };
                    let results = items.next().unwrap_or_else(empty_dict);
                    let waiter = pending.lock().unwrap_or_else(|error| error.into_inner()).remove(&path);
                    if let Some(waiter) = waiter {
                        let _ = waiter.send(PortalResponse { status, results });
                    } else {
                        tracing::debug!(request = %path, status, "未关联的 portal 响应");
                    }
                    true
                },
            )
            .map_err(|error| format!("订阅 portal 响应失败：{error}"))?;
        }
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("oink-dbus".into())
            .spawn(move || {
                ON_BUS_THREAD.with(|flag| flag.set(true));
                loop {
                    loop {
                        match rx.try_recv() {
                            Ok(job) => job(&conn),
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => return,
                        }
                    }
                    if let Err(error) = conn.process(Duration::from_micros(500)) {
                        tracing::debug!(%error, "D-Bus 消息处理失败");
                        return;
                    }
                }
            })
            .map_err(|error| format!("启动 D-Bus 线程失败：{error}"))?;
        Ok(Self {
            inner: Arc::new(Inner { tx, pending, unique }),
        })
    }

    pub fn unique_name(&self) -> &str {
        &self.inner.unique
    }

    /// 在 D-Bus 线程上执行 `f` 并返回结果。禁止从 D-Bus 信号回调里调用。
    pub fn call<R: Send + 'static>(&self, f: impl FnOnce(&SyncConnection) -> R + Send + 'static) -> Result<R, String> {
        if ON_BUS_THREAD.with(|flag| flag.get()) {
            return Err("禁止在 D-Bus 回调线程里同步调用".into());
        }
        let (tx, rx) = mpsc::sync_channel::<R>(1);
        self.inner
            .tx
            .send(Box::new(move |conn| {
                let _ = tx.send(f(conn));
            }))
            .map_err(|_| "D-Bus 工作线程已停止".to_string())?;
        rx.recv().map_err(|_| "D-Bus 工作线程已停止".to_string())
    }

    /// 发送不等待回复的方法调用（顺序由同一连接保证）。
    pub fn send_no_reply(&self, msg: Message) -> Result<(), String> {
        self.call(move |conn| {
            conn.channel().send(msg).map_err(|_| "D-Bus 发送失败".to_string())?;
            conn.channel().flush();
            Ok(())
        })?
    }

    /// 同步方法调用（等待回复）。
    pub fn call_method(&self, msg: Message, timeout: Duration) -> Result<Message, String> {
        self.call(move |conn| {
            use dbus::blocking::BlockingSender;
            conn.send_with_reply_and_block(msg, timeout)
                .map_err(|error| error.to_string())
        })?
    }

    /// 订阅会话总线上的信号；`handler` 在 D-Bus 线程里同步执行。
    pub fn add_signal(
        &self,
        interface: &'static str,
        member: &'static str,
        mut handler: impl FnMut(&Message) + Send + Sync + 'static,
    ) -> Result<(), String> {
        self.call(move |conn| {
            let sender = if interface.starts_with("org.freedesktop.portal.") {
                PORTAL_DEST
            } else {
                interface
            };
            let rule = MatchRule::new_signal(interface, member).with_sender(sender);
            conn.add_match::<(), _>(rule, move |_, _conn, msg| {
                handler(msg);
                true
            })
            .map(|_token| ())
            .map_err(|error| format!("订阅信号 {interface}.{member} 失败：{error}"))
        })?
    }

    /// 为即将发出的 portal 请求预登记等待通道（必须在调用方法前登记，避免响应先到）。
    pub fn expect_response(&self, request_path: &str) -> Result<Receiver<PortalResponse>, String> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.inner
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(request_path.to_string(), tx);
        Ok(rx)
    }

    /// 把等待通道改挂到实际返回的请求对象路径（正常情况下与预计算路径一致）。
    pub fn rebind_response(&self, expected: &str, actual: &str) {
        if expected == actual {
            return;
        }
        let mut pending = self.inner.pending.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(waiter) = pending.remove(expected) {
            pending.insert(actual.to_string(), waiter);
        }
    }

    pub fn cancel_response(&self, request_path: &str) {
        self.inner
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(request_path);
    }
}

/// D-Bus 类型的空字典 `a{sv}`。
pub fn empty_dict() -> MessageItem {
    MessageItem::Dict(
        MessageItemDict::new(
            Vec::new(),
            Signature::new("s").expect("signature"),
            Signature::new("v").expect("signature"),
        )
        .expect("空字典"),
    )
}

/// 构造 `a{sv}` 字典。值必须是未包装的基础 `MessageItem`，这里自动包成 variant。
pub fn dict_sv(pairs: Vec<(&str, MessageItem)>) -> MessageItem {
    let values: Vec<(MessageItem, MessageItem)> = pairs
        .into_iter()
        .map(|(key, value)| (MessageItem::Str(key.to_string()), variant(value)))
        .collect();
    MessageItem::Dict(
        MessageItemDict::new(
            values,
            Signature::new("s").expect("signature"),
            Signature::new("v").expect("signature"),
        )
        .expect("合法字典"),
    )
}

pub fn variant(value: MessageItem) -> MessageItem {
    MessageItem::Variant(Box::new(value))
}

pub fn object_path(path: &str) -> MessageItem {
    MessageItem::ObjectPath(dbus::Path::new(path.to_string()).expect("合法对象路径"))
}

pub fn string_array(values: &[String]) -> MessageItem {
    let items: Vec<MessageItem> = values.iter().map(|value| MessageItem::Str(value.clone())).collect();
    // 空数组需要显式签名；MessageItem::new_array 拒绝空数组。
    if items.is_empty() {
        MessageItem::Array(
            dbus::arg::messageitem::MessageItemArray::new(Vec::new(), Signature::new("as").expect("signature"))
                .expect("空数组"),
        )
    } else {
        MessageItem::new_array(items).expect("字符串数组")
    }
}

/// 从 `a{sv}` 字典里取裸值（剥掉外层 variant）。
pub fn dict_get<'a>(dict: &'a MessageItem, key: &str) -> Option<&'a MessageItem> {
    let MessageItem::Dict(map) = dict else {
        return None;
    };
    for (k, v) in map.iter() {
        if let MessageItem::Str(name) = k.peel()
            && name == key
        {
            return Some(v.peel());
        }
    }
    None
}

pub fn as_u32(item: &MessageItem) -> Option<u32> {
    match item.peel() {
        MessageItem::UInt32(value) => Some(*value),
        MessageItem::Int32(value) => Some(*value as u32),
        MessageItem::UInt64(value) => Some(*value as u32),
        MessageItem::Int64(value) => Some(*value as u32),
        _ => None,
    }
}

pub fn as_i32(item: &MessageItem) -> Option<i32> {
    match item.peel() {
        MessageItem::Int32(value) => Some(*value),
        MessageItem::UInt32(value) => Some(*value as i32),
        MessageItem::Int64(value) => Some(*value as i32),
        MessageItem::UInt64(value) => Some(*value as i32),
        _ => None,
    }
}

pub fn as_f64(item: &MessageItem) -> Option<f64> {
    match item.peel() {
        MessageItem::Double(value) => Some(*value),
        MessageItem::Int32(value) => Some(f64::from(*value)),
        MessageItem::UInt32(value) => Some(f64::from(*value)),
        _ => None,
    }
}

pub fn as_bool(item: &MessageItem) -> Option<bool> {
    match item.peel() {
        MessageItem::Bool(value) => Some(*value),
        _ => None,
    }
}

pub fn as_str(item: &MessageItem) -> Option<&str> {
    match item.peel() {
        MessageItem::Str(value) => Some(value.as_str()),
        MessageItem::ObjectPath(value) => Some(&**value),
        _ => None,
    }
}

pub fn as_array(item: &MessageItem) -> Option<&[MessageItem]> {
    match item.peel() {
        MessageItem::Array(array) => Some(array),
        MessageItem::Struct(items) => Some(items),
        _ => None,
    }
}

/// portal 请求路径里的发送方片段：去前导 `:`，`.` 换成 `_`。
pub fn sender_component(unique: &str) -> String {
    unique.trim_start_matches(':').replace('.', "_")
}

pub fn request_path(unique: &str, token: &str) -> String {
    format!(
        "/org/freedesktop/portal/desktop/request/{}/{}",
        sender_component(unique),
        token
    )
}

pub fn session_path(unique: &str, token: &str) -> String {
    format!(
        "/org/freedesktop/portal/desktop/session/{}/{}",
        sender_component(unique),
        token
    )
}
