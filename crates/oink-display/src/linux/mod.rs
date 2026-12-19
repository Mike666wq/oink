//! Linux（GNOME Wayland）显示器枚举：包装 `oink_linux::display` 的
//! `org.gnome.Mutter.DisplayConfig.GetCurrentState` 只读视图。
//!
//! - 坐标为 Mutter 逻辑像素（原生排列规划时归一到主屏原点），像素尺寸来自当前模式；
//! - 仅在明确提交布局时通过 Mutter 临时应用位置。
//! - 显示器变化通过 `MonitorsChanged` 信号通知。
//!
//! 本模块为 Linux 移植新增（GPL-3.0-only，遵循项目许可）。

mod wallpaper;

use std::sync::{Arc, Mutex, mpsc};

use oink_foundation::display::DisplayInfo;
use oink_foundation::geom::Rect;

use crate::{ChangeHandler, DisplayBackend, DisplayError};

pub(crate) fn backend() -> Result<Box<dyn DisplayBackend>, DisplayError> {
    Ok(Box::new(LinuxDisplays {
        cache: Mutex::new(Vec::new()),
        wallpaper: Mutex::new(None),
        watch: Mutex::new(None),
    }))
}

struct LinuxDisplays {
    cache: Mutex<Vec<DisplayInfo>>,
    wallpaper: Mutex<Option<Watch<wallpaper::SettingsWatch>>>,
    watch: Mutex<Option<Watch<oink_linux::display::MonitorWatch>>>,
}

fn convert(displays: Vec<oink_linux::display::LinuxDisplay>) -> Vec<DisplayInfo> {
    displays
        .into_iter()
        .map(|display| DisplayInfo {
            key: display.key,
            name: display.name,
            bounds: Rect::new(
                f64::from(display.x),
                f64::from(display.y),
                f64::from(display.width.max(1)),
                f64::from(display.height.max(1)),
            ),
            pixel_width: display.pixel_width,
            pixel_height: display.pixel_height,
            // Mutter D-Bus 接口不提供物理尺寸（EDID 对角线），由 Oink 布局使用默认参考值。
            reference_extent: None,
            rotation_deg: display.rotation_deg,
            is_primary: display.is_primary,
            is_builtin: display.is_builtin,
            is_virtual: display.is_virtual,
        })
        .collect()
}

impl LinuxDisplays {
    fn refresh(&self) -> Result<Vec<DisplayInfo>, DisplayError> {
        match oink_linux::display::fetch_displays() {
            Ok(displays) => {
                let converted = convert(displays);
                *self.cache.lock().unwrap_or_else(|error| error.into_inner()) = converted.clone();
                Ok(converted)
            }
            Err(error) => {
                // 会话短暂抖动（锁屏切换、总线重连）时保留上一次成功结果。
                let cached = self.cache.lock().unwrap_or_else(|error| error.into_inner()).clone();
                if cached.is_empty() {
                    Err(DisplayError::Platform(error))
                } else {
                    tracing::debug!(%error, "读取 Mutter 显示器配置失败，沿用上次枚举结果");
                    Ok(cached)
                }
            }
        }
    }
}

mod layout;
impl DisplayBackend for LinuxDisplays {
    fn native_configuration(&self) -> Result<crate::arrangement::NativeConfiguration, DisplayError> {
        layout::read()
    }
    fn apply_native_origins(
        &self,
        expected: &crate::arrangement::NativeConfiguration,
        origins: &[crate::arrangement::NativeOrigin],
    ) -> Result<crate::arrangement::NativeConfiguration, DisplayError> {
        layout::apply(expected, origins)
    }

    fn displays(&self) -> Result<Vec<DisplayInfo>, DisplayError> {
        self.refresh()
    }

    fn watch(&self, on_change: ChangeHandler) -> Result<(), DisplayError> {
        subscribe(&self.watch, on_change, |notify| {
            oink_linux::display::watch_monitors(notify).map_err(DisplayError::Platform)
        })
    }

    fn wallpapers(&self) -> Option<Vec<crate::wallpaper::DisplayWallpaper>> {
        wallpaper::read_all(&self.refresh().ok()?)
    }

    fn watch_wallpaper(&self, on_change: ChangeHandler) -> Result<(), DisplayError> {
        subscribe(&self.wallpaper, on_change, wallpaper::SettingsWatch::start)
    }
}

struct Watch<G> {
    _guard: G,
    handlers: Arc<Mutex<Vec<ChangeHandler>>>,
}

// Bus::call rejects synchronous re-entry from any D-Bus worker. Marshal events
// onto a separate thread, retaining both the routing and wallpaper subscribers.
fn subscribe<G>(
    slot: &Mutex<Option<Watch<G>>>,
    handler: ChangeHandler,
    register: impl FnOnce(ChangeHandler) -> Result<G, DisplayError>,
) -> Result<(), DisplayError> {
    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(watch) = slot.as_ref() {
        watch.handlers.lock().unwrap_or_else(|e| e.into_inner()).push(handler);
        return Ok(());
    }
    let handlers = Arc::new(Mutex::new(vec![handler]));
    let weak = Arc::downgrade(&handlers);
    let (tx, rx) = mpsc::sync_channel(1);
    let guard = register(Arc::new(move || {
        let _ = tx.try_send(());
    }))?;
    std::thread::Builder::new()
        .name("oink-display-events".into())
        .spawn(move || {
            while rx.recv().is_ok() {
                let Some(handlers) = weak.upgrade() else { break };
                let callbacks = handlers.lock().unwrap_or_else(|e| e.into_inner()).clone();
                for callback in callbacks {
                    callback();
                }
            }
        })
        .map_err(|e| DisplayError::Platform(e.to_string()))?;
    *slot = Some(Watch {
        _guard: guard,
        handlers,
    });
    Ok(())
}

#[cfg(test)]
mod watch_tests {
    use super::*;

    #[test]
    fn both_observers_run_off_the_bus_thread() {
        let slot = Mutex::new(None);
        let (tx, rx) = mpsc::channel();
        for n in 0..2 {
            let tx = tx.clone();
            subscribe(
                &slot,
                Arc::new(move || {
                    tx.send((n, std::thread::current().id())).unwrap();
                }),
                |notify| {
                    assert_eq!(n, 0);
                    Ok(notify)
                },
            )
            .unwrap();
        }
        let notify = slot.lock().unwrap().as_ref().unwrap()._guard.clone();
        notify();
        for n in 0..2 {
            let (index, thread) = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
            assert_eq!(index, n);
            assert_ne!(thread, std::thread::current().id());
        }
    }
}
