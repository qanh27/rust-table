//! The map as a picture: every card at the nearest detail (name, row
//! count, keys in use), the group frames and the lines, as SVG; PNG is
//! that SVG drawn by resvg with the app's own fonts.

use std::fmt::Write as _;

use super::graph::{EdgeKind, Graph, NodeKind};
use super::layout::{Layout, Rect, Sizes};
use crate::shell::fonts;
use crate::shell::theme::Palette;

/// Room around the map.
const MARGIN: f32 = 24.;
/// Type sizes, as the map draws them at full size.
const NAME: f32 = 13.;
const KEY: f32 = 11.;
const SMALL: f32 = 10.;
/// A PNG is drawn at twice the map's size, less for a map that would pass
/// this many pixels.
const PNG_PIXELS: f32 = 64_000_000.;

fn hex(c: u32) -> String {
    format!("#{c:06X}")
}

/// `s` safe inside SVG text and attributes.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// `s` cut with "…" to about `width` at type `size` (an average glyph is
/// a little over half the size wide in the UI face).
fn fit(s: &str, width: f32, size: f32) -> String {
    let most = (width / (size * 0.55)).max(1.) as usize;
    if s.chars().count() <= most {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(most.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

fn text(out: &mut String, x: f32, y: f32, size: f32, ink: u32, bold: bool, s: &str) {
    let _ = write!(
        out,
        r#"<text x="{x:.1}" y="{y:.1}" font-size="{size}" fill="{}"{}>{}</text>"#,
        hex(ink),
        if bold { r#" font-weight="700""# } else { "" },
        escape(s)
    );
}

fn frame(out: &mut String, r: &Rect, fill: Option<u32>, stroke: u32, dash: bool) {
    let _ = write!(
        out,
        r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="4" fill="{}" stroke="{}"{}/>"#,
        r.x,
        r.y,
        r.w,
        r.h,
        fill.map_or("none".to_string(), hex),
        hex(stroke),
        if dash {
            r#" stroke-dasharray="6 3""#
        } else {
            ""
        }
    );
}

/// The whole map as SVG, in `p`'s colours.
pub fn svg(graph: &Graph, layout: &Layout, sizes: &Sizes, p: &Palette) -> String {
    let (w, h) = (layout.size.0 + 2. * MARGIN, layout.size.1 + 2. * MARGIN);
    let mut out = String::new();
    let _ = write!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w:.0}" height="{h:.0}" viewBox="0 0 {w:.0} {h:.0}" font-family="{}">"#,
        fonts::UI
    );
    let _ = write!(
        out,
        r#"<rect width="100%" height="100%" fill="{}"/><g transform="translate({MARGIN} {MARGIN})">"#,
        hex(p.ground)
    );
    for a in &layout.areas {
        frame(&mut out, &a.rect, None, p.rule, false);
        text(
            &mut out,
            a.rect.x + 6.,
            a.rect.y + 14.,
            KEY,
            p.muted,
            true,
            &a.schema,
        );
    }
    for g in &layout.groups {
        if g.collapsed {
            frame(&mut out, &g.rect, Some(p.raised), p.rule, false);
        } else {
            frame(&mut out, &g.rect, None, p.hair, false);
        }
        let name = fit(&g.name, g.rect.w - 8., KEY);
        text(
            &mut out,
            g.rect.x + 4.,
            g.rect.y + 13.,
            KEY,
            p.muted,
            true,
            &name,
        );
    }
    for line in &layout.lines {
        let e = &graph.edges[line.edge];
        let (ink, dash) = match e.kind {
            EdgeKind::View => (p.teal, Some("8 4")),
            EdgeKind::Inferred => (p.faint, Some("4 2")),
            EdgeKind::Foreign if e.cascades() => (p.warn, None),
            EdgeKind::Foreign => (p.line, None),
        };
        let points: Vec<String> = line
            .points
            .iter()
            .map(|(x, y)| format!("{x:.1},{y:.1}"))
            .collect();
        let _ = write!(
            out,
            r#"<polyline points="{}" fill="none" stroke="{}" stroke-width="1"{}/>"#,
            points.join(" "),
            hex(ink),
            dash.map_or(String::new(), |d| format!(r#" stroke-dasharray="{d}""#))
        );
    }
    for (i, c) in layout.cards.iter().enumerate() {
        if !c.shown {
            continue;
        }
        let n = &graph.nodes[i];
        let r = &c.rect;
        let view = n.kind == NodeKind::View;
        frame(
            &mut out,
            r,
            Some(p.panel),
            if view { p.teal } else { p.rule },
            view,
        );
        let ink = if n.rows == Some(0) { p.faint } else { p.ink };
        let rows = n.rows.map(crate::model::text::thousands);
        let room = r.w
            - 8.
            - rows
                .as_ref()
                .map_or(0., |t| t.len() as f32 * SMALL * 0.6 + 6.);
        let base = r.y + (sizes.header + NAME * 0.8) / 2.;
        text(
            &mut out,
            r.x + 4.,
            base,
            NAME,
            ink,
            true,
            &fit(&n.name, room, NAME),
        );
        if let Some(rows) = rows {
            let _ = write!(
                out,
                r#"<text x="{:.1}" y="{base:.1}" font-size="{SMALL}" fill="{}" text-anchor="end">{rows}</text>"#,
                r.x + r.w - 4.,
                hex(p.faint)
            );
        }
        let _ = write!(
            out,
            r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="1" fill="{}"/>"#,
            r.x,
            r.y + sizes.header,
            r.w,
            hex(p.hair)
        );
        let more = n.keys.len().saturating_sub(c.key_rows.saturating_sub(1));
        for (k, key) in n.keys.iter().take(c.key_rows).enumerate() {
            let y = r.y + sizes.header + sizes.row * k as f32 + (sizes.row + KEY * 0.8) / 2.;
            if k + 1 == c.key_rows && n.keys.len() > c.key_rows {
                text(
                    &mut out,
                    r.x + 6.,
                    y,
                    KEY,
                    p.faint,
                    false,
                    &format!("+{more} more"),
                );
                break;
            }
            let mark = match (key.primary, key.foreign) {
                (true, true) => "PK FK",
                (true, false) => "PK",
                (false, true) => "FK",
                _ => "",
            };
            let unindexed = key.foreign
                && graph.edges.iter().any(|e| {
                    e.from == i
                        && e.kind == EdgeKind::Foreign
                        && !e.indexed
                        && e.columns.first() == Some(&key.name)
                });
            let mark_ink = if unindexed { p.warn } else { p.faint };
            text(&mut out, r.x + 6., y, KEY * 0.85, mark_ink, true, mark);
            let name = fit(&key.name, r.w - 50., KEY);
            text(&mut out, r.x + 46., y, KEY, ink, false, &name);
        }
    }
    out.push_str("</g></svg>");
    out
}

/// `svg` drawn as a PNG, at twice its size where that stays a sensible
/// number of pixels.
pub fn png(svg: &str) -> anyhow::Result<Vec<u8>> {
    use resvg::{tiny_skia, usvg};
    let mut options = usvg::Options::default();
    for face in fonts::faces() {
        options.fontdb_mut().load_font_data(face.to_vec());
    }
    let tree = usvg::Tree::from_str(svg, &options)?;
    let size = tree.size();
    let area = size.width() * size.height();
    let scale = (PNG_PIXELS / area).sqrt().min(2.);
    let (w, h) = (
        (size.width() * scale).ceil() as u32,
        (size.height() * scale).ceil() as u32,
    );
    let mut pixmap = tiny_skia::Pixmap::new(w, h)
        .ok_or_else(|| anyhow::anyhow!("a {w}×{h} picture can't be made"))?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    Ok(pixmap.encode_png()?)
}

#[cfg(test)]
mod tests {
    use super::super::graph::tests::shop;
    use super::super::layout::{Options, layout};
    use super::*;
    use crate::shell::theme::FILM;

    fn sizes() -> Sizes {
        Sizes {
            card_w: 180.,
            header: 24.,
            row: 18.,
            max_keys: 6,
            gap_x: 60.,
            gap_y: 24.,
            pad: 12.,
            title: 18.,
            column: 8,
        }
    }

    #[test]
    fn the_map_draws_every_card_and_line() {
        let g = shop();
        let l = layout(&g, &sizes(), &Options::default());
        let svg = svg(&g, &l, &sizes(), &FILM);
        assert!(svg.starts_with("<svg") && svg.ends_with("</svg>"));
        for name in [
            "customers",
            "order_lines",
            "products",
            "order_totals",
            "customer_id",
        ] {
            assert!(svg.contains(&format!(">{name}<")), "{name}");
        }
        assert_eq!(svg.matches("<polyline").count(), l.lines.len());
        // Cascades are drawn in warn, the view's reads dashed in teal.
        assert!(svg.contains(&format!(r#"stroke="{}""#, hex(FILM.warn))));
        assert!(svg.contains(&format!(
            r#"stroke="{}" stroke-width="1" stroke-dasharray"#,
            hex(FILM.teal)
        )));
        assert_eq!(escape(r#"a & <b> "c""#), "a &amp; &lt;b&gt; &quot;c&quot;");
        let png = png(&svg).unwrap();
        assert_eq!(&png[1..4], b"PNG");
    }

    #[test]
    fn names_are_cut_to_their_card() {
        assert_eq!(fit("short", 100., 10.), "short");
        let cut = fit(&"x".repeat(40), 55., 10.);
        assert_eq!(cut.chars().count(), 10);
        assert!(cut.ends_with('…'));
    }
}
