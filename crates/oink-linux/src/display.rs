//! 显示器枚举与临时位置调整：`org.gnome.Mutter.DisplayConfig`。
//!
//! GNOME Wayland 没有公开的跨进程显示器查询接口，Mutter 的 DisplayConfig D-Bus
//! 接口提供当前配置的只读视图（`GetCurrentState` + `MonitorsChanged` 信号）。
//! 仅在显式提交原生布局时调用 ApplyMonitorsConfig 验证并临时调整位置。
//!
//! 本模块为 Linux 移植新增（GPL-3.0-only，遵循项目许可）。

use crate::bus::{Bus, as_array, as_bool, as_f64, as_i32, as_str, as_u32, dict_get};
use dbus::arg::messageitem::MessageItem;
use dbus::message::Message;
use std::sync::Arc;
use std::time::Duration;

const DEST: &str = "org.gnome.Mutter.DisplayConfig";
const PATH: &str = "/org/gnome/Mutter/DisplayConfig";
const IFACE: &str = "org.gnome.Mutter.DisplayConfig";

/// 一个活动逻辑显示器（坐标为逻辑像素，原点在全局左上角）。
#[derive(Debug, Clone, PartialEq)]
pub struct LinuxDisplay {
    /// 稳定键：`mutter:{connector}:{vendor}:{product}:{serial}`。
    pub key: String,
    pub connector: String,
    pub mode_id: String,
    pub scale: f64,
    pub transform: u32,
    pub mirror_of: Option<String>,
    pub name: String,
    /// 逻辑布局中的位置与大小。
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// 当前模式的实际像素尺寸（已按旋转换算）。
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub rotation_deg: u16,
    pub is_primary: bool,
    pub is_builtin: bool,
    pub is_virtual: bool,
}

/// `watch_monitors` 返回的守卫；释放后停止投递显示器变化回调。
#[derive(Debug)]
pub struct MonitorWatch {
    _bus: Bus,
}

fn as_struct(item: &MessageItem) -> Option<&[MessageItem]> {
    match item.peel() {
        MessageItem::Struct(items) => Some(items.as_slice()),
        _ => None,
    }
}

fn key_bool(dict: &MessageItem, key: &str) -> Option<bool> {
    as_bool(dict_get(dict, key)?)
}

fn str_tuple(item: &MessageItem) -> Option<(String, String, String, String)> {
    let fields = as_struct(item)?;
    if fields.len() < 4 {
        return None;
    }
    Some((
        as_str(&fields[0])?.to_string(),
        as_str(&fields[1])?.to_string(),
        as_str(&fields[2])?.to_string(),
        as_str(&fields[3])?.to_string(),
    ))
}

struct MonitorState {
    tuple: (String, String, String, String),
    mode: Option<(i32, i32)>,
    mode_id: String,
    name: Option<String>,
    is_builtin: bool,
}

struct LogicalState {
    x: i32,
    y: i32,
    scale: f64,
    transform: u32,
    primary: bool,
    monitors: Vec<(String, String, String, String)>,
}

fn parse_current_state(items: &[MessageItem]) -> Result<Vec<LinuxDisplay>, String> {
    // GetCurrentState: (u serial, a((ssss)a(siiddada{sv})a{sv}) monitors,
    //                  a(iiduba(ssss)a{sv}) logical_monitors, a{sv} properties)
    let monitors_item = items.get(1).ok_or("DisplayConfig 响应缺少显示器列表")?;
    let logical_item = items.get(2).ok_or("DisplayConfig 响应缺少逻辑显示器列表")?;
    let monitors = as_array(monitors_item).ok_or("显示器列表类型不符")?;
    let logicals = as_array(logical_item).ok_or("逻辑显示器列表类型不符")?;

    let mut states: Vec<MonitorState> = Vec::new();
    for item in monitors {
        let Some(fields) = as_struct(item) else {
            continue;
        };
        if fields.len() < 3 {
            continue;
        }
        let Some(tuple) = str_tuple(&fields[0]) else {
            continue;
        };
        let mut mode = None;
        let mut mode_id = String::new();
        let mut preferred = None;
        if let Some(modes) = as_array(&fields[1]) {
            for m in modes {
                let Some(mf) = as_struct(m) else {
                    continue;
                };
                // (s id, i w, i h, d refresh, d preferred_scale, ad scales, a{sv} props)
                if mf.len() < 7 {
                    continue;
                }
                let dims = (as_i32(&mf[1]).unwrap_or(0), as_i32(&mf[2]).unwrap_or(0));
                if dims.0 <= 0 || dims.1 <= 0 {
                    continue;
                }
                let props = &mf[6];
                if key_bool(props, "is-current").unwrap_or(false) {
                    mode_id = as_str(&mf[0]).unwrap_or_default().to_owned();
                    mode = Some(dims);
                    break;
                }
                if preferred.is_none() && key_bool(props, "is-preferred").unwrap_or(false) {
                    preferred = Some(dims);
                }
            }
        }
        let mode = mode.or(preferred);
        let props = &fields[2];
        let name = dict_get(props, "display-name")
            .and_then(as_str)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let is_builtin = key_bool(props, "is-builtin").unwrap_or(false);
        states.push(MonitorState {
            tuple,
            mode,
            mode_id,
            name,
            is_builtin,
        });
    }

    let mut result = Vec::new();
    for item in logicals {
        let Some(fields) = as_struct(item) else {
            continue;
        };
        // (i x, i y, d scale, u transform, b primary, a(ssss) monitors, a{sv} props)
        if fields.len() < 6 {
            continue;
        }
        let x = as_i32(&fields[0]).unwrap_or(0);
        let y = as_i32(&fields[1]).unwrap_or(0);
        let scale = as_f64(&fields[2]).unwrap_or(1.0);
        let scale = if scale > 0.01 { scale } else { 1.0 };
        let transform = as_u32(&fields[3]).unwrap_or(0);
        let primary = as_bool(&fields[4]).unwrap_or(false);
        let Some(monitor_items) = as_array(&fields[5]) else {
            continue;
        };
        let mut logical = LogicalState {
            x,
            y,
            scale,
            transform,
            primary,
            monitors: Vec::new(),
        };
        for m in monitor_items {
            if let Some(tuple) = str_tuple(m) {
                logical.monitors.push(tuple);
            }
        }

        let mut source = None;
        for (index, tuple) in logical.monitors.iter().enumerate() {
            let Some(state) = states.iter().find(|state| &state.tuple == tuple) else {
                continue;
            };
            let Some((raw_w, raw_h)) = state.mode else {
                continue;
            };
            let rotation = (logical.transform % 4) * 90;
            let swapped = matches!(logical.transform % 4, 1 | 3);
            let (pixel_w, pixel_h) = if swapped {
                (raw_h as u32, raw_w as u32)
            } else {
                (raw_w as u32, raw_h as u32)
            };
            // Mutter 逻辑显示器坐标已应用缩放；逻辑尺寸由当前模式像素数除以缩放得到。
            let logical_w = (f64::from(pixel_w) / logical.scale).round().max(1.0) as i32;
            let logical_h = (f64::from(pixel_h) / logical.scale).round().max(1.0) as i32;
            let connector = state.tuple.0.clone();
            let name = state
                .name
                .clone()
                .or_else(|| {
                    let product = state.tuple.2.trim();
                    (!product.is_empty()).then(|| product.to_string())
                })
                .unwrap_or_else(|| connector.clone());
            let key = format!(
                "mutter:{}:{}:{}:{}",
                state.tuple.0.trim(),
                state.tuple.1.trim(),
                state.tuple.2.trim(),
                state.tuple.3.trim()
            );
            let virtual_display = connector.starts_with("Virtual")
                || connector.starts_with("virtual")
                || connector.starts_with("Meta-")
                || connector.starts_with("DVI-I-Virtual");
            let mirror_of = source.clone();
            if index == 0 {
                source = Some(key.clone());
            }
            result.push(LinuxDisplay {
                mirror_of,
                mode_id: state.mode_id.clone(),
                scale: logical.scale,
                transform: logical.transform,
                key,
                connector,
                name,
                x: logical.x,
                y: logical.y,
                width: logical_w,
                height: logical_h,
                pixel_width: pixel_w,
                pixel_height: pixel_h,
                rotation_deg: rotation as u16,
                is_primary: logical.primary && index == 0,
                is_builtin: state.is_builtin,
                is_virtual: virtual_display,
            });
        }
    }
    if result.is_empty() {
        return Err("Mutter DisplayConfig 未返回任何活动显示器".into());
    }
    // 主屏排在最前，其余按布局位置排序，保证顺序稳定。
    result.sort_by(|a, b| {
        b.is_primary
            .cmp(&a.is_primary)
            .then(a.x.cmp(&b.x))
            .then(a.y.cmp(&b.y))
            .then(a.key.cmp(&b.key))
    });
    Ok(result)
}

/// 读取当前显示器配置（只读）。
pub fn fetch_displays() -> Result<Vec<LinuxDisplay>, String> {
    Ok(Snapshot::read()?.displays)
}

pub struct Snapshot {
    pub displays: Vec<LinuxDisplay>,
    serial: u32,
    layout_mode: Option<u32>,
    active_count: usize,
}
impl Snapshot {
    pub fn read() -> Result<Self, String> {
        let bus = Bus::connect()?;
        let msg = Message::new_method_call(DEST, PATH, IFACE, "GetCurrentState")
            .map_err(|error| format!("构造显示器查询消息失败：{error}"))?;
        let reply = bus
            .call_method(msg, Duration::from_secs(3))
            .map_err(|error| format!("读取 Mutter 显示配置失败：{error}"))?;
        let items = reply.get_items();
        let serial = items.first().and_then(as_u32).ok_or("missing monitor serial")?;
        let layout_mode = items
            .get(3)
            .and_then(|props| dict_get(props, "layout-mode"))
            .and_then(as_u32);
        let active_count = items
            .get(2)
            .and_then(as_array)
            .ok_or("missing logical monitors")?
            .iter()
            .map(|m| {
                as_struct(m)
                    .and_then(|fields| fields.get(5))
                    .and_then(as_array)
                    .map_or(0, <[MessageItem]>::len)
            })
            .sum();
        Ok(Self {
            serial,
            layout_mode,
            active_count,
            displays: parse_current_state(&items)?,
        })
    }

    pub fn apply_origins(&self, positions: &std::collections::HashMap<String, (i32, i32)>) -> Result<(), String> {
        use crate::bus::{dict_sv, empty_dict};
        if self.displays.len() != self.active_count
            || self.displays.iter().any(|d| d.mode_id.is_empty())
            || crate::lock::locked() != Some(false)
        {
            return Err("incomplete or locked monitor session".into());
        }
        let mut logical = Vec::new();
        for source in self.displays.iter().filter(|d| d.mirror_of.is_none()) {
            let &(x, y) = positions.get(&source.key).ok_or("missing origin")?;
            let monitors = self
                .displays
                .iter()
                .filter(|d| d.key == source.key || d.mirror_of.as_ref() == Some(&source.key))
                .map(|d| {
                    MessageItem::Struct(vec![
                        MessageItem::Str(d.connector.clone()),
                        MessageItem::Str(d.mode_id.clone()),
                        empty_dict(),
                    ])
                })
                .collect();
            logical.push(MessageItem::Struct(vec![
                MessageItem::Int32(x),
                MessageItem::Int32(y),
                MessageItem::Double(source.scale),
                MessageItem::UInt32(source.transform),
                MessageItem::Bool(source.is_primary),
                MessageItem::new_array(monitors).map_err(|_| "invalid mirror group")?,
            ]));
        }
        let props = self.layout_mode.map_or_else(empty_dict, |mode| {
            dict_sv(vec![("layout-mode", MessageItem::UInt32(mode))])
        });
        let groups = MessageItem::new_array(logical).map_err(|_| "invalid monitor configuration")?;
        let bus = Bus::connect()?;
        // Verify then apply temporarily. Both requests use the same compositor serial.
        for method in [0u32, 1] {
            let msg = Message::new_method_call(DEST, PATH, IFACE, "ApplyMonitorsConfig")?
                .append3(self.serial, method, groups.clone())
                .append1(props.clone());
            bus.call_method(msg, Duration::from_secs(5))?;
        }
        Ok(())
    }
}

/// 注册显示器变化回调；回调在 D-Bus 线程执行，应尽快返回。
pub fn watch_monitors(handler: Arc<dyn Fn() + Send + Sync>) -> Result<MonitorWatch, String> {
    let bus = Bus::connect()?;
    bus.add_signal(IFACE, "MonitorsChanged", move |_msg| {
        handler();
    })?;
    Ok(MonitorWatch { _bus: bus })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 需要真实 GNOME Wayland 会话（只读查询，不触发任何授权对话框）。
    #[test]
    #[ignore = "需要真实 D-Bus 会话"]
    fn live_fetch_displays() {
        let displays = fetch_displays().expect("读取 Mutter 显示器配置");
        for display in &displays {
            eprintln!("{display:?}");
        }
        assert!(!displays.is_empty());
        assert!(displays.iter().any(|display| display.is_primary));
    }
}
