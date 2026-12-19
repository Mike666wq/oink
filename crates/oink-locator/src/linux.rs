//! X11 / XWayland. Never map a window until the server has confirmed its empty
//! input region. No grabs, keyboard focus changes or changes to desktop settings.
use std::{error::Error, sync::Arc, time::Instant};

use oink_foundation::{Rect, display::DisplayInfo};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::{
    Event,
    shape::{self, ConnectionExt as _},
    xproto::*,
};
use x11rb::rust_connection::RustConnection;

use crate::{CellRect, diagnostics::Health};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub(crate) fn available() -> bool {
    // The renderer opens the connection lazily on its own worker.
    std::env::var_os("DISPLAY").is_some_and(|name| !name.is_empty())
}

pub(crate) struct Layer {
    pub surface: usize,
    pub rect: CellRect,
    pub pixels: Vec<u32>,
}

pub(crate) struct Backend {
    overlay: Overlay,
    displays: Vec<DisplayInfo>,
}

impl Backend {
    pub(crate) fn new(health: Arc<Health>) -> Option<Self> {
        Some(Self {
            overlay: Overlay::new(health)?,
            displays: vec![],
        })
    }

    pub(crate) fn set_displays(&mut self, displays: &[DisplayInfo]) {
        self.displays = displays.to_vec();
    }

    pub(crate) fn regions(&self, bounds: CellRect, cell: f64) -> Vec<(usize, CellRect)> {
        self.displays
            .iter()
            .enumerate()
            .filter_map(|(i, d)| {
                let r = bounds.intersect(&crate::effect::cells_of(d.bounds, cell));
                (!r.is_empty()).then_some((i, r))
            })
            .collect()
    }

    pub(crate) fn present(&mut self, cell: f64, layers: Vec<Layer>) {
        self.overlay.present(layers.into_iter().map(|layer| {
            let r = layer.rect;
            let screen = self.displays[layer.surface].bounds;
            let x = (r.x as f64 * cell).round().max(screen.x);
            let y = (r.y as f64 * cell).round().max(screen.y);
            let right = ((r.x as f64 + f64::from(r.w)) * cell).round().min(screen.right());
            let bottom = ((r.y as f64 + f64::from(r.h)) * cell).round().min(screen.bottom());
            Image {
                bounds: Rect::new(x, y, right - x, bottom - y),
                width: r.w as usize,
                height: r.h as usize,
                pixels: layer.pixels,
            }
        }));
    }

    pub(crate) fn hide(&mut self) {
        self.overlay.hide();
    }

    pub(crate) fn wait_frame(&mut self, start: Instant) {
        self.overlay.pump();
        std::thread::sleep(crate::DEFAULT_FRAME.saturating_sub(start.elapsed()));
    }
}

pub(crate) struct Image {
    pub bounds: Rect,
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

impl Image {
    // Mutter supplies logical desktop coordinates. XWayland in its normal mode
    // expects those same coordinates, even when the raster has device pixels.
    fn resize(self, w: usize, h: usize) -> Result<Vec<u32>> {
        let Self {
            width, height, pixels, ..
        } = self;
        if width == 0 || height == 0 || width.checked_mul(height) != Some(pixels.len()) || w * h > 32_000_000 {
            return Err("invalid overlay raster".into());
        }
        if (width, height) == (w, h) {
            return Ok(pixels);
        }
        let mut output = vec![0; w * h];
        if w % width == 0 && (w / width) * height == h {
            crate::upscale_bilinear(&pixels, width, height, w / width, &mut output, w);
        } else {
            for (y, row) in output.chunks_exact_mut(w).enumerate() {
                let start = (2 * y + 1) * height / (2 * h) * width;
                for (x, p) in row.iter_mut().enumerate() {
                    *p = pixels[start + (2 * x + 1) * width / (2 * w)];
                }
            }
        }
        Ok(output)
    }
}

struct Panel {
    window: Window,
    gc: Gcontext,
}

pub(crate) struct Overlay {
    conn: RustConnection,
    root: Window,
    visual: Visualid,
    cmap: Colormap,
    panels: Vec<Panel>,
    health: Arc<Health>,
}

impl Overlay {
    pub(crate) fn new(health: Arc<Health>) -> Option<Self> {
        Self::connect(health)
            .map_err(|error| tracing::warn!(%error, "Linux overlay unavailable"))
            .ok()
    }

    fn connect(health: Arc<Health>) -> Result<Self> {
        let (conn, index) = x11rb::connect(None)?;
        let screen = &conn.setup().roots[index];
        let root = screen.root;
        let visual = screen
            .allowed_depths
            .iter()
            .filter(|d| d.depth == 32)
            .flat_map(|d| &d.visuals)
            .find(|v| {
                v.class == VisualClass::TRUE_COLOR
                    && (v.red_mask, v.green_mask, v.blue_mask) == (0xff0000, 0xff00, 0xff)
            })
            .ok_or("no ARGB visual")?
            .visual_id;
        let version = conn.shape_query_version()?.reply()?;
        if (version.major_version, version.minor_version) < (1, 1) {
            return Err("SHAPE input regions unavailable".into());
        }
        let selection = conn
            .intern_atom(true, format!("_NET_WM_CM_S{index}").as_bytes())?
            .reply()?
            .atom;
        if std::env::var_os("WAYLAND_DISPLAY").is_none()
            && (selection == 0 || conn.get_selection_owner(selection)?.reply()?.owner == 0)
        {
            return Err("no compositing manager".into());
        }
        let cmap = conn.generate_id()?;
        conn.create_colormap(ColormapAlloc::NONE, cmap, root, visual)?.check()?;
        Ok(Self {
            conn,
            root,
            visual,
            cmap,
            panels: vec![],
            health,
        })
    }

    fn create(&self, x: i16, y: i16, w: u16, h: u16) -> Result<Panel> {
        let c = &self.conn;
        let window = c.generate_id()?;
        let gc = c.generate_id()?;
        let attrs = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(0)
            .border_pixel(0)
            .colormap(self.cmap);
        c.create_window(
            32,
            window,
            self.root,
            x,
            y,
            w,
            h,
            0,
            WindowClass::INPUT_OUTPUT,
            self.visual,
            &attrs,
        )?
        .check()?;
        c.shape_rectangles(
            shape::SO::SET,
            shape::SK::INPUT,
            ClipOrdering::UNSORTED,
            window,
            0,
            0,
            &[],
        )?
        .check()?;
        c.create_gc(gc, window, &CreateGCAux::new())?.check()?;
        Ok(Panel { window, gc })
    }

    fn draw(&mut self, images: impl Iterator<Item = Image>) -> Result<()> {
        let c = &self.conn;
        let mut count = 0;
        for image in images {
            let b = image.bounds;
            let (x, y) = (b.x.round() as i16, b.y.round() as i16);
            let (w, h) = (b.w.round() as u16, b.h.round() as u16);
            if w == 0 || h == 0 || w > i16::MAX as u16 || h > i16::MAX as u16 {
                continue;
            }
            let mut pixels = image.resize(w.into(), h.into())?;
            if (c.setup().image_byte_order == ImageOrder::LSB_FIRST) != cfg!(target_endian = "little") {
                for p in &mut pixels {
                    *p = p.swap_bytes();
                }
            }
            let new = count == self.panels.len();
            if new {
                let panel = self.create(x, y, w, h)?;
                self.panels.push(panel);
            }
            let Panel { window, gc } = self.panels[count];
            count += 1;
            // A background pixmap survives Expose while the projection is parked.
            let pixmap = c.generate_id()?;
            c.create_pixmap(32, pixmap, window, w, h)?;
            let stride = usize::from(w) * 4;
            let rows = (c.maximum_request_bytes() - 32) / stride;
            if rows == 0 {
                return Err("overlay exceeds X11 maximum request size".into());
            }
            for (i, data) in bytemuck::cast_slice(&pixels).chunks(rows * stride).enumerate() {
                c.put_image(
                    ImageFormat::Z_PIXMAP,
                    pixmap,
                    gc,
                    w,
                    (data.len() / stride) as u16,
                    0,
                    (i * rows) as i16,
                    0,
                    32,
                    data,
                )?;
            }
            c.change_window_attributes(window, &ChangeWindowAttributesAux::new().background_pixmap(pixmap))?;
            c.free_pixmap(pixmap)?;
            if new {
                c.map_window(window)?;
            } else {
                c.configure_window(
                    window,
                    &ConfigureWindowAux::new()
                        .x(i32::from(x))
                        .y(i32::from(y))
                        .width(u32::from(w))
                        .height(u32::from(h))
                        .stack_mode(StackMode::ABOVE),
                )?;
            }
            c.clear_area(false, window, 0, 0, 0, 0)?;
        }
        for p in self.panels.drain(count..) {
            c.destroy_window(p.window)?;
            c.free_gc(p.gc)?;
        }
        c.flush()?;
        Ok(())
    }

    pub(crate) fn present(&mut self, images: impl Iterator<Item = Image>) {
        match self.draw(images) {
            Ok(()) => self.health.applied(),
            Err(error) => {
                self.health.failed();
                tracing::warn!(%error, "overlay presentation failed");
                self.hide();
            }
        }
    }

    pub(crate) fn hide(&mut self) {
        if let Err(error) = self.draw(std::iter::empty()) {
            tracing::warn!(%error, "overlay cleanup failed");
        }
    }

    pub(crate) fn pump(&mut self) {
        while let Ok(Some(event)) = self.conn.poll_for_event() {
            if let Event::Error(error) = event {
                tracing::warn!(?error, "X11 overlay error");
                self.health.failed();
                self.hide();
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_raster_maps_to_logical_coordinates() {
        let image = Image {
            bounds: Rect::new(-2., 0., 2., 1.),
            width: 4,
            height: 2,
            pixels: vec![1, 1, 2, 2, 1, 1, 2, 2],
        };
        assert_eq!(image.resize(2, 1).unwrap(), vec![1, 2]);
    }

    #[test]
    fn malformed_raster_is_rejected_before_window_creation() {
        let image = Image {
            bounds: Rect::default(),
            width: 4,
            height: 2,
            pixels: vec![0; 4],
        };
        assert!(image.resize(4, 2).is_err());
    }
}
