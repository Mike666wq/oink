//! Linux Wayland 剪贴板后端。
//!
//! 通过 `org.freedesktop.portal.Clipboard` 直接读写 MIME 数据，不启动
//! `wl-paste` 轮询。支持 UTF-8 文本、HTML、RTF、PNG 和 `text/uri-list` 文件清单，
//! 变化监听使用 portal 的变化计数并保留暂停开关。
//!
//! 本模块为 Linux 移植新增（GPL-3.0-only，遵循项目许可）。

use std::collections::HashMap;
mod native;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::{
    ChangeHandler, ClipData, ClipSnapshot, ClipboardBackend, ClipboardError, FileEntry, NativeSpec, Sensitivity,
};
pub(crate) fn backend() -> Result<Box<dyn ClipboardBackend>, ClipboardError> {
    Ok(Box::new(LinuxClipboard {
        store: Mutex::new(None),
        published: Mutex::new(None),
        watcher: Mutex::new(None),
        paused: Arc::new(AtomicBool::new(false)),
    }))
}

struct Watcher {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}
impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct LinuxClipboard {
    store: Mutex<Option<PathBuf>>,
    published: Mutex<Option<crate::store::Batch>>,
    watcher: Mutex<Option<Watcher>>,
    paused: Arc<AtomicBool>,
}

fn portal() -> Arc<oink_linux::portal::Portal> {
    oink_linux::portal::Portal::global()
}

fn first_mime(mimes: &[String], candidates: &[&str]) -> Option<String> {
    candidates
        .iter()
        .find_map(|wanted| mimes.iter().find(|mime| mime.eq_ignore_ascii_case(wanted)).cloned())
}

fn decode_text(bytes: Vec<u8>) -> String {
    if bytes.starts_with(&[0xff, 0xfe]) {
        let units = bytes[2..].chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]]));
        String::from_utf16_lossy(&units.collect::<Vec<_>>())
    } else if bytes.starts_with(&[0xfe, 0xff]) {
        let units = bytes[2..].chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]]));
        String::from_utf16_lossy(&units.collect::<Vec<_>>())
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            };
            if let (Some(a), Some(b)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                let byte = a * 16 + b;
                if matches!(byte, 0 | b'/') {
                    return None;
                }
                out.push(byte);
                i += 3;
                continue;
            }
            return None;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok().filter(|s| !s.contains('\0'))
}

fn percent_encode(input: &str) -> String {
    input
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'.' | b'_' | b'-' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn uri_entries(text: &str) -> Vec<FileEntry> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let url = line.strip_prefix("file://")?;
            let url = url.strip_prefix("localhost").unwrap_or(url);
            if !url.starts_with('/') || url.contains(['?', '#']) {
                return None;
            }
            let path = PathBuf::from(percent_decode(url)?);
            if path.file_name().is_none() || path.components().any(|p| p == std::path::Component::ParentDir) {
                return None;
            }
            let meta = std::fs::metadata(&path).ok();
            Some(FileEntry {
                path: path.file_name().and_then(|v| v.to_str()).unwrap_or("file").to_string(),
                is_dir: meta.as_ref().is_some_and(std::fs::Metadata::is_dir),
                size: meta.as_ref().map_or(0, std::fs::Metadata::len),
                modified_ms: meta
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64),
                local_path: Some(path),
            })
        })
        .collect()
}

fn uri_list(entries: &[FileEntry]) -> String {
    entries
        .iter()
        .filter_map(|entry| entry.local_path.as_ref())
        .map(|path| {
            let value = path.to_string_lossy();
            format!("file://{}", percent_encode(&value))
        })
        .collect::<Vec<_>>()
        .join("\r\n")
        + "\r\n"
}

impl ClipboardBackend for LinuxClipboard {
    fn initialize_store(&self, data: PathBuf) {
        *self.store.lock().unwrap_or_else(|e| e.into_inner()) = Some(data);
    }
    fn change_count(&self) -> u64 {
        portal().change_count()
    }

    fn read(&self) -> Result<ClipSnapshot, ClipboardError> {
        let p = portal();
        if !p.clipboard_ready() {
            return Err(ClipboardError::Platform(format!(
                "Wayland 剪贴板门户不可用：{:?}",
                p.status()
            )));
        }
        let before = p.change_count();
        let mimes = p.selection_mimes();
        let mut items = Vec::new();
        if let Some(mime) = first_mime(
            &mimes,
            &["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "STRING"],
        ) {
            let text = decode_text(p.selection_read(&mime).map_err(ClipboardError::Platform)?);
            items.push(ClipData::Text(text));
        }
        if let Some(mime) = first_mime(&mimes, &["text/html", "text/html;charset=utf-8"]) {
            let html = decode_text(p.selection_read(&mime).map_err(ClipboardError::Platform)?);
            items.push(ClipData::Html(html));
        }
        if let Some(mime) = first_mime(&mimes, &["application/rtf", "text/rtf"]) {
            items.push(ClipData::Rtf(
                p.selection_read(&mime).map_err(ClipboardError::Platform)?,
            ));
        }
        if let Some(mime) = first_mime(&mimes, &["image/png"]) {
            items.push(ClipData::Png(
                p.selection_read(&mime).map_err(ClipboardError::Platform)?,
            ));
        }
        if let Some(mime) = first_mime(&mimes, &["text/uri-list", "x-special/gnome-copied-files"]) {
            let mut text = decode_text(p.selection_read(&mime).map_err(ClipboardError::Platform)?);
            if text.starts_with("copy\n") || text.starts_with("cut\n") {
                text = text.split_once('\n').map_or(text.clone(), |(_, rest)| rest.to_string());
            }
            let files = uri_entries(&text);
            if !files.is_empty() {
                items.push(ClipData::Files(files));
            }
        }
        if p.change_count() != before {
            return Err(ClipboardError::Busy);
        }
        Ok(ClipSnapshot {
            items,
            sensitivity: Sensitivity::Normal,
            change_count: before,
        })
    }

    fn capture(&self, _data: &Path) -> Result<crate::CapturedClipboard, ClipboardError> {
        let p = portal();
        if !p.clipboard_ready() {
            return Err(ClipboardError::Platform(format!(
                "Wayland 剪贴板门户不可用：{:?}",
                p.status()
            )));
        }
        let generation = p.change_count();
        let mimes = p.selection_mimes();
        native::capture(
            generation,
            &mimes,
            Arc::new(move || {
                if p.change_count() == generation && p.clipboard_ready() {
                    Ok(())
                } else {
                    Err(crate::content::clipboard::changed())
                }
            }),
            |mime| portal().selection_read(mime).map_err(std::io::Error::other),
        )
    }

    fn write_native(&self, spec: NativeSpec) -> Result<u64, ClipboardError> {
        self.write_native_guarded(spec, Arc::new(|| Ok(())))
    }
    fn write_native_guarded(
        &self,
        spec: NativeSpec,
        guard: crate::content::ReaderGuard,
    ) -> Result<u64, ClipboardError> {
        self.write_native_cancellable(spec, guard, Arc::new(|| Ok(())))
    }
    fn write_native_cancellable(
        &self,
        spec: NativeSpec,
        guard: crate::content::ReaderGuard,
        current: crate::content::ReaderGuard,
    ) -> Result<u64, ClipboardError> {
        let data = self.store.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (payloads, batch) = native::prepare(spec, data.as_deref(), current)?;
        let mut slot = self.published.lock().unwrap_or_else(|e| e.into_inner());
        guard().map_err(|_| ClipboardError::Busy)?;
        let count = portal().set_selection(payloads).map_err(ClipboardError::Platform)?;
        *slot = batch;
        Ok(count)
    }

    fn write(&self, items: &[ClipData], _sensitivity: Sensitivity) -> Result<u64, ClipboardError> {
        let mut payloads = HashMap::new();
        for item in items {
            match item {
                ClipData::Text(text) => {
                    payloads.insert("text/plain;charset=utf-8".into(), text.as_bytes().to_vec());
                }
                ClipData::Html(html) => {
                    payloads.insert("text/html".into(), html.as_bytes().to_vec());
                }
                ClipData::Rtf(rtf) => {
                    payloads.insert("application/rtf".into(), rtf.clone());
                }
                ClipData::Png(png) => {
                    payloads.insert("image/png".into(), png.clone());
                }
                ClipData::Files(files) => {
                    let uri = uri_list(files);
                    payloads.insert("text/uri-list".into(), uri.as_bytes().to_vec());
                    payloads.insert(
                        "x-special/gnome-copied-files".into(),
                        format!("copy\n{uri}").into_bytes(),
                    );
                }
                ClipData::Custom { name, bytes, .. } => {
                    payloads.insert(name.clone(), bytes.clone());
                }
                ClipData::Native { .. } | ClipData::FileRoots(_) => {}
            }
        }
        portal().set_selection(payloads).map_err(ClipboardError::Platform)
    }

    fn watch(&self, on_change: ChangeHandler) -> Result<(), ClipboardError> {
        let mut slot = self.watcher.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Ok(());
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let paused = self.paused.clone();
        let thread = std::thread::Builder::new()
            .name("oink-clipboard-wayland".into())
            .spawn(move || {
                let p = portal();
                let mut last = p.change_count();
                while !stop_thread.load(Ordering::Acquire) {
                    if !paused.load(Ordering::Acquire) {
                        let now = p.change_count();
                        if now != last {
                            last = now;
                            on_change();
                        }
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            })
            .map_err(|e| ClipboardError::Platform(format!("创建剪贴板监听线程失败：{e}")))?;
        *slot = Some(Watcher {
            stop,
            thread: Some(thread),
        });
        Ok(())
    }
    fn set_watch_paused(&self, paused: bool) -> Result<(), ClipboardError> {
        self.paused.store(paused, Ordering::Release);
        Ok(())
    }
}

impl Drop for LinuxClipboard {
    fn drop(&mut self) {
        let _ = self.watcher.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn percent_roundtrip() {
        let value = "/tmp/a name/中文.txt";
        assert_eq!(percent_decode(&percent_encode(value)).as_deref(), Some(value));
        for invalid in [
            "file://host/tmp/x",
            "file:///a/%2e%2e/b",
            "file:///a%00",
            "file:///a%zz",
            "file:///a%ff",
            "file:///a%2fb",
        ] {
            assert!(uri_entries(invalid).is_empty());
        }
    }
    #[test]
    fn uri_list_has_crlf_terminated_file_urls() {
        let entries = vec![FileEntry {
            path: "a".into(),
            is_dir: false,
            size: 1,
            modified_ms: None,
            local_path: Some(PathBuf::from("/tmp/a b")),
        }];
        assert_eq!(uri_list(&entries), "file:///tmp/a%20b\r\n");
    }
}
