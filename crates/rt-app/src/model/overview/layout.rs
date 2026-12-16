//! Where every card, group and line of the overview's map goes. Pure and
//! deterministic: the same graph (whose nodes come sorted by name) always
//! gives the same picture, and nothing is random. Linear in tables plus
//! keys per pass, so it runs off the UI thread in well under 200 ms at
//! 5,000 tables.
//!
//! - Islands: tables joined by keys, each laid out on its own; an island
//!   over `split_over` tables is split into communities by label
//!   propagation.
//! - Hubs: a table more than `hub_over` others point at gets a group of
//!   its own; the lines to it are stubs, drawn in full on selection.
//! - Unlinked tables: one block at the end, a grid by name.
//! - Postgres schemas: an outer area each when there is more than one.
//! - In a group, referenced tables go left of the tables referencing them
//!   (rank by longest path, cycles broken where they close), rows ordered
//!   by barycentre sweeps; groups are shelf-packed, biggest first.

use std::collections::HashMap;

use super::graph::{EdgeKind, Graph};

/// Model-space sizes, given by the view from the theme's metrics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sizes {
    pub card_w: f32,
    /// A card's name row.
    pub header: f32,
    /// One key row.
    pub row: f32,
    /// At most this many key rows; more show as one "+N more" row.
    pub max_keys: usize,
    pub gap_x: f32,
    pub gap_y: f32,
    /// Inside a group's frame, and its title's height.
    pub pad: f32,
    pub title: f32,
    /// At most this many cards in one column of a layer.
    pub column: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    pub hub_over: usize,
    pub split_over: usize,
    pub collapse_unlinked_over: usize,
    pub hide_unlinked: bool,
    /// The unlinked block's tables shown although there are many.
    pub unlinked_open: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            hub_over: 25,
            split_over: 150,
            collapse_unlinked_over: 40,
            hide_unlinked: false,
            unlinked_open: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x <= self.right() && y >= self.y && y <= self.bottom()
    }

    pub fn intersects(&self, o: &Rect) -> bool {
        self.x <= o.right() && o.x <= self.right() && self.y <= o.bottom() && o.y <= self.bottom()
    }

    pub fn union(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Rect {
            x,
            y,
            w: self.right().max(o.right()) - x,
            h: self.bottom().max(o.bottom()) - y,
        }
    }

    pub fn centre(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Card {
    pub rect: Rect,
    pub group: usize,
    pub hub: bool,
    /// Drawn: false for a hidden unlinked table or one in a collapsed
    /// block.
    pub shown: bool,
    /// Key rows drawn, the rest as "+N more".
    pub key_rows: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    Island,
    Hubs,
    /// Tables linked only to hubs, as a grid.
    HubOnly,
    Unlinked,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub name: String,
    pub kind: GroupKind,
    pub rect: Rect,
    pub members: Vec<usize>,
    pub schema: Option<String>,
    /// The unlinked block with its tables not drawn.
    pub collapsed: bool,
}

/// A schema's area (only when there is more than one schema).
#[derive(Debug, Clone, PartialEq)]
pub struct Area {
    pub schema: String,
    pub rect: Rect,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub edge: usize,
    /// Axis-aligned segments' corners, from the referencing end.
    pub points: Vec<(f32, f32)>,
    /// To a hub: a short stub ending in a chip naming it.
    pub stub: bool,
}

/// The edges between two groups, drawn as one line when zoomed out.
#[derive(Debug, Clone, PartialEq)]
pub struct Bundle {
    pub a: usize,
    pub b: usize,
    pub keys: usize,
    pub views: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Layout {
    pub cards: Vec<Card>,
    pub groups: Vec<Group>,
    pub areas: Vec<Area>,
    pub lines: Vec<Line>,
    pub bundles: Vec<Bundle>,
    pub size: (f32, f32),
    pub index: GridIndex,
}

impl Layout {
    /// The card at a model point, if any.
    pub fn card_at(&self, x: f32, y: f32) -> Option<usize> {
        let probe = Rect {
            x,
            y,
            w: 0.0,
            h: 0.0,
        };
        self.index
            .cards(&probe)
            .into_iter()
            .find(|&c| self.cards[c].shown && self.cards[c].rect.contains(x, y))
    }

    /// The group whose frame holds the point.
    pub fn group_at(&self, x: f32, y: f32) -> Option<usize> {
        self.groups.iter().position(|g| g.rect.contains(x, y))
    }

    /// Moves card `i` to `(x, y)` (a drag) and routes its lines again.
    pub fn move_card(&mut self, graph: &Graph, i: usize, x: f32, y: f32, sizes: &Sizes) {
        self.cards[i].rect.x = x;
        self.cards[i].rect.y = y;
        self.finish(graph, sizes);
    }

    /// Places the cards named in `saved` where they were, and new cards
    /// (not saved) next to a saved neighbour; then routes and indexes again.
    pub fn apply_saved(
        &mut self,
        graph: &Graph,
        saved: &HashMap<String, (f32, f32)>,
        sizes: &Sizes,
    ) {
        if saved.is_empty() {
            return;
        }
        let mut placed = vec![false; self.cards.len()];
        let mut bottom = 0f32;
        for (i, n) in graph.nodes.iter().enumerate() {
            if let Some(&(x, y)) = saved.get(&n.label()) {
                self.cards[i].rect.x = x;
                self.cards[i].rect.y = y;
                placed[i] = true;
                bottom = bottom.max(self.cards[i].rect.bottom());
            }
        }
        // New tables: right of a placed neighbour, else below everything.
        let mut below = 0f32;
        let saved_here = placed.clone();
        for i in 0..self.cards.len() {
            if placed[i] {
                continue;
            }
            // Beside a saved neighbour first, else one placed just now.
            let neighbours: Vec<usize> = graph
                .edges_of(i)
                .map(|(_, e)| if e.from == i { e.to } else { e.from })
                .collect();
            let neighbour = neighbours
                .iter()
                .copied()
                .find(|&m| saved_here[m])
                .or_else(|| neighbours.iter().copied().find(|&m| placed[m]));
            let (x, y) = match neighbour {
                Some(m) => (
                    self.cards[m].rect.right() + sizes.gap_x,
                    self.cards[m].rect.y,
                ),
                None => {
                    below += sizes.card_w + sizes.gap_x;
                    (
                        below - sizes.card_w - sizes.gap_x,
                        bottom + sizes.gap_y * 2.0,
                    )
                }
            };
            self.cards[i].rect.x = x;
            self.cards[i].rect.y = y;
            placed[i] = true;
        }
        self.finish(graph, sizes);
    }

    /// Each card's place, by label, to save.
    pub fn places(&self, graph: &Graph) -> Vec<(String, (f32, f32))> {
        graph
            .nodes
            .iter()
            .zip(&self.cards)
            .map(|(n, c)| (n.label(), (c.rect.x, c.rect.y)))
            .collect()
    }

    /// Groups' frames from their cards, lines, bundles, size and index.
    fn finish(&mut self, graph: &Graph, sizes: &Sizes) {
        for g in &mut self.groups {
            let shown: Vec<Rect> = g
                .members
                .iter()
                .filter(|&&m| self.cards[m].shown)
                .map(|&m| self.cards[m].rect)
                .collect();
            if let Some(first) = shown.first() {
                let inner = shown.iter().fold(*first, |a, r| a.union(r));
                g.rect = Rect {
                    x: inner.x - sizes.pad,
                    y: inner.y - sizes.pad - sizes.title,
                    w: inner.w + sizes.pad * 2.0,
                    h: inner.h + sizes.pad * 2.0 + sizes.title,
                };
            }
        }
        self.lines = route(graph, &self.cards, sizes);
        self.bundles = bundles(graph, &self.cards);
        let mut size = (0f32, 0f32);
        for r in self
            .groups
            .iter()
            .map(|g| g.rect)
            .chain(self.areas.iter().map(|a| a.rect))
        {
            size = (size.0.max(r.right()), size.1.max(r.bottom()));
        }
        self.size = size;
        self.index = GridIndex::build(&self.cards, &self.lines);
    }
}

/// Lays out `graph`.
pub fn layout(graph: &Graph, sizes: &Sizes, options: &Options) -> Layout {
    let n = graph.nodes.len();
    let in_degree = graph.in_degrees();
    let hub: Vec<bool> = in_degree.iter().map(|&d| d > options.hub_over).collect();
    let linked: Vec<bool> = {
        let mut l = vec![false; n];
        for e in &graph.edges {
            if e.from != e.to {
                l[e.from] = true;
                l[e.to] = true;
            }
        }
        l
    };
    // Islands, over the edges not to hubs.
    let mut sets = UnionFind::new(n);
    for e in &graph.edges {
        if !hub[e.from] && !hub[e.to] {
            sets.join(e.from, e.to);
        }
    }
    let mut islands: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut hubs = Vec::new();
    let mut unlinked = Vec::new();
    for i in 0..n {
        if hub[i] {
            hubs.push(i);
        } else if !linked[i] {
            unlinked.push(i);
        } else {
            islands.entry(sets.find(i)).or_default().push(i);
        }
    }
    let mut islands: Vec<Vec<usize>> = islands.into_values().collect();
    islands.sort_by(|a, b| b.len().cmp(&a.len()).then(a[0].cmp(&b[0])));
    // A table linked only to hubs is an island of one: they share a grid.
    let (singles, islands): (Vec<Vec<usize>>, Vec<Vec<usize>>) =
        islands.into_iter().partition(|i| i.len() == 1);
    let mut hub_only: Vec<usize> = singles.into_iter().flatten().collect();
    hub_only.sort_unstable();

    let mut groups: Vec<Group> = Vec::new();
    let schema_of = |members: &[usize]| graph.nodes[members[0]].schema.clone();
    if !hubs.is_empty() {
        groups.push(Group {
            name: "Shared tables".into(),
            kind: GroupKind::Hubs,
            rect: Rect::default(),
            schema: schema_of(&hubs),
            members: hubs,
            collapsed: false,
        });
    }
    for island in islands {
        let parts = if island.len() > options.split_over {
            communities(graph, &island, &hub, options.split_over)
        } else {
            vec![island]
        };
        for members in parts {
            let name = group_name(graph, &members, &in_degree);
            groups.push(Group {
                name,
                kind: GroupKind::Island,
                rect: Rect::default(),
                schema: schema_of(&members),
                members,
                collapsed: false,
            });
        }
    }
    if !hub_only.is_empty() {
        groups.push(Group {
            name: format!("{} linked to shared tables", hub_only.len()),
            kind: GroupKind::HubOnly,
            rect: Rect::default(),
            schema: schema_of(&hub_only),
            members: hub_only,
            collapsed: false,
        });
    }
    // A group per schema's unlinked tables.
    let mut by_schema: Vec<(Option<String>, Vec<usize>)> = Vec::new();
    for i in unlinked {
        let s = graph.nodes[i].schema.clone();
        match by_schema.iter_mut().find(|(x, _)| *x == s) {
            Some((_, v)) => v.push(i),
            None => by_schema.push((s, vec![i])),
        }
    }
    for (schema, members) in by_schema {
        let collapsed = options.hide_unlinked
            || (members.len() > options.collapse_unlinked_over && !options.unlinked_open);
        groups.push(Group {
            name: format!("{} unlinked", members.len()),
            kind: GroupKind::Unlinked,
            rect: Rect::default(),
            schema,
            members,
            collapsed,
        });
    }

    let mut cards: Vec<Card> = (0..n)
        .map(|i| {
            // Past `max_keys`, the last row says how many more.
            let key_rows = graph.nodes[i].keys.len().min(sizes.max_keys + 1);
            Card {
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: sizes.card_w,
                    h: sizes.header + sizes.row * key_rows as f32,
                },
                group: 0,
                hub: hub[i],
                shown: true,
                key_rows,
            }
        })
        .collect();
    // Each group laid out at the origin, then packed.
    let mut extents = Vec::with_capacity(groups.len());
    for (gi, g) in groups.iter_mut().enumerate() {
        for &m in &g.members {
            cards[m].group = gi;
        }
        let (w, h) = match g.kind {
            GroupKind::Unlinked | GroupKind::HubOnly => {
                grid(&mut cards, &g.members, sizes, g.collapsed)
            }
            _ => layered(graph, &mut cards, &g.members, &hub, sizes),
        };
        if g.collapsed {
            for &m in &g.members {
                cards[m].shown = false;
            }
        }
        extents.push((w + sizes.pad * 2.0, h + sizes.pad * 2.0 + sizes.title));
    }
    // Schemas: their groups packed in an area each, the areas packed.
    let mut schemas: Vec<Option<String>> = Vec::new();
    for g in &groups {
        if !schemas.contains(&g.schema) {
            schemas.push(g.schema.clone());
        }
    }
    let mut areas = Vec::new();
    let mut offsets = vec![(0f32, 0f32); groups.len()];
    if schemas.len() > 1 {
        let mut area_sizes = Vec::new();
        let mut members_of = Vec::new();
        for s in &schemas {
            let members: Vec<usize> = (0..groups.len())
                .filter(|&g| groups[g].schema == *s)
                .collect();
            let sizes_here: Vec<(f32, f32)> = members.iter().map(|&g| extents[g]).collect();
            let (places, w, h) = shelf(&sizes_here, sizes.gap_x * 2.0);
            for (k, &g) in members.iter().enumerate() {
                offsets[g] = places[k];
            }
            area_sizes.push((w + sizes.pad * 2.0, h + sizes.pad * 2.0 + sizes.title));
            members_of.push(members);
        }
        let (places, _, _) = shelf(&area_sizes, sizes.gap_x * 3.0);
        for (k, s) in schemas.iter().enumerate() {
            let (ax, ay) = places[k];
            areas.push(Area {
                schema: s.clone().unwrap_or_default(),
                rect: Rect {
                    x: ax,
                    y: ay,
                    w: area_sizes[k].0,
                    h: area_sizes[k].1,
                },
            });
            for &g in &members_of[k] {
                offsets[g].0 += ax + sizes.pad;
                offsets[g].1 += ay + sizes.pad + sizes.title;
            }
        }
    } else {
        let (places, _, _) = shelf(&extents, sizes.gap_x * 2.0);
        offsets = places;
    }
    for (gi, g) in groups.iter_mut().enumerate() {
        let (ox, oy) = offsets[gi];
        let (dx, dy) = (ox + sizes.pad, oy + sizes.pad + sizes.title);
        for &m in &g.members {
            cards[m].rect.x += dx;
            cards[m].rect.y += dy;
        }
        g.rect = Rect {
            x: ox,
            y: oy,
            w: extents[gi].0,
            h: extents[gi].1,
        };
    }
    let mut out = Layout {
        cards,
        groups,
        areas,
        ..Layout::default()
    };
    // Frames come from the cards, except a collapsed block's.
    let collapsed: Vec<(usize, Rect)> = out
        .groups
        .iter()
        .enumerate()
        .filter(|(_, g)| g.collapsed)
        .map(|(i, g)| (i, g.rect))
        .collect();
    out.finish(graph, sizes);
    for (i, r) in collapsed {
        out.groups[i].rect = r;
    }
    out
}

/// Cards of a layered group, at the origin: (width, height).
fn layered(
    graph: &Graph,
    cards: &mut [Card],
    members: &[usize],
    hub: &[bool],
    sizes: &Sizes,
) -> (f32, f32) {
    let local: HashMap<usize, usize> = members.iter().enumerate().map(|(k, &m)| (m, k)).collect();
    // Within the group: referencing → referenced (a view → its table).
    let mut out_edges = vec![Vec::new(); members.len()];
    let mut in_edges = vec![Vec::new(); members.len()];
    for e in &graph.edges {
        if hub[e.to] && !hub[e.from] {
            continue;
        }
        if let (Some(&a), Some(&b)) = (local.get(&e.from), local.get(&e.to))
            && a != b
        {
            out_edges[a].push(b);
            in_edges[b].push(a);
        }
    }
    // Rank: 0 for a table that references nothing here, else one more
    // than the highest it references; an edge closing a cycle is skipped.
    let rank = ranks(&out_edges);
    let layers_n = rank.iter().copied().max().unwrap_or(0) + 1;
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); layers_n];
    for (k, &r) in rank.iter().enumerate() {
        layers[r].push(k);
    }
    // Barycentre sweeps: by the mean position of neighbours in the layer
    // before (left to right), then after (right to left).
    let mut pos = vec![0f32; members.len()];
    let place = |layers: &Vec<Vec<usize>>, pos: &mut Vec<f32>| {
        for layer in layers {
            for (i, &k) in layer.iter().enumerate() {
                pos[k] = i as f32;
            }
        }
    };
    place(&layers, &mut pos);
    for sweep in 0..4 {
        let forward = sweep % 2 == 0;
        let order: Vec<usize> = if forward {
            (1..layers_n).collect()
        } else {
            (0..layers_n.saturating_sub(1)).rev().collect()
        };
        for l in order {
            let neighbours =
                |k: usize| -> &Vec<usize> { if forward { &out_edges[k] } else { &in_edges[k] } };
            let mut keyed: Vec<(f32, usize)> = layers[l]
                .iter()
                .map(|&k| {
                    let ns = neighbours(k);
                    let b = if ns.is_empty() {
                        pos[k]
                    } else {
                        ns.iter().map(|&m| pos[m]).sum::<f32>() / ns.len() as f32
                    };
                    (b, k)
                })
                .collect();
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            layers[l] = keyed.into_iter().map(|(_, k)| k).collect();
            for (i, &k) in layers[l].iter().enumerate() {
                pos[k] = i as f32;
            }
        }
    }
    // Columns: a layer of more than `column` cards takes several.
    let mut x = 0f32;
    let mut height = 0f32;
    for layer in &layers {
        for chunk in layer.chunks(sizes.column.max(1)) {
            let mut y = 0f32;
            for &k in chunk {
                let c = &mut cards[members[k]];
                c.rect.x = x;
                c.rect.y = y;
                y += c.rect.h + sizes.gap_y;
            }
            height = height.max(y - sizes.gap_y);
            x += sizes.card_w + sizes.gap_x;
        }
    }
    (x - sizes.gap_x, height.max(0.0))
}

/// Longest-path ranks over `out` (k → the members k references).
fn ranks(out: &[Vec<usize>]) -> Vec<usize> {
    let n = out.len();
    let mut rank = vec![0usize; n];
    // 0 new, 1 on the stack, 2 done.
    let mut state = vec![0u8; n];
    for start in 0..n {
        if state[start] != 0 {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        state[start] = 1;
        while let Some(top) = stack.last_mut() {
            let k = top.0;
            if top.1 < out[k].len() {
                let m = out[k][top.1];
                top.1 += 1;
                // 1: the edge closes a cycle and is skipped; 2: ranked.
                if state[m] == 0 {
                    state[m] = 1;
                    stack.push((m, 0));
                }
            } else {
                rank[k] = out[k]
                    .iter()
                    .filter(|&&m| state[m] == 2)
                    .map(|&m| rank[m] + 1)
                    .max()
                    .unwrap_or(0);
                state[k] = 2;
                stack.pop();
            }
        }
    }
    rank
}

/// Cards of the unlinked block, as a grid by name: (width, height). A
/// collapsed block keeps a frame one row high.
fn grid(cards: &mut [Card], members: &[usize], sizes: &Sizes, collapsed: bool) -> (f32, f32) {
    if collapsed {
        return (sizes.card_w * 2.0 + sizes.gap_x, sizes.header);
    }
    let across = (members.len() as f32).sqrt().ceil().max(1.0) as usize;
    let mut height = 0f32;
    let mut row_h = vec![0f32; members.len().div_ceil(across)];
    for (i, &m) in members.iter().enumerate() {
        let r = i / across;
        row_h[r] = row_h[r].max(cards[m].rect.h);
    }
    let mut ys = Vec::with_capacity(row_h.len());
    for h in &row_h {
        ys.push(height);
        height += h + sizes.gap_y;
    }
    for (i, &m) in members.iter().enumerate() {
        cards[m].rect.x = (i % across) as f32 * (sizes.card_w + sizes.gap_x);
        cards[m].rect.y = ys[i / across];
    }
    let cols = across.min(members.len());
    (
        cols as f32 * (sizes.card_w + sizes.gap_x) - sizes.gap_x,
        (height - sizes.gap_y).max(0.0),
    )
}

/// Shelf packing, in the order given: rows about as wide as the square
/// root of the total area (or the widest item). Each item's top left,
/// then the overall width and height.
fn shelf(items: &[(f32, f32)], gap: f32) -> (Vec<(f32, f32)>, f32, f32) {
    let area: f32 = items.iter().map(|(w, h)| w * h).sum();
    let widest = items.iter().map(|i| i.0).fold(0f32, f32::max);
    let row_w = (area.sqrt() * 1.4).max(widest);
    let (mut x, mut y, mut shelf_h, mut width) = (0f32, 0f32, 0f32, 0f32);
    let mut out = Vec::with_capacity(items.len());
    for &(w, h) in items {
        if x > 0.0 && x + w > row_w {
            x = 0.0;
            y += shelf_h + gap;
            shelf_h = 0.0;
        }
        out.push((x, y));
        x += w + gap;
        width = width.max(x - gap);
        shelf_h = shelf_h.max(h);
    }
    (out, width, y + shelf_h)
}

/// An island split by label propagation over its keys (not hubs): each
/// node takes the label most of its neighbours have, smallest on a tie,
/// in a fixed order, for at most 20 rounds. No part is over `split_over`.
fn communities(
    graph: &Graph,
    island: &[usize],
    hub: &[bool],
    split_over: usize,
) -> Vec<Vec<usize>> {
    let local: HashMap<usize, usize> = island.iter().enumerate().map(|(k, &m)| (m, k)).collect();
    let mut adjacent = vec![Vec::new(); island.len()];
    for e in &graph.edges {
        if hub[e.from] || hub[e.to] {
            continue;
        }
        if let (Some(&a), Some(&b)) = (local.get(&e.from), local.get(&e.to))
            && a != b
        {
            adjacent[a].push(b);
            adjacent[b].push(a);
        }
    }
    let mut label: Vec<usize> = (0..island.len()).collect();
    let mut counts: HashMap<usize, usize> = HashMap::new();
    for _ in 0..20 {
        let mut changed = false;
        for k in 0..island.len() {
            if adjacent[k].is_empty() {
                continue;
            }
            counts.clear();
            for &m in &adjacent[k] {
                *counts.entry(label[m]).or_default() += 1;
            }
            let best = counts
                .iter()
                .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
                .map(|(&l, _)| l)
                .unwrap_or(label[k]);
            if best != label[k] {
                label[k] = best;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut by_label: HashMap<usize, Vec<usize>> = HashMap::new();
    for (k, &l) in label.iter().enumerate() {
        by_label.entry(l).or_default().push(island[k]);
    }
    let mut parts: Vec<Vec<usize>> = by_label.into_values().collect();
    parts.sort_by(|a, b| b.len().cmp(&a.len()).then(a[0].cmp(&b[0])));
    // Propagation floods long chains into one label: a part still too big
    // is cut into breadth-first runs, so neighbours stay together.
    let mut out = Vec::new();
    for part in parts {
        if part.len() <= split_over {
            out.push(part);
            continue;
        }
        let inside: HashMap<usize, usize> = part.iter().map(|&m| (local[&m], m)).collect();
        let mut seen = vec![false; island.len()];
        let mut order = Vec::with_capacity(part.len());
        for &start in &part {
            let s = local[&start];
            if seen[s] {
                continue;
            }
            seen[s] = true;
            let mut queue = std::collections::VecDeque::from([s]);
            while let Some(k) = queue.pop_front() {
                order.push(island[k]);
                for &m in &adjacent[k] {
                    if !seen[m] && inside.contains_key(&m) {
                        seen[m] = true;
                        queue.push_back(m);
                    }
                }
            }
        }
        for chunk in order.chunks(split_over) {
            let mut c = chunk.to_vec();
            c.sort_unstable();
            out.push(c);
        }
    }
    out.sort_by(|a, b| b.len().cmp(&a.len()).then(a[0].cmp(&b[0])));
    out
}

/// A group is named after its most referenced table.
fn group_name(graph: &Graph, members: &[usize], in_degree: &[usize]) -> String {
    let top = members
        .iter()
        .copied()
        .max_by(|&a, &b| in_degree[a].cmp(&in_degree[b]).then(b.cmp(&a)))
        .unwrap_or(members[0]);
    let name = &graph.nodes[top].name;
    match members.len() {
        1 => name.clone(),
        n => format!("{name} and {} more", n - 1),
    }
}

/// The y of a key row's middle on card `c`, or of its name row.
fn key_y(graph: &Graph, cards: &[Card], node: usize, column: Option<&str>, sizes: &Sizes) -> f32 {
    let c = &cards[node];
    let at = column.and_then(|name| graph.nodes[node].keys.iter().position(|k| k.name == name));
    match at {
        Some(i) if i < c.key_rows => c.rect.y + sizes.header + sizes.row * (i as f32 + 0.5),
        _ => c.rect.y + sizes.header / 2.0,
    }
}

/// Right-angle lines in the gaps between cards: out of the referencing
/// card's side facing the referenced one, along the gap beside it, and
/// in at the referenced key's row. To a hub: a stub.
fn route(graph: &Graph, cards: &[Card], sizes: &Sizes) -> Vec<Line> {
    let mut out = Vec::with_capacity(graph.edges.len());
    for (i, e) in graph.edges.iter().enumerate() {
        let (a, b) = (&cards[e.from], &cards[e.to]);
        if !a.shown {
            continue;
        }
        let ya = key_y(
            graph,
            cards,
            e.from,
            e.columns.first().map(String::as_str),
            sizes,
        );
        if b.hub && !a.hub && e.from != e.to {
            let (x0, x1) = if b.rect.x < a.rect.x {
                (a.rect.x, a.rect.x - sizes.gap_x / 2.0)
            } else {
                (a.rect.right(), a.rect.right() + sizes.gap_x / 2.0)
            };
            out.push(Line {
                edge: i,
                points: vec![(x0, ya), (x1, ya)],
                stub: true,
            });
            continue;
        }
        if !b.shown {
            continue;
        }
        let yb = key_y(
            graph,
            cards,
            e.to,
            e.referenced.first().map(String::as_str),
            sizes,
        );
        let points = if e.from == e.to {
            // A key to its own table: a loop on the right.
            let x = a.rect.right() + sizes.gap_x / 3.0;
            let y2 = ya + sizes.row / 2.0;
            vec![(a.rect.right(), ya), (x, ya), (x, y2), (a.rect.right(), y2)]
        } else if b.rect.right() <= a.rect.x {
            let x = a.rect.x - sizes.gap_x / 2.0;
            vec![(a.rect.x, ya), (x, ya), (x, yb), (b.rect.right(), yb)]
        } else if a.rect.right() <= b.rect.x {
            let x = a.rect.right() + sizes.gap_x / 2.0;
            vec![(a.rect.right(), ya), (x, ya), (x, yb), (b.rect.x, yb)]
        } else {
            // Same column: round the left side.
            let x = a.rect.x.min(b.rect.x) - sizes.gap_x / 3.0;
            vec![(a.rect.x, ya), (x, ya), (x, yb), (b.rect.x, yb)]
        };
        out.push(Line {
            edge: i,
            points,
            stub: false,
        });
    }
    out
}

/// Edges between groups, counted per pair of groups.
fn bundles(graph: &Graph, cards: &[Card]) -> Vec<Bundle> {
    let mut by_pair: HashMap<(usize, usize), (usize, usize)> = HashMap::new();
    for e in &graph.edges {
        let (a, b) = (cards[e.from].group, cards[e.to].group);
        if a == b {
            continue;
        }
        let entry = by_pair.entry((a.min(b), a.max(b))).or_default();
        if e.kind == EdgeKind::View {
            entry.1 += 1;
        } else {
            entry.0 += 1;
        }
    }
    let mut out: Vec<Bundle> = by_pair
        .into_iter()
        .map(|((a, b), (keys, views))| Bundle { a, b, keys, views })
        .collect();
    out.sort_by_key(|b| (b.a, b.b));
    out
}

/// A uniform grid over the map: what each cell holds, so a frame asks for
/// what is on screen and a click for what is under it, whatever the
/// database's size.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GridIndex {
    cell: f32,
    across: usize,
    cards: HashMap<usize, Vec<usize>>,
    lines: HashMap<usize, Vec<usize>>,
}

impl GridIndex {
    const CELL: f32 = 512.0;
    const ACROSS: usize = 1 << 16;

    fn build(cards: &[Card], lines: &[Line]) -> GridIndex {
        let mut g = GridIndex {
            cell: Self::CELL,
            across: Self::ACROSS,
            ..GridIndex::default()
        };
        for (i, c) in cards.iter().enumerate() {
            for k in g.cells(&c.rect) {
                g.cards.entry(k).or_default().push(i);
            }
        }
        for (i, l) in lines.iter().enumerate() {
            for w in l.points.windows(2) {
                let r = Rect {
                    x: w[0].0.min(w[1].0),
                    y: w[0].1.min(w[1].1),
                    w: (w[0].0 - w[1].0).abs(),
                    h: (w[0].1 - w[1].1).abs(),
                };
                for k in g.cells(&r) {
                    let v = g.lines.entry(k).or_default();
                    if v.last() != Some(&i) {
                        v.push(i);
                    }
                }
            }
        }
        g
    }

    fn cells(&self, r: &Rect) -> Vec<usize> {
        if self.cell <= 0.0 {
            return Vec::new();
        }
        let at = |v: f32| (v.max(0.0) / self.cell) as usize;
        let mut out = Vec::new();
        for y in at(r.y)..=at(r.bottom()) {
            for x in at(r.x)..=at(r.right()) {
                out.push(y * self.across + x);
            }
        }
        out
    }

    /// Cards that may meet `r`, each once, in index order.
    pub fn cards(&self, r: &Rect) -> Vec<usize> {
        self.collect(&self.cards, r)
    }

    /// Lines that may meet `r`, each once, in index order.
    pub fn lines(&self, r: &Rect) -> Vec<usize> {
        self.collect(&self.lines, r)
    }

    fn collect(&self, map: &HashMap<usize, Vec<usize>>, r: &Rect) -> Vec<usize> {
        let mut out: Vec<usize> = self
            .cells(r)
            .into_iter()
            .filter_map(|k| map.get(&k))
            .flatten()
            .copied()
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        UnionFind {
            parent: (0..n).collect(),
        }
    }

    fn find(&mut self, mut i: usize) -> usize {
        while self.parent[i] != i {
            self.parent[i] = self.parent[self.parent[i]];
            i = self.parent[i];
        }
        i
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.parent[a.max(b)] = a.min(b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::graph::tests::{keys, shop, table};
    use super::*;
    use rt_core::{DbObject, Relations};

    pub const SIZES: Sizes = Sizes {
        card_w: 180.0,
        header: 26.0,
        row: 18.0,
        max_keys: 8,
        gap_x: 60.0,
        gap_y: 16.0,
        pad: 14.0,
        title: 22.0,
        column: 25,
    };

    fn no_overlaps(l: &Layout) {
        let shown: Vec<&Card> = l.cards.iter().filter(|c| c.shown).collect();
        let mut by_x: Vec<&Card> = shown.clone();
        by_x.sort_by(|a, b| a.rect.x.total_cmp(&b.rect.x));
        for (i, a) in by_x.iter().enumerate() {
            for b in &by_x[i + 1..] {
                if b.rect.x >= a.rect.right() {
                    break;
                }
                let inner = |r: &Rect| Rect {
                    x: r.x + 0.5,
                    y: r.y + 0.5,
                    w: r.w - 1.0,
                    h: r.h - 1.0,
                };
                assert!(!inner(&a.rect).intersects(&inner(&b.rect)), "{a:?} {b:?}");
            }
        }
    }

    /// `n` tables named t0…, each with keys to `to(i)`.
    fn synthetic(n: usize, to: impl Fn(usize) -> Vec<usize>) -> Graph {
        let names: Vec<String> = (0..n).map(|i| format!("t{i:05}")).collect();
        let objects: Vec<DbObject> = names.iter().map(|n| table(n)).collect();
        let tables = (0..n)
            .map(|i| {
                let fks: Vec<(String, String)> = to(i)
                    .into_iter()
                    .map(|j| (format!("c{j}"), names[j].clone()))
                    .collect();
                let fks: Vec<(&str, &str, &str)> = fks
                    .iter()
                    .map(|(c, t)| (c.as_str(), t.as_str(), ""))
                    .collect();
                keys(&names[i], &["id"], &fks)
            })
            .collect();
        Graph::build(
            &objects,
            &Relations {
                tables,
                views: vec![],
            },
        )
    }

    #[test]
    fn shop_lays_out_left_to_right() {
        let g = shop();
        let l = layout(&g, &SIZES, &Options::default());
        let at = |n: &str| l.cards[g.find(&(None, n.into())).unwrap()].rect;
        assert!(at("customers").x < at("orders").x);
        assert!(at("orders").x < at("order_lines").x);
        assert!(
            at("orders").x < at("order_totals").x,
            "views right of their tables"
        );
        assert_eq!(l.groups.len(), 2);
        assert_eq!(l.groups[1].kind, GroupKind::Unlinked);
        assert_eq!(l.lines.len(), 5);
        assert!(l.lines.iter().all(|line| {
            line.points
                .windows(2)
                .all(|w| w[0].0 == w[1].0 || w[0].1 == w[1].1)
        }));
        no_overlaps(&l);
        // The same input gives the same picture.
        assert_eq!(l, layout(&g, &SIZES, &Options::default()));
        let c = g.find(&(None, "customers".into())).unwrap();
        let (x, y) = at("customers").centre();
        assert_eq!(l.card_at(x, y), Some(c));
        assert_eq!(l.card_at(-50.0, -50.0), None);
    }

    #[test]
    fn chains_cycles_and_self_references() {
        let chain = synthetic(30, |i| if i > 0 { vec![i - 1] } else { vec![] });
        let l = layout(&chain, &SIZES, &Options::default());
        assert!(l.cards.windows(2).all(|w| w[0].rect.x < w[1].rect.x));
        no_overlaps(&l);
        let cycle = synthetic(4, |i| vec![(i + 1) % 4, i]);
        let l = layout(&cycle, &SIZES, &Options::default());
        no_overlaps(&l);
        assert_eq!(l.groups.len(), 1);
    }

    #[test]
    fn hubs_get_their_own_group_and_stubs() {
        let star = synthetic(40, |i| if i > 0 { vec![0] } else { vec![] });
        let l = layout(&star, &SIZES, &Options::default());
        assert!(l.cards[0].hub);
        assert_eq!(l.groups[0].kind, GroupKind::Hubs);
        assert_eq!(l.lines.iter().filter(|l| l.stub).count(), 39);
        // Linked only to the hub, the others share one grid.
        assert_eq!(l.groups.len(), 2);
        assert_eq!(l.groups[1].kind, GroupKind::HubOnly);
        no_overlaps(&l);
    }

    #[test]
    fn unlinked_block_collapses_and_hides() {
        let none = synthetic(60, |_| vec![]);
        let l = layout(&none, &SIZES, &Options::default());
        assert_eq!(l.groups.len(), 1);
        assert!(l.groups[0].collapsed && l.cards.iter().all(|c| !c.shown));
        let open = Options {
            unlinked_open: true,
            ..Options::default()
        };
        let l = layout(&none, &SIZES, &open);
        assert!(l.cards.iter().all(|c| c.shown));
        no_overlaps(&l);
    }

    #[test]
    fn big_islands_split_and_scale() {
        // 1,000 islands of 3.
        let islands = synthetic(3000, |i| if i % 3 == 0 { vec![] } else { vec![i - i % 3] });
        let l = layout(&islands, &SIZES, &Options::default());
        assert_eq!(l.groups.len(), 1000);
        no_overlaps(&l);
        // One island of 2,000 tables: split into communities.
        let big = synthetic(2000, |i| match i {
            0 => vec![],
            _ if i % 50 == 0 => vec![i - 50, i - 1],
            _ => vec![i - 1 - (i % 7).min(i - 1)],
        });
        let started = std::time::Instant::now();
        let l = layout(&big, &SIZES, &Options::default());
        assert!(l.groups.len() > 1, "split");
        assert!(l.groups.iter().all(|g| !g.name.is_empty()));
        no_overlaps(&l);
        // 5,000 tables, 10,000 keys, as the perf schema: quick even unoptimised.
        let perf = synthetic(5000, |i| {
            if i == 0 {
                vec![]
            } else {
                vec![i * 7 / 10, i / 3]
            }
        });
        let l = layout(&perf, &SIZES, &Options::default());
        let took = started.elapsed();
        assert!(took.as_millis() < 3000, "{took:?}");
        no_overlaps(&l);
        let probe = Rect {
            x: 0.0,
            y: 0.0,
            w: 1500.0,
            h: 900.0,
        };
        assert!(l.index.cards(&probe).len() < 500, "the index culls");
    }

    #[test]
    fn saved_places_win_and_new_tables_go_beside_neighbours() {
        let g = shop();
        let mut l = layout(&g, &SIZES, &Options::default());
        let saved: HashMap<String, (f32, f32)> = [("customers".to_string(), (1000.0, 2000.0))]
            .into_iter()
            .collect();
        l.apply_saved(&g, &saved, &SIZES);
        let c = g.find(&(None, "customers".into())).unwrap();
        let o = g.find(&(None, "orders".into())).unwrap();
        assert_eq!((l.cards[c].rect.x, l.cards[c].rect.y), (1000.0, 2000.0));
        assert_eq!(l.cards[o].rect.x, 1000.0 + SIZES.card_w + SIZES.gap_x);
        let places = l.places(&g);
        assert!(places.contains(&("customers".to_string(), (1000.0, 2000.0))));
    }

    #[test]
    fn schemas_get_areas() {
        let mut objects = vec![table("a"), table("b")];
        objects[1].schema = Some("audit".into());
        objects[0].schema = Some("public".into());
        let g = Graph::build(&objects, &Relations::default());
        let l = layout(&g, &SIZES, &Options::default());
        assert_eq!(l.areas.len(), 2);
        assert!(!l.areas[0].rect.intersects(&l.areas[1].rect));
    }
}
