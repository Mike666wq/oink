//! xdg-desktop-portal 客户端：RemoteDesktop（输入注入 + 指针流映射）、ScreenCast
//! （显示器流选择）、Clipboard（双向文本/图片/文件剪贴板）与通用 portal Request 助手。
//!
//! 直接走 D-Bus 而不是 libportal：Ubuntu 26.04 仓库里的 libportal 0.9.1 没有暴露
//! Clipboard 接口函数。剪贴板完全由 portal 转发（读取用 `SelectionRead`，写入用
//! `SetSelection` + `SelectionTransfer` 回调写入），不做 `wl-paste` 轮询，避免为读取剪贴板而创建额外窗口。
//!
//! 本模块为 Linux 移植新增（GPL-3.0-only，遵循项目许可）。

use crate::bus::{
    self, Bus, PORTAL_DEST, PORTAL_PATH, PortalResponse, as_array, as_bool, as_i32, as_str, as_u32, dict_get,
    empty_dict, object_path, request_path, string_array,
};
use dbus::arg::messageitem::MessageItem;
use dbus::message::Message;
use std::collections::HashMap;
use std::os::unix::io::RawFd;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const PORTAL_REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
const PORTAL_SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";
const PORTAL_CLIPBOARD: &str = "org.freedesktop.portal.Clipboard";
const PORTAL_REQUEST_TIMEOUT: Duration = Duration::from_secs(180);
const DIRECT_CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// 我们声明支持的剪贴板 MIME 类型（请求剪贴板时告知 portal）。
pub const SUPPORTED_MIMES: &[&str] = &[
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "STRING",
    "text/html",
    "text/html;charset=utf-8",
    "image/png",
    "application/rtf",
    "text/uri-list",
    "x-special/gnome-copied-files",
];

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_token(prefix: &str) -> String {
    format!(
        "oink_{}_{}_{}",
        prefix,
        std::process::id(),
        TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// 构造 `a{sv}` 选项字典，自动加入 `handle_token`。
pub fn options_dict(pairs: Vec<(&str, MessageItem)>, handle_token: Option<&str>) -> MessageItem {
    let mut pairs = pairs;
    if let Some(token) = handle_token {
        pairs.push(("handle_token", MessageItem::Str(token.to_string())));
    }
    bus::dict_sv(pairs)
}

/// portal Request 错误的归类。
#[derive(Debug)]
pub enum RequestError {
    /// 用户在授权对话框里取消/关闭。
    Cancelled,
    /// 其它失败（总线错误、超时、被拒绝）。
    Failed(String),
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RequestError::Cancelled => write!(f, "用户取消了门户授权请求"),
            RequestError::Failed(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for RequestError {}

/// 发送一个基于 portal Request/Response 的方法调用并等待结果字典。
///
/// `build` 收到已构造的方法调用消息与自动生成的 `handle_token`，需追加全部参数
/// （包括含 `handle_token` 的 options 字典）并返回消息。
pub fn portal_request(
    bus: &Bus,
    interface: &'static str,
    method: &'static str,
    timeout: Duration,
    build: impl FnOnce(Message, &str) -> Result<Message, String>,
) -> Result<MessageItem, RequestError> {
    let token = next_token("req");
    let expected = request_path(bus.unique_name(), &token);
    let rx = bus.expect_response(&expected).map_err(RequestError::Failed)?;
    let message = Message::new_method_call(PORTAL_DEST, PORTAL_PATH, interface, method)
        .map_err(|error| RequestError::Failed(format!("构造 {method} 消息失败：{error}")))?;
    let message = build(message, &token).map_err(|error| {
        bus.cancel_response(&expected);
        RequestError::Failed(error)
    })?;
    let reply = match bus.call_method(message, Duration::from_secs(10)) {
        Ok(reply) => reply,
        Err(error) => {
            bus.cancel_response(&expected);
            return Err(RequestError::Failed(format!("调用 {method} 失败：{error}")));
        }
    };
    let actual = reply
        .get_items()
        .into_iter()
        .next()
        .and_then(|item| as_str(&item).map(str::to_string))
        .unwrap_or_else(|| expected.clone());
    bus.rebind_response(&expected, &actual);
    let response: PortalResponse = match rx.recv_timeout(timeout) {
        Ok(response) => response,
        Err(_) => {
            bus.cancel_response(&actual);
            if let Ok(close) =
                Message::new_method_call(PORTAL_DEST, actual.as_str(), "org.freedesktop.portal.Request", "Close")
            {
                let _ = bus.send_no_reply(close);
            }
            return Err(RequestError::Failed(format!("等待 {method} 授权响应超时")));
        }
    };
    match response.status {
        0 => Ok(response.results),
        1 => Err(RequestError::Cancelled),
        _ => Err(RequestError::Failed(format!("门户拒绝了 {method} 请求"))),
    }
}

/// ScreenCast/RemoteDesktop 启动结果中的一个输出流。
#[derive(Debug, Clone, PartialEq)]
pub struct StreamInfo {
    pub id: u32,
    /// 该流在桌面逻辑坐标中的左上角。
    pub position: Option<(i32, i32)>,
    /// 该流的逻辑尺寸。
    pub size: Option<(i32, i32)>,
}

/// 门户会话状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Starting,
    Ready,
    Unavailable(String),
}

struct Shared {
    epoch: AtomicU64,
    status: AtomicU8, // 0 starting, 1 ready, 2 unavailable
    reason: Mutex<String>,
    session: Mutex<Option<String>>,
    streams: Mutex<Vec<StreamInfo>>,
    clipboard_ready: AtomicBool,
    change_count: AtomicU64,
    owner_mimes: Mutex<Vec<String>>,
    own_selection: AtomicBool,
    payloads: Mutex<HashMap<String, Vec<u8>>>,
}

impl Shared {
    fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            status: AtomicU8::new(0),
            reason: Mutex::new(String::new()),
            session: Mutex::new(None),
            streams: Mutex::new(Vec::new()),
            clipboard_ready: AtomicBool::new(false),
            change_count: AtomicU64::new(0),
            owner_mimes: Mutex::new(Vec::new()),
            own_selection: AtomicBool::new(false),
            payloads: Mutex::new(HashMap::new()),
        }
    }

    fn set_ready(&self) {
        self.reason.lock().unwrap_or_else(|error| error.into_inner()).clear();
        self.status.store(1, Ordering::Release);
    }

    fn set_unavailable(&self, reason: impl Into<String>) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.change_count.fetch_add(1, Ordering::AcqRel);
        *self.reason.lock().unwrap_or_else(|error| error.into_inner()) = reason.into();
        *self.session.lock().unwrap_or_else(|error| error.into_inner()) = None;
        self.streams.lock().unwrap_or_else(|error| error.into_inner()).clear();
        self.payloads.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.owner_mimes.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.own_selection.store(false, Ordering::Release);
        self.clipboard_ready.store(false, Ordering::Release);
        self.status.store(2, Ordering::Release);
    }
}

enum Command {
    Inject {
        method: &'static str,
        args: Vec<MessageItem>,
        reply: SyncSender<Result<(), String>>,
    },
    ReadSelection {
        mime: String,
        reply: SyncSender<Result<Vec<u8>, String>>,
    },
    SetSelection {
        payloads: HashMap<String, Vec<u8>>,
        reply: SyncSender<Result<u64, String>>,
    },
}

/// 全局门户客户端。首次使用时建立 D-Bus 连接并请求授权。
pub struct Portal {
    retry: SyncSender<()>,
    generation: AtomicU64,
    tx: Sender<(std::time::Instant, u64, Command)>,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Portal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Portal").field("status", &self.status()).finish()
    }
}

impl Portal {
    pub fn global() -> Arc<Portal> {
        static GLOBAL: OnceLock<Arc<Portal>> = OnceLock::new();
        GLOBAL.get_or_init(|| Arc::new(Portal::new())).clone()
    }

    fn new() -> Self {
        let shared = Arc::new(Shared::new());
        let (tx, rx) = mpsc::channel();
        let (transfer_tx, transfer_rx) = mpsc::channel::<(String, u32)>();
        let worker_shared = shared.clone();
        let (retry, retries) = mpsc::sync_channel(1);
        let _ = std::thread::Builder::new()
            .name("oink-portal".into())
            .spawn(move || worker_main(worker_shared, rx, transfer_tx, transfer_rx, retries));
        Self {
            tx,
            shared,
            retry,
            generation: AtomicU64::new(0),
        }
    }

    pub fn retry_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
    pub fn request_access(&self) {
        if matches!(self.status(), Status::Unavailable(_)) {
            let _ = self.retry.try_send(());
        }
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    pub fn status(&self) -> Status {
        match self.shared.status.load(Ordering::Acquire) {
            1 => Status::Ready,
            2 => Status::Unavailable(
                self.shared
                    .reason
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone(),
            ),
            _ => Status::Starting,
        }
    }

    pub fn is_ready(&self) -> bool {
        self.shared.status.load(Ordering::Acquire) == 1
    }

    pub fn clipboard_ready(&self) -> bool {
        self.is_ready() && self.shared.clipboard_ready.load(Ordering::Acquire)
    }

    pub fn streams(&self) -> Vec<StreamInfo> {
        self.shared
            .streams
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn change_count(&self) -> u64 {
        self.shared.change_count.load(Ordering::Acquire)
    }

    pub fn selection_mimes(&self) -> Vec<String> {
        self.shared
            .owner_mimes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub fn selection_is_ours(&self) -> bool {
        self.shared.own_selection.load(Ordering::Acquire)
    }

    fn require_ready(&self) -> Result<(), String> {
        if self.is_ready() {
            Ok(())
        } else {
            match self.status() {
                Status::Unavailable(reason) => Err(format!("远程桌面门户不可用：{reason}")),
                _ => Err("远程桌面门户尚未就绪（等待用户授权）".into()),
            }
        }
    }

    pub fn selection_read(&self, mime: &str) -> Result<Vec<u8>, String> {
        let epoch = self.shared.epoch.load(Ordering::Acquire);
        self.require_ready()?;
        if !self.shared.clipboard_ready.load(Ordering::Acquire) {
            return Err("剪贴板门户不可用".into());
        }
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send((
                std::time::Instant::now(),
                epoch,
                Command::ReadSelection {
                    mime: mime.to_string(),
                    reply: reply_tx,
                },
            ))
            .map_err(|_| "门户工作线程已停止".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| "读取剪贴板超时".to_string())?
    }

    pub fn set_selection(&self, payloads: HashMap<String, Vec<u8>>) -> Result<u64, String> {
        let epoch = self.shared.epoch.load(Ordering::Acquire);
        self.require_ready()?;
        if !self.shared.clipboard_ready.load(Ordering::Acquire) {
            return Err("剪贴板门户不可用".into());
        }
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send((
                std::time::Instant::now(),
                epoch,
                Command::SetSelection {
                    payloads,
                    reply: reply_tx,
                },
            ))
            .map_err(|_| "门户工作线程已停止".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| "写入剪贴板超时".to_string())?
    }

    fn inject(&self, method: &'static str, args: Vec<MessageItem>) -> Result<(), String> {
        let epoch = self.shared.epoch.load(Ordering::Acquire);
        self.require_ready()?;
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send((
                std::time::Instant::now(),
                epoch,
                Command::Inject {
                    method,
                    args,
                    reply: reply_tx,
                },
            ))
            .map_err(|_| "门户工作线程已停止".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "输入注入超时".to_string())?
    }

    /// 把全局逻辑坐标映射到 RemoteDesktop 输出流内的相对逻辑坐标。
    fn map_point(&self, x: f64, y: f64) -> Result<(u32, f64, f64), String> {
        let streams = self.streams();
        if streams.is_empty() {
            return Err("没有授权屏幕".into());
        }
        for stream in &streams {
            if let (Some((px, py)), Some((sw, sh))) = (stream.position, stream.size)
                && x >= f64::from(px)
                && x < f64::from(px) + f64::from(sw)
                && y >= f64::from(py)
                && y < f64::from(py) + f64::from(sh)
            {
                return Ok((stream.id, x - f64::from(px), y - f64::from(py)));
            }
        }
        Err("坐标不在已授权的屏幕内".into())
    }

    pub fn pointer_motion_absolute(&self, x: f64, y: f64) -> Result<(), String> {
        let (stream, lx, ly) = self.map_point(x, y)?;
        self.inject(
            "NotifyPointerMotionAbsolute",
            vec![
                MessageItem::UInt32(stream),
                MessageItem::Double(lx),
                MessageItem::Double(ly),
            ],
        )
    }

    pub fn pointer_motion(&self, dx: f64, dy: f64) -> Result<(), String> {
        self.inject(
            "NotifyPointerMotion",
            vec![MessageItem::Double(dx), MessageItem::Double(dy)],
        )
    }

    pub fn pointer_button(&self, button: i32, pressed: bool) -> Result<(), String> {
        self.inject(
            "NotifyPointerButton",
            vec![MessageItem::Int32(button), MessageItem::UInt32(u32::from(pressed))],
        )
    }

    pub fn pointer_axis_discrete(&self, axis: u32, steps: i32) -> Result<(), String> {
        self.inject(
            "NotifyPointerAxisDiscrete",
            vec![MessageItem::UInt32(axis), MessageItem::Int32(steps)],
        )
    }

    pub fn pointer_axis(&self, dx: f64, dy: f64) -> Result<(), String> {
        self.inject(
            "NotifyPointerAxis",
            vec![MessageItem::Double(dx), MessageItem::Double(dy)],
        )
    }

    pub fn keyboard_keycode(&self, keycode: i32, pressed: bool) -> Result<(), String> {
        self.inject(
            "NotifyKeyboardKeycode",
            vec![MessageItem::Int32(keycode), MessageItem::UInt32(u32::from(pressed))],
        )
    }
}

fn worker_main(
    shared: Arc<Shared>,
    commands: Receiver<(std::time::Instant, u64, Command)>,
    transfer_tx: Sender<(String, u32)>,
    transfer_rx: Receiver<(String, u32)>,
    retries: Receiver<()>,
) {
    loop {
        if shared.status.load(Ordering::Acquire) == 2 {
            if retries.recv().is_err() {
                return;
            }
            shared.status.store(0, Ordering::Release);
            while transfer_rx.try_recv().is_ok() {}
        }
        while crate::lock::locked() != Some(false) {
            std::thread::sleep(Duration::from_millis(250));
        }
        let bus = match Bus::connect() {
            Ok(bus) => bus,
            Err(error) => {
                shared.set_unavailable(error);
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        if let Err(error) = install_clipboard_signals(&bus, &shared, &transfer_tx) {
            shared.set_unavailable(error);
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        match setup_session(&bus, &shared) {
            Ok((session, streams, clipboard)) => {
                let current = shared.session.lock().unwrap_or_else(|e| e.into_inner());
                if current.as_deref() != Some(&session) {
                    continue;
                }
                *shared.streams.lock().unwrap_or_else(|error| error.into_inner()) = streams;
                shared.clipboard_ready.store(clipboard, Ordering::Release);
                shared.set_ready();
                tracing::info!(clipboard, "Linux 远程桌面门户已就绪");
            }
            Err(RequestError::Cancelled) => {
                shared.set_unavailable("用户取消了门户授权");
                continue;
            }
            Err(RequestError::Failed(error)) => {
                shared.set_unavailable(error);
                continue;
            }
        }
        // 会话就绪：处理注入/剪贴板命令与 SelectionTransfer 请求。
        let mut health = std::time::Instant::now();
        while shared.status.load(Ordering::Acquire) == 1 {
            if health.elapsed() >= Duration::from_secs(2) {
                if bus.call(|conn| conn.channel().is_connected()).ok() != Some(true) {
                    shared.set_unavailable("桌面总线已断开");
                    break;
                }
                health = std::time::Instant::now();
            }
            match commands.recv_timeout(Duration::from_millis(50)) {
                Ok((sent, epoch, command)) => {
                    if epoch != shared.epoch.load(Ordering::Acquire) {
                        reject_command(command, "请求来自旧的门户会话");
                        continue;
                    }
                    let release = matches!(&command,Command::Inject { method:"NotifyKeyboardKeycode"|"NotifyPointerButton",args,.. } if matches!(args.last(),Some(MessageItem::UInt32(0))));
                    if !release && (crate::lock::locked() != Some(false) || sent.elapsed() > Duration::from_secs(1)) {
                        reject_command(command, "锁屏、状态未知或请求过期");
                        continue;
                    }
                    let session = shared.session.lock().unwrap_or_else(|error| error.into_inner()).clone();
                    let Some(session) = session else {
                        reject_command(command, "门户会话已失效");
                        continue;
                    };
                    handle_command(command, &bus, &session, &shared);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            while let Ok((mime, serial)) = transfer_rx.try_recv() {
                let session = shared.session.lock().unwrap_or_else(|error| error.into_inner()).clone();
                if let Some(session) = session {
                    spawn_transfer(bus.clone(), session, shared.clone(), mime, serial);
                }
            }
        }
    }
}

fn reject_command(command: Command, reason: &str) {
    match command {
        Command::Inject { reply, .. } => {
            let _ = reply.send(Err(reason.to_string()));
        }
        Command::ReadSelection { reply, .. } => {
            let _ = reply.send(Err(reason.to_string()));
        }
        Command::SetSelection { reply, .. } => {
            let _ = reply.send(Err(reason.to_string()));
        }
    }
}

fn install_clipboard_signals(
    bus: &Bus,
    shared: &Arc<Shared>,
    transfer_tx: &Sender<(String, u32)>,
) -> Result<(), String> {
    let service = shared.clone();
    bus.add_signal("org.freedesktop.DBus", "NameOwnerChanged", move |msg| {
        let args = msg.get_items();
        if args.first().and_then(as_str) == Some(PORTAL_DEST)
            && args.get(1).and_then(as_str).is_some_and(|old| !old.is_empty())
        {
            service.set_unavailable("门户服务已断开，请重新授权");
        }
    })?;
    let closed = shared.clone();
    bus.add_signal("org.freedesktop.portal.Session", "Closed", move |msg| {
        let path = msg.path().map(|value| value.to_string());
        if path.is_some() && path == *closed.session.lock().unwrap_or_else(|e| e.into_inner()) {
            closed.set_unavailable("门户会话已关闭，请在 Oink 中重新授权");
        }
    })?;
    let owner_shared = shared.clone();
    bus.add_signal(PORTAL_CLIPBOARD, "SelectionOwnerChanged", move |msg| {
        let items = msg.get_items();
        let Some(session) = items.first().and_then(as_str) else {
            return;
        };
        let current = owner_shared.session.lock().unwrap_or_else(|error| error.into_inner());
        if current.as_deref() != Some(session) {
            return;
        }
        let Some(options) = items.get(1) else {
            return;
        };
        let mimes: Vec<String> = dict_get(options, "mime_types")
            .and_then(as_array)
            .map(|array| {
                array
                    .iter()
                    .filter_map(|item| as_str(item).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let ours = dict_get(options, "session_is_owner").and_then(as_bool).unwrap_or(false);
        *owner_shared
            .owner_mimes
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = mimes;
        owner_shared.own_selection.store(ours, Ordering::Release);
        if !ours {
            owner_shared.payloads.lock().unwrap_or_else(|e| e.into_inner()).clear();
            // 外部应用成为剪贴板所有者——这是一次本机内容变化，需要通知 agent 捕获。
            owner_shared.change_count.fetch_add(1, Ordering::AcqRel);
        }
    })?;
    let transfer_sender = transfer_tx.clone();
    let transfer_shared = shared.clone();
    bus.add_signal(PORTAL_CLIPBOARD, "SelectionTransfer", move |msg| {
        let items = msg.get_items();
        let Some(session) = items.first().and_then(as_str) else {
            return;
        };
        {
            let current = transfer_shared
                .session
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if current.as_deref() != Some(session) {
                return;
            }
        }
        let Some(mime) = items.get(1).and_then(as_str) else {
            return;
        };
        let Some(serial) = items.get(2).and_then(as_u32) else {
            return;
        };
        let _ = transfer_sender.send((mime.to_string(), serial));
    })?;
    Ok(())
}

fn setup_session(bus: &Bus, shared: &Arc<Shared>) -> Result<(String, Vec<StreamInfo>, bool), RequestError> {
    // 1. CreateSession
    let results = portal_request(
        bus,
        PORTAL_REMOTE_DESKTOP,
        "CreateSession",
        PORTAL_REQUEST_TIMEOUT,
        |msg, token| {
            let session_token = next_token("session");
            let options = options_dict(
                vec![("session_handle_token", MessageItem::Str(session_token))],
                Some(token),
            );
            Ok(msg.append1(options))
        },
    )?;
    let session = dict_get(&results, "session_handle")
        .and_then(as_str)
        .map(str::to_string)
        .ok_or_else(|| RequestError::Failed("CreateSession 未返回 session_handle".into()))?;
    // 提前写入共享状态，便于信号处理器按会话过滤。
    *shared.session.lock().unwrap_or_else(|error| error.into_inner()) = Some(session.clone());

    // 2. SelectDevices: KEYBOARD(1) | POINTER(2)
    portal_request(
        bus,
        PORTAL_REMOTE_DESKTOP,
        "SelectDevices",
        PORTAL_REQUEST_TIMEOUT,
        |msg, token| {
            let options = options_dict(vec![("types", MessageItem::UInt32(3))], Some(token));
            Ok(msg.append1(object_path(&session)).append1(options))
        },
    )?;

    // 3. ScreenCast.SelectSources: MONITOR(1), 多显示器
    portal_request(
        bus,
        PORTAL_SCREEN_CAST,
        "SelectSources",
        PORTAL_REQUEST_TIMEOUT,
        |msg, token| {
            let options = options_dict(
                vec![("types", MessageItem::UInt32(1)), ("multiple", MessageItem::Bool(true))],
                Some(token),
            );
            Ok(msg.append1(object_path(&session)).append1(options))
        },
    )?;

    let requested = Message::new_method_call(PORTAL_DEST, PORTAL_PATH, PORTAL_CLIPBOARD, "RequestClipboard")
        .and_then(|msg| {
            bus.call_method(
                msg.append1(object_path(&session)).append1(empty_dict()),
                DIRECT_CALL_TIMEOUT,
            )
        })
        .inspect_err(|error| tracing::warn!(%error, "请求剪贴板门户失败"))
        .is_ok();
    // 4. RemoteDesktop.Start
    let results = portal_request(
        bus,
        PORTAL_REMOTE_DESKTOP,
        "Start",
        PORTAL_REQUEST_TIMEOUT,
        |msg, token| {
            let options = options_dict(Vec::new(), Some(token));
            Ok(msg
                .append1(object_path(&session))
                .append1(MessageItem::Str(String::new()))
                .append1(options))
        },
    )?;
    let streams: Vec<_> = parse_streams(&results)
        .into_iter()
        .filter(|s| s.position.is_some() && s.size.is_some_and(|(w, h)| w > 0 && h > 0))
        .collect();

    if !matches!(dict_get(&results, "devices"), Some(MessageItem::UInt32(n)) if n & 3 == 3) || streams.is_empty() {
        return Err(RequestError::Failed("需要授权键盘、指针和屏幕".into()));
    }
    let clipboard = requested && dict_get(&results, "clipboard_enabled").and_then(as_bool) == Some(true);
    Ok((session, streams, clipboard))
}

fn parse_streams(results: &MessageItem) -> Vec<StreamInfo> {
    let Some(array) = dict_get(results, "streams").and_then(as_array) else {
        return Vec::new();
    };
    let mut streams = Vec::new();
    for entry in array {
        let MessageItem::Struct(fields) = entry.peel() else {
            continue;
        };
        if fields.len() < 2 {
            continue;
        }
        let Some(id) = as_u32(&fields[0]) else {
            continue;
        };
        let props = &fields[1];
        streams.push(StreamInfo {
            id,
            position: dict_get(props, "position").and_then(pair_i32),
            size: dict_get(props, "size").and_then(pair_i32),
        });
    }
    streams
}

fn pair_i32(item: &MessageItem) -> Option<(i32, i32)> {
    match item.peel() {
        MessageItem::Struct(fields) => {
            if fields.len() < 2 {
                return None;
            }
            Some((as_i32(&fields[0])?, as_i32(&fields[1])?))
        }
        MessageItem::Array(fields) => {
            if fields.len() < 2 {
                return None;
            }
            Some((as_i32(&fields[0])?, as_i32(&fields[1])?))
        }
        _ => None,
    }
}

fn handle_command(command: Command, bus: &Bus, session: &str, shared: &Arc<Shared>) {
    match command {
        Command::Inject { method, args, reply } => {
            let result = (|| -> Result<(), String> {
                let mut message = Message::new_method_call(PORTAL_DEST, PORTAL_PATH, PORTAL_REMOTE_DESKTOP, method)
                    .map_err(|error| format!("构造 {method} 失败：{error}"))?;
                message = message.append1(object_path(session)).append1(empty_dict());
                for arg in args {
                    message = message.append1(arg);
                }
                bus.call_method(message, Duration::from_millis(500)).map(|_| ())
            })();
            let _ = reply.send(result);
        }
        Command::ReadSelection { mime, reply } => {
            let bus = bus.clone();
            let session = session.to_owned();
            let state = shared.clone();
            let revision = state.change_count.load(Ordering::Acquire);
            std::thread::spawn(move || {
                let valid = || {
                    crate::lock::locked() == Some(false)
                        && state.status.load(Ordering::Acquire) == 1
                        && revision == state.change_count.load(Ordering::Acquire)
                };
                let result = read_selection(&bus, &session, &mime, valid);
                if valid() {
                    let _ = reply.send(result);
                } else {
                    let _ = reply.send(Err("剪贴板已失效".into()));
                }
            });
        }
        Command::SetSelection { payloads, reply } => {
            let _ = reply.send(write_selection(bus, session, shared, payloads));
        }
    }
}

fn read_selection(bus: &Bus, session: &str, mime: &str, valid: impl Fn() -> bool) -> Result<Vec<u8>, String> {
    let message = Message::new_method_call(PORTAL_DEST, PORTAL_PATH, PORTAL_CLIPBOARD, "SelectionRead")
        .map_err(|error| format!("构造 SelectionRead 失败：{error}"))?
        .append1(object_path(session))
        .append1(MessageItem::Str(mime.to_string()));
    let reply = bus.call_method(message, DIRECT_CALL_TIMEOUT)?;
    let items = reply.get_items();
    let Some(MessageItem::UnixFd(fd)) = items.into_iter().next() else {
        return Err("SelectionRead 未返回文件描述符".into());
    };
    let raw = fd.into_fd();
    read_all_fd(raw, valid)
}

fn write_selection(
    bus: &Bus,
    session: &str,
    shared: &Arc<Shared>,
    payloads: HashMap<String, Vec<u8>>,
) -> Result<u64, String> {
    let mut mimes: Vec<String> = payloads.keys().cloned().collect();
    mimes.sort();
    if mimes.is_empty() {
        return Err("没有可写入剪贴板的表示形式".into());
    }
    let message = Message::new_method_call(PORTAL_DEST, PORTAL_PATH, PORTAL_CLIPBOARD, "SetSelection")
        .map_err(|error| format!("构造 SetSelection 失败：{error}"))?
        .append1(object_path(session))
        .append1(options_dict(vec![("mime_types", string_array(&mimes))], None));
    let revision = shared.change_count.load(Ordering::Acquire);
    bus.call_method(message, DIRECT_CALL_TIMEOUT)?;
    let current = shared.session.lock().unwrap_or_else(|e| e.into_inner());
    if current.as_deref() != Some(session)
        || shared.change_count.load(Ordering::Acquire) != revision
        || crate::lock::locked() != Some(false)
    {
        return Err("剪贴板会话或所有者已变化".into());
    }
    *shared.payloads.lock().unwrap_or_else(|error| error.into_inner()) = payloads;
    *shared.owner_mimes.lock().unwrap_or_else(|error| error.into_inner()) = mimes;
    shared.own_selection.store(true, Ordering::Release);
    Ok(shared.change_count.fetch_add(1, Ordering::AcqRel) + 1)
}

fn spawn_transfer(bus: Bus, session: String, shared: Arc<Shared>, mime: String, serial: u32) {
    let revision = shared.change_count.load(Ordering::Acquire);
    let _ = std::thread::Builder::new()
        .name("oink-clip-xfer".into())
        .spawn(move || {
            let valid = || {
                crate::lock::locked() == Some(false)
                    && shared.own_selection.load(Ordering::Acquire)
                    && shared.clipboard_ready.load(Ordering::Acquire)
                    && shared.change_count.load(Ordering::Acquire) == revision
                    && shared.session.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(&session)
            };
            if !valid() {
                let _ = selection_write_done(&bus, &session, serial, false);
                return;
            }
            let payload = {
                let map = shared.payloads.lock().unwrap_or_else(|error| error.into_inner());
                map.get(&mime)
                    .cloned()
                    .or_else(|| fallback_payload(&map, &mime).cloned())
            };
            let Some(bytes) = payload else {
                let _ = selection_write_done(&bus, &session, serial, false);
                return;
            };
            let message = match Message::new_method_call(PORTAL_DEST, PORTAL_PATH, PORTAL_CLIPBOARD, "SelectionWrite") {
                Ok(message) => message
                    .append1(object_path(&session))
                    .append1(MessageItem::UInt32(serial)),
                Err(error) => {
                    tracing::debug!(%error, "构造 SelectionWrite 失败");
                    return;
                }
            };
            let raw = match bus.call_method(message, DIRECT_CALL_TIMEOUT) {
                Ok(reply) => {
                    let items = reply.get_items();
                    match items.into_iter().next() {
                        Some(MessageItem::UnixFd(fd)) => fd.into_fd(),
                        _ => {
                            tracing::debug!("SelectionWrite 未返回文件描述符");
                            let _ = selection_write_done(&bus, &session, serial, false);
                            return;
                        }
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, "SelectionWrite 调用失败");
                    let _ = selection_write_done(&bus, &session, serial, false);
                    return;
                }
            };
            let ok = write_all_fd(raw, &bytes, valid, Duration::from_secs(5)).is_ok() && valid();
            if !ok {
                tracing::debug!(%mime, "写入 SelectionTransfer 数据失败");
            }
            let _ = selection_write_done(&bus, &session, serial, ok);
        });
}

fn fallback_payload<'a>(map: &'a HashMap<String, Vec<u8>>, mime: &str) -> Option<&'a Vec<u8>> {
    const TEXT_ALIASES: &[&str] = &[
        "text/plain;charset=utf-8",
        "UTF8_STRING",
        "text/plain",
        "STRING",
        "TEXT",
    ];
    const HTML_ALIASES: &[&str] = &["text/html", "text/html;charset=utf-8"];
    const RTF_ALIASES: &[&str] = &["application/rtf", "text/rtf"];
    const URI_ALIASES: &[&str] = &["text/uri-list", "x-special/gnome-copied-files"];
    let aliases: &[&str] = if TEXT_ALIASES.contains(&mime) {
        TEXT_ALIASES
    } else if HTML_ALIASES.contains(&mime) {
        HTML_ALIASES
    } else if RTF_ALIASES.contains(&mime) {
        RTF_ALIASES
    } else if URI_ALIASES.contains(&mime) {
        URI_ALIASES
    } else if mime == "image/png" {
        &["image/png"]
    } else {
        &[]
    };
    aliases.iter().find_map(|alias| map.get(*alias))
}

fn selection_write_done(bus: &Bus, session: &str, serial: u32, success: bool) -> Result<(), String> {
    let message = Message::new_method_call(PORTAL_DEST, PORTAL_PATH, PORTAL_CLIPBOARD, "SelectionWriteDone")
        .map_err(|error| format!("构造 SelectionWriteDone 失败：{error}"))?
        .append1(object_path(session))
        .append1(MessageItem::UInt32(serial))
        .append1(MessageItem::Bool(success));
    bus.call_method(message, DIRECT_CALL_TIMEOUT).map(|_| ())
}

/// 关闭 fd 的 RAII 守卫。
struct FdGuard(RawFd);

impl Drop for FdGuard {
    fn drop(&mut self) {
        // SAFETY: fd 由本守卫独占，关闭后不再使用。
        unsafe {
            libc::close(self.0);
        }
    }
}

fn read_all_fd(raw: RawFd, valid: impl Fn() -> bool) -> Result<Vec<u8>, String> {
    const MAX_BYTES: usize = 256 * 1024 * 1024;
    let guard = FdGuard(raw);
    let mut output = Vec::new();
    let mut buffer = [0u8; 65536];
    let start = std::time::Instant::now();
    loop {
        if !valid() || start.elapsed() >= Duration::from_secs(5) {
            return Err("读取剪贴板已取消或超时".into());
        }
        let mut pfd = libc::pollfd {
            fd: guard.0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: pfd 是有效的单元素数组。
        let ready = unsafe { libc::poll(&mut pfd, 1, 50) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("轮询剪贴板管道失败：{error}"));
        }
        if ready == 0 || !valid() {
            continue;
        }
        // SAFETY: 缓冲区与长度均有效；guard.0 为可读 fd。
        let count = unsafe { libc::read(guard.0, buffer.as_mut_ptr().cast(), buffer.len()) };
        if count < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("读取剪贴板失败：{error}"));
        }
        if count == 0 {
            break;
        }
        let count = count as usize;
        if output.len().saturating_add(count) > MAX_BYTES {
            return Err("剪贴板内容超过 256 MiB 上限".into());
        }
        output.extend_from_slice(&buffer[..count]);
    }
    Ok(output)
}

fn write_all_fd(raw: RawFd, data: &[u8], valid: impl Fn() -> bool, timeout: Duration) -> Result<(), String> {
    let guard = FdGuard(raw);
    // A blocking write larger than PIPE_BUF can hang even after POLLOUT.
    // SAFETY: guard owns the portal pipe until this function returns.
    let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let start = std::time::Instant::now();
    let mut offset = 0usize;
    while offset < data.len() {
        if !valid() || start.elapsed() >= timeout {
            return Err("剪贴板传输已取消或超时".into());
        }
        let mut pfd = libc::pollfd {
            fd: guard.0,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: pfd 是有效的单元素数组。
        let ready = unsafe { libc::poll(&mut pfd, 1, 50) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("轮询剪贴板写入失败：{error}"));
        }
        if ready == 0 || !valid() {
            continue;
        }
        // SAFETY: 切片剩余部分有效；guard.0 为可写 fd。
        let written = unsafe {
            libc::write(
                guard.0,
                data[offset..].as_ptr().cast(),
                (data.len() - offset).min(65536),
            )
        };
        if written < 0 {
            let error = std::io::Error::last_os_error();
            if matches!(
                error.kind(),
                std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
            ) {
                continue;
            }
            return Err(format!("写入剪贴板失败：{error}"));
        }
        if written == 0 {
            return Err("剪贴板管道已关闭".into());
        }
        offset += written as usize;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_and_revoked_transfers_close_the_pipe() {
        use std::os::fd::IntoRawFd;
        let (reader, _writer) = std::io::pipe().unwrap();
        assert!(read_all_fd(reader.into_raw_fd(), || false).is_err());
        for valid in [false, true] {
            let (reader, writer) = std::io::pipe().unwrap();
            let start = std::time::Instant::now();
            let result = write_all_fd(
                writer.into_raw_fd(),
                &vec![42; 2_000_000],
                || valid,
                Duration::from_millis(100),
            );
            assert!(result.is_err());
            assert!(start.elapsed() < Duration::from_secs(2));
            let data = read_all_fd(reader.into_raw_fd(), || true).unwrap();
            assert_eq!(data.is_empty(), !valid);
        }
    }

    #[test]
    fn coordinates_require_a_matching_authorized_stream() {
        let portal = Portal {
            tx: mpsc::channel().0,
            shared: Arc::new(Shared::new()),
            retry: mpsc::sync_channel(1).0,
            generation: AtomicU64::new(0),
        };
        assert!(portal.map_point(0.0, 0.0).is_err());
        portal.shared.streams.lock().unwrap().push(StreamInfo {
            id: 12,
            position: Some((-1920, 0)),
            size: Some((1920, 1200)),
        });
        assert_eq!(portal.map_point(-0.5, 200.0).unwrap(), (12, 1919.5, 200.0));
        assert!(portal.map_point(0.0, 200.0).is_err());
        assert!(portal.map_point(-1.0, f64::NAN).is_err());
        portal.shared.set_unavailable("closed");
        assert!(portal.map_point(-1.0, 200.0).is_err());
    }
}
