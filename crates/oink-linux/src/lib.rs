#![cfg(target_os = "linux")]
//! Linux（Ubuntu 26.04 / GNOME 50 Wayland）平台支持。
//!
//! 本 crate 只封装 Linux 桌面接口，不依赖 `oink-input` / `oink-display` / `oink-clipboard`：
//! - [`bus`]：会话 D-Bus 工作线程（阻塞式调用 + 信号订阅 + portal Request/Response 关联）；
//! - [`portal`]：`org.freedesktop.portal` 的 RemoteDesktop / ScreenCast / Clipboard / InputCapture；
//! - [`display`]：`org.gnome.Mutter.DisplayConfig` 只读显示器枚举；
//! - [`lock`]：`org.gnome.ScreenSaver` 锁屏状态观察；
//! - [`keymap`]：HID Usage ↔ Linux evdev 键码（含鼠标按键）；
//! - [`ei`]：libei receiver 的最小 FFI 封装（InputCapture 主控截获）。
//!
//! 本模块为 Linux 移植新增（GPL-3.0-only，遵循项目许可）。

pub mod bus;
pub mod display;
pub mod ei;
pub mod keymap;
pub mod lock;
pub mod portal;
