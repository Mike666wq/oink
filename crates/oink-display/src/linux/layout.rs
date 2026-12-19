//! Mutter uses nonnegative desktop coordinates. The shared native planner uses
//! the primary display as its origin, including for monitors above or to its left.
use crate::DisplayError;
use crate::arrangement::{ArrangementError, NativeConfiguration, NativeDisplay, NativeOrigin};
use oink_foundation::geom::Rect;
use oink_linux::display::Snapshot;

fn configuration(snapshot: &Snapshot) -> Result<NativeConfiguration, DisplayError> {
    let primary = snapshot
        .displays
        .iter()
        .find(|d| d.is_primary)
        .ok_or(ArrangementError::Invalid)?;
    let mut config = NativeConfiguration {
        displays: snapshot
            .displays
            .iter()
            .map(|d| NativeDisplay {
                key: d.key.clone(),
                bounds: Rect::new(
                    f64::from(d.x) - f64::from(primary.x),
                    f64::from(d.y) - f64::from(primary.y),
                    f64::from(d.width),
                    f64::from(d.height),
                ),
                primary: d.is_primary,
                mirror_of: d.mirror_of.clone(),
                mode: format!("{}:{}:{}", d.mode_id, d.scale, d.transform),
            })
            .collect(),
    };
    config.canonicalize();
    Ok(config)
}

pub fn read() -> Result<NativeConfiguration, DisplayError> {
    configuration(&Snapshot::read().map_err(DisplayError::Platform)?)
}

pub fn apply(expected: &NativeConfiguration, origins: &[NativeOrigin]) -> Result<NativeConfiguration, DisplayError> {
    let current = Snapshot::read().map_err(DisplayError::Platform)?;
    if &configuration(&current)? != expected {
        return Err(ArrangementError::Changed.into());
    }
    let next = expected.with_origins(origins)?;
    if next == *expected {
        return Ok(next);
    }
    let min_x = next
        .sources()
        .map(|d| d.bounds.x as i32)
        .min()
        .ok_or(ArrangementError::Invalid)?;
    let min_y = next
        .sources()
        .map(|d| d.bounds.y as i32)
        .min()
        .ok_or(ArrangementError::Invalid)?;
    let mut positions = std::collections::HashMap::new();
    for d in next.sources() {
        let x = (d.bounds.x as i32)
            .checked_sub(min_x)
            .ok_or(ArrangementError::Invalid)?;
        let y = (d.bounds.y as i32)
            .checked_sub(min_y)
            .ok_or(ArrangementError::Invalid)?;
        positions.insert(d.key.clone(), (x, y));
    }
    current.apply_origins(&positions).map_err(DisplayError::Platform)?;
    read()
}
