//! STEP 9: persisted main-window size/position — plain `f32` fields (not `gpui::Bounds<Pixels>`
//! directly) so this stays a simple serializable value with no `gpui` round-trip concerns, same
//! rationale as `KeyCombo` reusing `gpui::Modifiers` directly being the *exception*, not the rule, for
//! this codebase's settings fields.

use gpui::{Bounds, Pixels, Point, Size, px};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl WindowGeometry {
    /// `bounds` should be the *restore* rect (`WindowBounds::get_bounds()`) — meaningful even if the
    /// window was maximized/fullscreen at the moment of capture (both variants carry the restore size,
    /// not the live one, per `gpui::WindowBounds`'s own doc). Only ever restored as `WindowBounds::
    /// Windowed` (see `ui/main_window.rs`) — deliberately not also remembering maximized/fullscreen state, out of
    /// scope for this STEP's "remember size/position" ask.
    pub fn from_bounds(bounds: Bounds<Pixels>) -> Self {
        Self { x: bounds.origin.x.into(), y: bounds.origin.y.into(), width: bounds.size.width.into(), height: bounds.size.height.into() }
    }

    pub fn to_bounds(self) -> Bounds<Pixels> {
        Bounds { origin: Point { x: px(self.x), y: px(self.y) }, size: Size { width: px(self.width), height: px(self.height) } }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn round_trips_through_gpui_bounds() {
        let bounds = Bounds { origin: point(px(12.0), px(34.0)), size: size(px(800.0), px(600.0)) };
        let geometry = WindowGeometry::from_bounds(bounds);
        assert_eq!(geometry, WindowGeometry { x: 12.0, y: 34.0, width: 800.0, height: 600.0 });
        assert_eq!(geometry.to_bounds(), bounds);
    }

    #[test]
    fn a_geometry_round_trips_through_toml() {
        let geometry = WindowGeometry { x: 100.0, y: 200.0, width: 1024.0, height: 768.0 };
        let toml = toml::to_string(&geometry).unwrap();
        let parsed: WindowGeometry = toml::from_str(&toml).unwrap();
        assert_eq!(parsed, geometry);
    }
}
