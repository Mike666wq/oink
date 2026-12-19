//! GNOME stores one background for the whole session. Read only local static
//! images. Neither paths nor thumbnails enter logs or a persistent cache.
use std::{path::PathBuf, sync::mpsc};

use gdk_pixbuf::{Colorspace, InterpType, Pixbuf};
use gio::{Settings, SettingsSchemaSource, prelude::*};
use glib::{MainContext, MainLoop};
use oink_foundation::{Rect, display::DisplayInfo};

use crate::{
    ChangeHandler, DisplayError,
    wallpaper::{DisplayWallpaper, TARGET_BYTES, Thumbnail, cover_rect, thumbnail_size},
};

const BACKGROUND: &str = "org.gnome.desktop.background";
const INTERFACE: &str = "org.gnome.desktop.interface";
const KEYS: &[&str] = &["picture-uri", "picture-uri-dark", "picture-options", "primary-color"];

// Looking up a missing schema through Settings::new would terminate the process
// on headless or non-GNOME installations. Check keys too for older GNOME versions.
fn settings(name: &str) -> Option<Settings> {
    let schema = SettingsSchemaSource::default()?.lookup(name, true)?;
    Some(Settings::new_full(&schema, None::<&gio::SettingsBackend>, None))
}

fn value(settings: &Settings, key: &str) -> Option<String> {
    settings
        .settings_schema()?
        .has_key(key)
        .then(|| settings.string(key).to_string())
}

fn local_image(uri: &str) -> Option<PathBuf> {
    let (path, host) = glib::filename_from_uri(uri).ok()?;
    if host.is_some_and(|host| !host.is_empty() && !host.eq_ignore_ascii_case("localhost")) {
        return None;
    }
    path.is_file().then_some(path)
}

pub(super) fn read_all(displays: &[DisplayInfo]) -> Option<Vec<DisplayWallpaper>> {
    let background = settings(BACKGROUND)?;
    let mode = value(&background, "picture-options")?;
    if mode == "none" || displays.is_empty() {
        return Some(vec![]);
    }
    let dark = settings(INTERFACE).and_then(|s| value(&s, "color-scheme")).as_deref() == Some("prefer-dark");
    let uri = if dark {
        value(&background, "picture-uri-dark").filter(|s| !s.is_empty())
    } else {
        None
    }
    .or_else(|| value(&background, "picture-uri"))?;
    let Some(path) = local_image(&uri) else {
        return Some(vec![]);
    };
    let Some((_, w, h)) = Pixbuf::file_info(&path) else {
        return Some(vec![]);
    };
    if w <= 0 || h <= 0 || i64::from(w) * i64::from(h) > 128_000_000 {
        return Some(vec![]);
    }
    let Some(image) = Pixbuf::from_file_at_scale(path, 4096.min(w), 4096.min(h), true)
        .ok()
        .and_then(|p| p.apply_embedded_orientation())
    else {
        return Some(vec![]);
    };
    let color = value(&background, "primary-color")
        .as_deref()
        .and_then(parse_color)
        .unwrap_or(0x000000ff);
    let desktop = displays.iter().map(|d| d.bounds).reduce(union)?;
    Some(
        displays
            .iter()
            .filter_map(|d| {
                let screen = d.bounds;
                let target = if mode == "spanned" { desktop } else { screen };
                let rect = placement(
                    &mode,
                    target,
                    f64::from(image.width()),
                    f64::from(image.height()),
                    f64::from(w.max(h)),
                );
                let thumbnail = render(&image, screen, rect, color, mode == "wallpaper")?;
                Some(DisplayWallpaper {
                    key: d.key.clone(),
                    thumbnail,
                })
            })
            .collect(),
    )
}

fn parse_color(s: &str) -> Option<u32> {
    let hex = s.strip_prefix('#')?;
    if !hex.is_ascii() || !matches!(hex.len(), 3 | 6 | 12) {
        return None;
    }
    let len = hex.len() / 3;
    let mut color = 0;
    for i in 0..3 {
        let channel = u32::from_str_radix(&hex[i * len..(i + 1) * len], 16).ok()?;
        color = (color << 8) | (channel * 255 / ((1 << (len * 4)) - 1));
    }
    Some((color << 8) | 255)
}

fn union(a: Rect, b: Rect) -> Rect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    Rect::new(x, y, a.right().max(b.right()) - x, a.bottom().max(b.bottom()) - y)
}

fn placement(mode: &str, target: Rect, iw: f64, ih: f64, native_edge: f64) -> Rect {
    let scale = match mode {
        "stretched" => return target,
        "scaled" => (target.w / iw).min(target.h / ih),
        "centered" | "wallpaper" => native_edge / iw.max(ih),
        _ => {
            let (x, y, w, h) = cover_rect(iw, ih, target.w, target.h);
            return Rect::new(target.x + x, target.y + y, w, h);
        }
    };
    let (w, h) = (iw * scale, ih * scale);
    Rect::new(target.x + (target.w - w) / 2., target.y + (target.h - h) / 2., w, h)
}

fn render(image: &Pixbuf, screen: Rect, rect: Rect, color: u32, tile: bool) -> Option<Thumbnail> {
    let (width, height) = thumbnail_size(screen.w, screen.h)?;
    let (w, h) = (width as i32, height as i32);
    let canvas = Pixbuf::new(Colorspace::Rgb, false, 8, w, h)?;
    canvas.fill(color);
    let (sx, sy) = (f64::from(w) / screen.w, f64::from(h) / screen.h);
    let (mut x, mut y) = ((rect.x - screen.x) * sx, (rect.y - screen.y) * sy);
    let (tw, th) = ((rect.w * sx).max(1.), (rect.h * sy).max(1.));
    if tile {
        x = x.rem_euclid(tw) - tw;
        y = y.rem_euclid(th) - th;
    }
    while y < f64::from(h) {
        let mut left = x;
        while left < f64::from(w) {
            let x0 = (left.round() as i32).max(0);
            let y0 = (y.round() as i32).max(0);
            let x1 = ((left + tw).round() as i32).min(w);
            let y1 = ((y + th).round() as i32).min(h);
            if x1 > x0 && y1 > y0 {
                image.composite(
                    &canvas,
                    x0,
                    y0,
                    x1 - x0,
                    y1 - y0,
                    left,
                    y,
                    tw / f64::from(image.width()),
                    th / f64::from(image.height()),
                    InterpType::Bilinear,
                    255,
                );
            }
            if !tile {
                break;
            }
            left += tw;
        }
        if !tile {
            break;
        }
        y += th;
    }
    for quality in ["86", "76", "64", "50", "32", "18", "8"] {
        let jpeg = canvas.save_to_bufferv("jpeg", &[("quality", quality)]).ok()?;
        if jpeg.len() <= TARGET_BYTES {
            return Some(Thumbnail {
                width: width as u16,
                height: height as u16,
                jpeg,
            });
        }
    }
    None
}

pub(super) struct SettingsWatch(MainLoop);

impl SettingsWatch {
    pub(super) fn start(notify: ChangeHandler) -> Result<Self, DisplayError> {
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("oink-wallpaper-settings".into())
            .spawn(move || {
                let context = MainContext::new();
                let _ = context.with_thread_default(|| {
                    let Some(background) = settings(BACKGROUND) else { return };
                    let interface = settings(INTERFACE);
                    for (settings, keys) in [(Some(&background), KEYS), (interface.as_ref(), &["color-scheme"][..])] {
                        let Some(settings) = settings else { continue };
                        for &key in keys {
                            if !settings.settings_schema().is_some_and(|schema| schema.has_key(key)) {
                                continue;
                            }
                            let notify = notify.clone();
                            settings.connect_changed(Some(key), move |_, _| notify());
                            // GSettings only signals keys read after connecting.
                            let _ = settings.value(key);
                        }
                    }
                    let main = MainLoop::new(Some(&context), false);
                    if tx.send(main.clone()).is_ok() {
                        main.run();
                    }
                });
            })
            .map_err(|e| DisplayError::Platform(e.to_string()))?;
        rx.recv().map(Self).map_err(|_| DisplayError::Unsupported)
    }
}

impl Drop for SettingsWatch {
    fn drop(&mut self) {
        let main = self.0.clone();
        self.0.context().invoke(move || main.quit());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spanned_wallpaper_uses_one_desktop_even_with_negative_origins() {
        let left = Rect::new(-1280., 0., 1280., 720.);
        let right = Rect::new(0., -360., 1920., 1080.);
        let desktop = union(left, right);
        assert_eq!(desktop, Rect::new(-1280., -360., 3200., 1080.));
        assert_eq!(placement("spanned", desktop, 3200., 1080., 3200.), desktop);
        assert_eq!(
            placement("zoom", left, 100., 100., 100.),
            Rect::new(-1280., -280., 1280., 1280.)
        );
        assert_eq!(
            placement("scaled", left, 100., 100., 100.),
            Rect::new(-1000., 0., 720., 720.)
        );
        assert_eq!(placement("stretched", left, 100., 100., 100.), left);
        assert_eq!(
            placement("centered", left, 100., 100., 100.),
            Rect::new(-690., 310., 100., 100.)
        );
    }

    #[test]
    fn local_files_only_and_escaped_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("图 1.png");
        std::fs::write(&path, []).unwrap();
        let uri = glib::filename_to_uri(&path, None).unwrap();
        assert_eq!(local_image(&uri), Some(path));
        assert_eq!(local_image("https://invalid.example/file"), None);
        assert_eq!(
            local_image(&uri.replacen("file:///", "file://invalid.example/", 1)),
            None
        );
    }

    #[test]
    fn background_colors_accept_gnome_hex_formats() {
        assert_eq!(parse_color("#fff"), Some(0xffffffff));
        assert_eq!(parse_color("#050f11"), Some(0x050f11ff));
        assert_eq!(parse_color("#123456789abc"), Some(0x12569aff));
        assert_eq!(parse_color("#zzzzzz"), None);
    }

    #[test]
    fn portrait_jpeg_is_bounded_and_in_memory() {
        let image = Pixbuf::new(Colorspace::Rgb, true, 8, 320, 240).unwrap();
        image.fill(0xff000080);
        let screen = Rect::new(0., 0., 1080., 1920.);
        let thumbnail = render(&image, screen, screen, 0x000000ff, false).unwrap();
        assert_eq!((thumbnail.width, thumbnail.height), (270, 480));
        assert!(thumbnail.jpeg.starts_with(&[0xff, 0xd8]));
        assert!(thumbnail.jpeg.len() <= TARGET_BYTES);
    }
}
