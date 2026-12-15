//! Pane sizes the user drags (`DESIGN.md`, Layout → Resizing panes): the
//! object sidebar's width, the right panel's width and the SQL editor's
//! height. They belong to the window and are kept with the session.

use gpui_kit::component::resizable::HandleEdge;
use gpui_kit::component::{InteractiveElementExt as _, resize_handle};
use gpui_kit::{
    App, AppContext as _, Axis, Bounds, ClickEvent, Context, Empty, IntoElement, Pixels, Point,
    Render, Window,
};
use serde::{Deserialize, Serialize};

use crate::theme::metrics;

/// A pane whose edge drags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Sidebar,
    Right,
    Editor,
}

/// The drag's payload: which pane's edge is held. GPUI tells drags apart
/// by payload type, so one type serves every edge.
#[derive(Debug, Clone, Copy)]
pub struct PaneDrag(pub Pane);

impl Render for PaneDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// The sizes, in px.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Panes {
    pub sidebar: f32,
    pub right: f32,
    pub editor: f32,
}

impl Default for Panes {
    fn default() -> Self {
        Self {
            sidebar: metrics::SIDEBAR,
            right: metrics::RIGHT_PANEL,
            editor: metrics::EDITOR,
        }
    }
}

impl Panes {
    /// Within the limits, whatever a saved file held.
    pub fn clamped(self) -> Self {
        Self {
            sidebar: clamp(
                self.sidebar,
                metrics::SIDEBAR,
                metrics::SIDEBAR_MIN,
                metrics::SIDEBAR_MAX,
            ),
            right: clamp(
                self.right,
                metrics::RIGHT_PANEL,
                metrics::RIGHT_PANEL_MIN,
                metrics::RIGHT_PANEL_MAX,
            ),
            editor: clamp(self.editor, metrics::EDITOR, metrics::EDITOR_MIN, f32::MAX),
        }
    }

    /// Follows the pointer at `pointer` (x for a width, y for the editor),
    /// in the body that holds the panes (`body`: its left, top, right and
    /// bottom edges). The editor leaves the results their least height.
    /// Returns whether a size changed.
    pub fn drag(&mut self, pane: Pane, pointer: Point<Pixels>, body: Bounds<Pixels>) -> bool {
        let before = *self;
        match pane {
            Pane::Sidebar => {
                self.sidebar = f32::from(pointer.x - body.left())
                    .clamp(metrics::SIDEBAR_MIN, metrics::SIDEBAR_MAX);
            }
            Pane::Right => {
                self.right = f32::from(body.right() - pointer.x)
                    .clamp(metrics::RIGHT_PANEL_MIN, metrics::RIGHT_PANEL_MAX);
            }
            Pane::Editor => {
                let max =
                    (f32::from(body.size.height) - metrics::RESULTS_MIN).max(metrics::EDITOR_MIN);
                self.editor = f32::from(pointer.y - body.top()).clamp(metrics::EDITOR_MIN, max);
            }
        }
        *self != before
    }

    /// Double-click on an edge: the pane's default size.
    pub fn reset(&mut self, pane: Pane) {
        let d = Self::default();
        match pane {
            Pane::Sidebar => self.sidebar = d.sidebar,
            Pane::Right => self.right = d.right,
            Pane::Editor => self.editor = d.editor,
        }
    }
}

/// A saved size outside the limits (or not a number) takes the default.
fn clamp(v: f32, default: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() {
        v.clamp(min, max)
    } else {
        default
    }
}

/// A pane's draggable edge, hugging `edge` of the pane's box (which must be
/// `relative`). `on_reset` runs on a double-click.
pub fn edge(
    pane: Pane,
    edge: HandleEdge,
    on_reset: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (id, axis) = match pane {
        Pane::Sidebar => ("sidebar-edge", Axis::Horizontal),
        Pane::Right => ("right-panel-edge", Axis::Horizontal),
        Pane::Editor => ("sql-editor-edge", Axis::Vertical),
    };
    resize_handle::<PaneDrag, PaneDrag>(id, axis)
        .inside(edge)
        .on_double_click(on_reset)
        .on_drag(PaneDrag(pane), |drag, _, _, cx| cx.new(|_| *drag))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{point, px, size};

    fn body() -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(100.)), size(px(1200.), px(700.)))
    }

    #[test]
    fn drags_follow_the_pointer_within_limits() {
        let mut p = Panes::default();
        assert!(p.drag(Pane::Sidebar, point(px(300.), px(0.)), body()));
        assert_eq!(p.sidebar, 300.);
        p.drag(Pane::Sidebar, point(px(20.), px(0.)), body());
        assert_eq!(p.sidebar, metrics::SIDEBAR_MIN);
        p.drag(Pane::Sidebar, point(px(1100.), px(0.)), body());
        assert_eq!(p.sidebar, metrics::SIDEBAR_MAX);

        p.drag(Pane::Right, point(px(800.), px(0.)), body());
        assert_eq!(p.right, 400.);
        p.drag(Pane::Right, point(px(1190.), px(0.)), body());
        assert_eq!(p.right, metrics::RIGHT_PANEL_MIN);
        p.drag(Pane::Right, point(px(10.), px(0.)), body());
        assert_eq!(p.right, metrics::RIGHT_PANEL_MAX);

        // From the body's top, and the results keep 120px of 700.
        p.drag(Pane::Editor, point(px(0.), px(350.)), body());
        assert_eq!(p.editor, 250.);
        p.drag(Pane::Editor, point(px(0.), px(110.)), body());
        assert_eq!(p.editor, metrics::EDITOR_MIN);
        p.drag(Pane::Editor, point(px(0.), px(790.)), body());
        assert_eq!(p.editor, 700. - metrics::RESULTS_MIN);
        assert!(!p.drag(Pane::Editor, point(px(0.), px(790.)), body()));
    }

    #[test]
    fn reset_restores_one_pane() {
        let mut p = Panes {
            sidebar: 400.,
            right: 500.,
            editor: 150.,
        };
        p.reset(Pane::Right);
        assert_eq!(
            p,
            Panes {
                sidebar: 400.,
                right: metrics::RIGHT_PANEL,
                editor: 150.
            }
        );
    }

    #[test]
    fn saved_sizes_are_clamped_and_missing_ones_default() {
        let p: Panes =
            serde_json::from_str(r#"{"sidebar": 9999, "right": -5}"#).unwrap_or_default();
        assert_eq!(
            p.clamped(),
            Panes {
                sidebar: metrics::SIDEBAR_MAX,
                right: metrics::RIGHT_PANEL_MIN,
                editor: metrics::EDITOR
            }
        );
        let nan = Panes {
            sidebar: f32::NAN,
            ..Panes::default()
        };
        assert_eq!(nan.clamped().sidebar, metrics::SIDEBAR);
    }
}
