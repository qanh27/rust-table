//! The database overview: a map of how the tables connect, and every
//! view, trigger, function and procedure with its text. Read only.
//!
//! - [`graph`]: nodes and edges from the catalog's objects and relations.
//! - [`layout`]: where everything goes, off the UI thread.
//! - [`objects`]: the Objects tab's list and code search.
//! - [`export`]: the map as Mermaid or DBML text.
//! - [`image`]: the map as SVG or PNG.
//!
//! This module holds the camera and the zoom levels the map draws at.

pub mod export;
pub mod graph;
pub mod image;
pub mod layout;
pub mod objects;

use graph::Graph;
use layout::{Layout, Rect};

/// What a card shows, from how far in the map is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Detail {
    /// The whole database: groups as blocks, bundled lines between them.
    Far,
    /// Names and every key.
    Middle,
    /// The keys in use, and each line labelled with its column.
    Near,
}

/// Below this scale the map draws groups; from `NEAR` up, key rows.
pub const MIDDLE: f32 = 0.22;
pub const NEAR: f32 = 0.6;
pub const MIN_SCALE: f32 = 0.02;
pub const MAX_SCALE: f32 = 2.0;

pub fn detail(scale: f32) -> Detail {
    if scale < MIDDLE {
        Detail::Far
    } else if scale < NEAR {
        Detail::Middle
    } else {
        Detail::Near
    }
}

/// Model space to screen space: `screen = model * scale + offset`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub scale: f32,
    pub offset: (f32, f32),
}

impl Default for Camera {
    fn default() -> Self {
        Camera {
            scale: 1.0,
            offset: (0.0, 0.0),
        }
    }
}

impl Camera {
    /// All of `size` in a `view` (width, height), with a margin.
    pub fn fit(size: (f32, f32), view: (f32, f32), margin: f32) -> Camera {
        let w = (view.0 - margin * 2.0).max(1.0);
        let h = (view.1 - margin * 2.0).max(1.0);
        let scale = (w / size.0.max(1.0))
            .min(h / size.1.max(1.0))
            .clamp(MIN_SCALE, 1.0);
        Camera {
            scale,
            offset: (
                (view.0 - size.0 * scale) / 2.0,
                (view.1 - size.1 * scale) / 2.0,
            ),
        }
    }

    /// `r` centred in `view` at `scale`.
    pub fn centre_on(r: &Rect, view: (f32, f32), scale: f32) -> Camera {
        let (cx, cy) = r.centre();
        Camera {
            scale,
            offset: (view.0 / 2.0 - cx * scale, view.1 / 2.0 - cy * scale),
        }
    }

    pub fn to_screen(&self, x: f32, y: f32) -> (f32, f32) {
        (
            x * self.scale + self.offset.0,
            y * self.scale + self.offset.1,
        )
    }

    pub fn to_model(&self, x: f32, y: f32) -> (f32, f32) {
        (
            (x - self.offset.0) / self.scale,
            (y - self.offset.1) / self.scale,
        )
    }

    /// The model rectangle a `view` shows.
    pub fn visible(&self, view: (f32, f32)) -> Rect {
        let (x0, y0) = self.to_model(0.0, 0.0);
        let (x1, y1) = self.to_model(view.0, view.1);
        Rect {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        }
    }

    /// Zoomed by `factor` about the screen point `at`, which stays put.
    pub fn zoom(&mut self, factor: f32, at: (f32, f32)) {
        let (mx, my) = self.to_model(at.0, at.1);
        self.scale = (self.scale * factor).clamp(MIN_SCALE, MAX_SCALE);
        self.offset = (at.0 - mx * self.scale, at.1 - my * self.scale);
    }

    pub fn pan(&mut self, dx: f32, dy: f32) {
        self.offset.0 += dx;
        self.offset.1 += dy;
    }
}

/// Where the map opens: the whole database fitted; at least middle zoom
/// (names) up to `names_up_to` tables, so a small database opens readable.
pub fn opening(layout: &Layout, view: (f32, f32), tables: usize, names_up_to: usize) -> Camera {
    let fitted = Camera::fit(layout.size, view, 24.0);
    if tables <= names_up_to && fitted.scale < MIDDLE {
        let all = Rect {
            x: 0.0,
            y: 0.0,
            w: layout.size.0,
            h: layout.size.1,
        };
        Camera::centre_on(&all, view, MIDDLE)
    } else {
        fitted
    }
}

/// Nodes whose name matches `query`, best first (prefix, then letters in
/// order), at most `limit`.
pub fn find(graph: &Graph, query: &str, limit: usize) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut ranked: Vec<(u8, usize)> = graph
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| crate::model::workspace::sidebar::rank(&n.label(), &q).map(|r| (r, i)))
        .collect();
    ranked.sort_unstable();
    ranked.truncate(limit);
    ranked.into_iter().map(|(_, i)| i).collect()
}

/// Names of the nodes and their keys, hashed (FNV-1a, stable across
/// builds): saved places are kept only while it matches.
pub fn fingerprint(graph: &Graph) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |s: &str| {
        for b in s.bytes().chain([0]) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for n in &graph.nodes {
        eat(&n.label());
        for k in &n.keys {
            eat(&k.name);
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::graph::tests::shop;
    use super::*;

    #[test]
    fn camera_round_trips_and_zooms_about_a_point() {
        let mut c = Camera::fit((2000.0, 1000.0), (1000.0, 600.0), 0.0);
        assert_eq!(c.scale, 0.5);
        assert_eq!(c.to_screen(0.0, 0.0), (0.0, 50.0));
        let (x, y) = c.to_model(300.0, 200.0);
        c.zoom(2.0, (300.0, 200.0));
        assert_eq!(c.scale, 1.0);
        let (sx, sy) = c.to_screen(x, y);
        assert!((sx - 300.0).abs() < 1e-3 && (sy - 200.0).abs() < 1e-3);
        c.zoom(100.0, (0.0, 0.0));
        assert_eq!(c.scale, MAX_SCALE);
        let v = Camera::default().visible((800.0, 600.0));
        assert_eq!((v.w, v.h), (800.0, 600.0));
        assert_eq!(detail(0.1), Detail::Far);
        assert_eq!(detail(0.3), Detail::Middle);
        assert_eq!(detail(1.0), Detail::Near);
    }

    #[test]
    fn find_ranks_prefixes_first() {
        let g = shop();
        let found: Vec<&str> = find(&g, "ord", 10)
            .into_iter()
            .map(|i| g.nodes[i].name.as_str())
            .collect();
        // Equal ranks keep the graph's order.
        assert_eq!(found[..3], ["order_lines", "orders", "order_totals"]);
        assert!(find(&g, " ", 10).is_empty());
        assert_ne!(fingerprint(&g), fingerprint(&graph::Graph::default()));
        assert_eq!(fingerprint(&g), fingerprint(&shop()));
    }
}
