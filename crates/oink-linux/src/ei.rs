//! libei receiver 的最小 FFI 封装。
//!
//! 仅覆盖 InputCapture 截获主控所需的 receiver 接口：接收 EIS 虚拟设备的
//! 指针/按键/滚轮/键盘事件，并绑定能力。所有 `unsafe` 调用都紧邻声明并注明安全性。
//!
//! 本模块为 Linux 移植新增（GPL-3.0-only，遵循项目许可）。

use std::ffi::c_void;
use std::os::unix::io::RawFd;

/// libei 不透明句柄类型（与 C 结构体布局兼容）。
#[derive(Debug)]
#[repr(C)]
pub struct Ei {
    _private: [u8; 0],
}

#[derive(Debug)]
#[repr(C)]
pub struct EiSeat {
    _private: [u8; 0],
}

#[derive(Debug)]
#[repr(C)]
pub struct EiDevice {
    _private: [u8; 0],
}

#[repr(C)]
struct EiEventOpaque {
    _private: [u8; 0],
}

#[link(name = "ei")]
unsafe extern "C" {
    fn ei_new_receiver(user_data: *mut c_void) -> *mut Ei;
    fn ei_unref(ei: *mut Ei) -> *mut Ei;
    fn ei_setup_backend_fd(ei: *mut Ei, fd: i32) -> i32;
    fn ei_dispatch(ei: *mut Ei);
    fn ei_get_event(ei: *mut Ei) -> *mut EiEventOpaque;
    fn ei_event_unref(event: *mut EiEventOpaque) -> *mut EiEventOpaque;
    fn ei_event_get_type(event: *mut EiEventOpaque) -> i32;
    fn ei_event_get_device(event: *mut EiEventOpaque) -> *mut EiDevice;
    fn ei_event_get_seat(event: *mut EiEventOpaque) -> *mut EiSeat;
    fn ei_event_emulating_get_sequence(event: *mut EiEventOpaque) -> u32;
    fn ei_seat_bind_capabilities(seat: *mut EiSeat, ...);
    fn ei_event_pointer_get_dx(event: *mut EiEventOpaque) -> f64;
    fn ei_event_pointer_get_dy(event: *mut EiEventOpaque) -> f64;
    fn ei_event_pointer_get_absolute_x(event: *mut EiEventOpaque) -> f64;
    fn ei_event_pointer_get_absolute_y(event: *mut EiEventOpaque) -> f64;
    fn ei_event_button_get_button(event: *mut EiEventOpaque) -> u32;
    fn ei_event_button_get_is_press(event: *mut EiEventOpaque) -> bool;
    fn ei_event_scroll_get_dx(event: *mut EiEventOpaque) -> f64;
    fn ei_event_scroll_get_dy(event: *mut EiEventOpaque) -> f64;
    fn ei_event_scroll_get_discrete_dx(event: *mut EiEventOpaque) -> i32;
    fn ei_event_scroll_get_discrete_dy(event: *mut EiEventOpaque) -> i32;
    fn ei_event_keyboard_get_key(event: *mut EiEventOpaque) -> u32;
    fn ei_event_keyboard_get_key_is_press(event: *mut EiEventOpaque) -> bool;

}

pub const CAP_POINTER: i32 = 1 << 0;
pub const CAP_POINTER_ABSOLUTE: i32 = 1 << 1;
pub const CAP_KEYBOARD: i32 = 1 << 2;
pub const CAP_TOUCH: i32 = 1 << 3;
pub const CAP_SCROLL: i32 = 1 << 4;
pub const CAP_BUTTON: i32 = 1 << 5;

pub const EVENT_CONNECT: i32 = 1;
pub const EVENT_DISCONNECT: i32 = 2;
pub const EVENT_SEAT_ADDED: i32 = 3;
pub const EVENT_SEAT_REMOVED: i32 = 4;
pub const EVENT_DEVICE_ADDED: i32 = 5;
pub const EVENT_DEVICE_REMOVED: i32 = 6;
pub const EVENT_DEVICE_PAUSED: i32 = 7;
pub const EVENT_DEVICE_RESUMED: i32 = 8;
pub const EVENT_DEVICE_START_EMULATING: i32 = 200;
pub const EVENT_DEVICE_STOP_EMULATING: i32 = 201;
pub const EVENT_POINTER_MOTION: i32 = 300;
pub const EVENT_POINTER_MOTION_ABSOLUTE: i32 = 400;
pub const EVENT_BUTTON_BUTTON: i32 = 500;
pub const EVENT_SCROLL_DELTA: i32 = 600;
pub const EVENT_SCROLL_DISCRETE: i32 = 603;
pub const EVENT_KEYBOARD_KEY: i32 = 700;

/// 拥有一个 libei 上下文（接收端）。
pub struct EiContext {
    raw: *mut Ei,
}

// libei 上下文只在单线程事件循环中使用；这里仅用于在结构体中移动所有权。
unsafe impl Send for EiContext {}

impl std::fmt::Debug for EiContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EiContext").finish_non_exhaustive()
    }
}

impl EiContext {
    /// 创建 receiver 上下文。
    pub fn new_receiver() -> Option<Self> {
        // SAFETY: 传入空 user_data 是 libei 文档允许的用法；返回要么为空要么是有效上下文。
        let raw = unsafe { ei_new_receiver(std::ptr::null_mut()) };
        if raw.is_null() { None } else { Some(Self { raw }) }
    }

    /// 接管一个已连接的 EIS socket 文件描述符；成功与失败都由 libei 负责关闭该 fd。
    pub fn setup_fd(&mut self, fd: RawFd) -> Result<(), i32> {
        // SAFETY: raw 有效且本对象独占；libei 文档说明该函数接管 fd 所有权。
        let result = unsafe { ei_setup_backend_fd(self.raw, fd) };
        if result < 0 { Err(result) } else { Ok(()) }
    }

    /// 读取并分发当前可读的事件。
    pub fn dispatch(&mut self) {
        // SAFETY: raw 由 self 独占且在 Drop 前始终有效。
        unsafe { ei_dispatch(self.raw) };
    }

    /// 取出下一个事件。
    pub fn next_event(&mut self) -> Option<EiEvent> {
        // SAFETY: raw 有效；返回的事件由 libei 引用计数管理，交由 EiEvent 释放。
        let raw = unsafe { ei_get_event(self.raw) };
        if raw.is_null() { None } else { Some(EiEvent { raw }) }
    }
}

impl Drop for EiContext {
    fn drop(&mut self) {
        // SAFETY: raw 由 new_receiver 创建且尚未释放。
        unsafe { ei_unref(self.raw) };
    }
}

/// 单个 libei 事件；离开作用域时自动释放。
pub struct EiEvent {
    raw: *mut EiEventOpaque,
}

impl std::fmt::Debug for EiEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EiEvent").field("type", &self.kind()).finish()
    }
}

impl EiEvent {
    pub fn kind(&self) -> i32 {
        // SAFETY: self.raw 是 libei 返回的有效事件指针。
        unsafe { ei_event_get_type(self.raw) }
    }

    pub fn emulating_sequence(&self) -> u32 {
        // SAFETY: 仅对 EI_EVENT_DEVICE_START_EMULATING 调用有定义；调用方保证类型。
        unsafe { ei_event_emulating_get_sequence(self.raw) }
    }

    pub fn bind_seat(&self) -> bool {
        if self.kind() != EVENT_SEAT_ADDED {
            return false;
        }
        // SAFETY: the seat is borrowed from this event until binding finishes.
        let seat = unsafe { ei_event_get_seat(self.raw) };
        if seat.is_null() {
            return false;
        }
        unsafe {
            ei_seat_bind_capabilities(
                seat,
                CAP_POINTER,
                CAP_POINTER_ABSOLUTE,
                CAP_KEYBOARD,
                CAP_BUTTON,
                CAP_SCROLL,
                0i32,
            );
        }
        true
    }

    pub fn device(&self) -> *mut EiDevice {
        // SAFETY: 事件有效；返回的设备指针归 libei 所有。
        unsafe { ei_event_get_device(self.raw) }
    }

    pub fn pointer_delta(&self) -> (f64, f64) {
        // SAFETY: 仅在 EI_EVENT_POINTER_MOTION 上调用（调用方保证）。
        unsafe { (ei_event_pointer_get_dx(self.raw), ei_event_pointer_get_dy(self.raw)) }
    }

    pub fn pointer_absolute(&self) -> (f64, f64) {
        // SAFETY: 仅在 EI_EVENT_POINTER_MOTION_ABSOLUTE 上调用（调用方保证）。
        unsafe {
            (
                ei_event_pointer_get_absolute_x(self.raw),
                ei_event_pointer_get_absolute_y(self.raw),
            )
        }
    }

    pub fn button(&self) -> (u32, bool) {
        // SAFETY: 仅在 EI_EVENT_BUTTON_BUTTON 上调用（调用方保证）。
        unsafe {
            (
                ei_event_button_get_button(self.raw),
                ei_event_button_get_is_press(self.raw),
            )
        }
    }

    pub fn scroll_delta(&self) -> (f64, f64) {
        // SAFETY: 仅在 EI_EVENT_SCROLL_DELTA 上调用（调用方保证）。
        unsafe { (ei_event_scroll_get_dx(self.raw), ei_event_scroll_get_dy(self.raw)) }
    }

    pub fn scroll_discrete(&self) -> (i32, i32) {
        // SAFETY: 仅在 EI_EVENT_SCROLL_DISCRETE 上调用（调用方保证）。
        unsafe {
            (
                ei_event_scroll_get_discrete_dx(self.raw),
                ei_event_scroll_get_discrete_dy(self.raw),
            )
        }
    }

    pub fn key(&self) -> (u32, bool) {
        // SAFETY: 仅在 EI_EVENT_KEYBOARD_KEY 上调用（调用方保证）。
        unsafe {
            (
                ei_event_keyboard_get_key(self.raw),
                ei_event_keyboard_get_key_is_press(self.raw),
            )
        }
    }
}

impl Drop for EiEvent {
    fn drop(&mut self) {
        // SAFETY: self.raw 来自 ei_get_event，尚未释放。
        unsafe { ei_event_unref(self.raw) };
    }
}

/// 按键事件类型名称（日志用）。
pub fn event_type_name(kind: i32) -> &'static str {
    match kind {
        EVENT_CONNECT => "connect",
        EVENT_DISCONNECT => "disconnect",
        EVENT_SEAT_ADDED => "seat-added",
        EVENT_SEAT_REMOVED => "seat-removed",
        EVENT_DEVICE_ADDED => "device-added",
        EVENT_DEVICE_REMOVED => "device-removed",
        EVENT_DEVICE_PAUSED => "device-paused",
        EVENT_DEVICE_RESUMED => "device-resumed",
        EVENT_DEVICE_START_EMULATING => "start-emulating",
        EVENT_DEVICE_STOP_EMULATING => "stop-emulating",
        EVENT_POINTER_MOTION => "pointer-motion",
        EVENT_POINTER_MOTION_ABSOLUTE => "pointer-motion-absolute",
        EVENT_BUTTON_BUTTON => "button",
        EVENT_SCROLL_DELTA => "scroll-delta",
        EVENT_SCROLL_DISCRETE => "scroll-discrete",
        EVENT_KEYBOARD_KEY => "key",
        _ => "other",
    }
}
