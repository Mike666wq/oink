//! Pango handles shaping and font fallback, including CJK device names. All
//! native objects stay local to the render call on the overlay worker.
use cairo::{Context, Format, ImageSurface};
use pango::{FontDescription, SCALE, Weight};
use pangocairo::functions::{create_layout, show_layout};

use super::{Mask, StrokeText, TextRaster};

#[derive(Debug)]
pub(super) struct SystemText(Weight);

impl SystemText {
    pub fn new() -> Option<Self> {
        Some(Self(Weight::Normal))
    }

    pub fn medium() -> Option<Self> {
        Some(Self(Weight::Medium))
    }

    pub fn toast() -> Option<Self> {
        Self::new()
    }

    fn mask(&self, text: &str, cap: f64, bold: bool) -> Option<Mask> {
        let probe = ImageSurface::create(Format::A8, 1, 1).ok()?;
        let layout = create_layout(&Context::new(&probe).ok()?);
        let mut font = FontDescription::from_string("Sans");
        font.set_weight(if bold { Weight::Semibold } else { self.0 });
        font.set_absolute_size(100.0 * f64::from(SCALE));
        layout.set_font_description(Some(&font));
        layout.set_text("H");
        let cap_ratio = f64::from(layout.pixel_extents().0.height().max(1)) / 100.0;
        font.set_absolute_size(cap / cap_ratio * f64::from(SCALE));
        layout.set_font_description(Some(&font));
        let cap_above = layout.baseline() / SCALE - layout.pixel_extents().0.y();
        layout.set_single_paragraph_mode(true);
        layout.set_text(&text.replace('\0', "�"));
        let (ink, logical) = layout.pixel_extents();
        let x = ink.x().min(0) - 1;
        let y = ink.y().min(0) - 1;
        let width = (ink.x() + ink.width()).max(logical.width()) - x + 1;
        let height = (ink.y() + ink.height()).max(logical.height()) - y + 1;
        if width.checked_mul(height)? > 16_000_000 {
            return None;
        }
        let mut surface = ImageSurface::create(Format::A8, width, height).ok()?;
        let cr = Context::new(&surface).ok()?;
        cr.move_to(f64::from(-x), f64::from(-y));
        cr.set_source_rgba(1., 1., 1., 1.);
        show_layout(&cr, &layout);
        drop(cr);
        let stride = surface.stride() as usize;
        let w = width as usize;
        let alpha = surface
            .data()
            .ok()?
            .chunks_exact(stride)
            .flat_map(|row| row[..w].iter().copied())
            .collect();
        Some(Mask {
            w,
            h: height as usize,
            alpha,
            cap_top: f64::from(layout.baseline() / SCALE - cap_above - y),
            left: f64::from(-x),
            advance: f64::from(logical.width()),
        })
    }
}

impl TextRaster for SystemText {
    fn line(&self, text: &str, cap: f64, bold: bool) -> Mask {
        self.mask(text, cap, bold)
            .unwrap_or_else(|| StrokeText.line(text, cap, bold))
    }
}
