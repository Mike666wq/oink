//! Layout preview uses the same input-transparent transport as the trail.
use crate::{
    diagnostics::Health,
    linux::{Image, Overlay},
};
use oink_foundation::Rect;
use std::sync::Arc;

pub(super) struct Backend(Overlay);

impl Backend {
    pub(super) fn new(health: Arc<Health>) -> Option<Self> {
        Overlay::new(health).map(Self)
    }

    pub(super) fn present(&mut self, frames: Vec<super::Frame>) {
        self.0.present(frames.into_iter().map(|f| Image {
            bounds: f.bounds,
            width: f.width,
            height: f.height,
            pixels: f.pixels,
        }));
    }

    pub(super) fn hide(&mut self) {
        self.0.hide();
    }

    pub(super) fn pump(&mut self) {
        self.0.pump();
    }
}

// Mutter's logical coordinates already include the monitor scale.
pub(super) fn annotation_unit(_screen: Rect) -> f64 {
    1.0
}
