//! The Overview tab: the listed database as a map of its tables and views
//! linked by their keys, and its views, triggers, functions and procedures
//! with their definitions (Objects). Read only.
//!
//! The map is one canvas: the layout (computed off the UI thread) is drawn
//! through a camera, and only what the grid index says is on screen is
//! drawn. Pan and zoom change the camera alone.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;

use rt_core::{IdColumn, ObjectRef, Relations};

use super::*;
use crate::model::overview::graph::{EdgeKind, Graph, NodeKind};
use crate::model::overview::layout::{self, GroupKind, Layout, Rect as MapRect, Sizes};
use crate::model::overview::objects::{self, Found, ObjectList, Row as ListRow};
use crate::model::overview::{self as ov, Camera, Detail};

/// The map's or the Objects list's side of the tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Side {
    #[default]
    Map,
    Objects,
}

/// A drag on the map.
#[derive(Debug, Clone, Copy)]
enum MapDrag {
    /// Moving the map: where it started, and the camera's offset then.
    Pan {
        from: Point<Pixels>,
        offset: (f32, f32),
    },
    /// Moving a card: which, and where on it it was taken.
    Card { card: usize, grab: (f32, f32) },
    /// The minimap, held: the camera follows.
    Minimap,
}

/// Reading every definition for Search code.
struct Searching {
    done: usize,
    total: usize,
    stop: Rc<Cell<bool>>,
}

pub(super) struct OverviewView {
    database: String,
    side: Side,
    loading: bool,
    failed: Option<DbError>,
    objects: Vec<DbObject>,
    relations: Arc<Relations>,
    /// The whole database, with inferred links when they are on.
    full: Arc<Graph>,
    /// What the map shows: `full`, or a part of it (Focus, Only matches),
    /// with each node's index in `full`.
    shown: Arc<Graph>,
    shown_from: Vec<usize>,
    layout: Option<Arc<Layout>>,
    /// The layout asked for last: an older one coming back is dropped.
    laying_out: u64,
    /// `None` until the first frame, which sets where the map opens.
    camera: Rc<Cell<Option<Camera>>>,
    /// The canvas's place in the window, from its last frame.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Nodes of `shown`.
    selected: Option<usize>,
    /// A second table, ⇧-clicked: the join between the two.
    second: Option<usize>,
    edge: Option<usize>,
    paths: Vec<Vec<usize>>,
    /// Focus: a node of `full`, and how many keys away.
    focus: Option<(usize, u8)>,
    hops: u8,
    only_matches: bool,
    /// Saved subsets, and the one shown (by name).
    subsets: Vec<crate::storage::store::Subset>,
    subset: Option<String>,
    subset_name: Entity<InputState>,
    _subset_events: Subscription,
    options: layout::Options,
    inferred: bool,
    id_columns: Option<Vec<IdColumn>>,
    find: Entity<InputState>,
    _find_events: Subscription,
    /// Nodes of `shown` matching the find text, best first.
    found: Vec<usize>,
    drag: Option<MapDrag>,
    /// Whether a drag moved anything (a press without one is a click).
    dragged: bool,
    pub(super) map_focus: FocusHandle,
    /// Places dragged to, by label.
    places: BTreeMap<String, (f32, f32)>,
    fingerprint: u64,
    /// What the last Save as Image did, under the Export buttons.
    saved: Option<String>,
    list: ObjectList,
    list_row: Option<usize>,
    list_scroll: UniformListScrollHandle,
    pub(super) list_focus: FocusHandle,
    filter: Entity<InputState>,
    _filter_events: Subscription,
    /// Definitions read, by object: `None` when the server has none to
    /// show (a built-in, or no rights to read it).
    texts: HashMap<ObjectRef, Result<Option<String>, DbError>>,
    reading: HashSet<ObjectRef>,
    /// The definition shown, highlighted.
    shown_text: Option<(ObjectRef, Entity<EditorState>)>,
    searching: Option<Searching>,
    results: Option<Vec<Found>>,
    /// The sidebar's selection seen last: one made there is shown here.
    sidebar_seen: Option<usize>,
}

/// Text over this many bytes is cut in the definition view.
const SHOWN_MAX: usize = 1 << 20;
/// The most join paths listed.
const PATHS: usize = 5;
/// The most code search matches listed.
const FOUND_MAX: usize = 500;

pub(super) fn sizes() -> Sizes {
    Sizes {
        card_w: metrics::MAP_CARD,
        header: metrics::MAP_HEADER,
        row: metrics::MAP_ROW,
        max_keys: metrics::MAP_MAX_KEYS,
        gap_x: metrics::MAP_GAP_X,
        gap_y: metrics::MAP_GAP_Y,
        pad: metrics::MAP_PAD,
        title: metrics::MAP_TITLE,
        column: metrics::MAP_COLUMN,
    }
}

impl OverviewView {
    /// The map shows a part of the database, not all of it.
    fn part(&self) -> bool {
        self.focus.is_some() || self.only_matches || self.subset.is_some()
    }

    fn node_of_full(&self, i: usize) -> Option<usize> {
        self.shown_from.iter().position(|&f| f == i)
    }

    fn selected_full(&self) -> Option<usize> {
        self.selected.and_then(|s| self.shown_from.get(s).copied())
    }
}

impl WorkspaceWindow {
    /// The current tab's overview key, when it is an Overview tab.
    fn overview_key(&self) -> Option<(ConnectionId, String)> {
        let c = self.ws.current()?;
        let t = c.current_tab()?;
        (c.is_connected() && t.kind == ObjectKind::Overview)
            .then(|| c.listed_database())
            .flatten()
            .map(|db| (c.cfg.id, db))
    }

    pub(super) fn overview(&self) -> Option<&OverviewView> {
        self.overviews.get(&self.overview_key()?)
    }

    fn overview_mut(&mut self) -> Option<&mut OverviewView> {
        let key = self.overview_key()?;
        self.overviews.get_mut(&key)
    }

    /// The header's Overview button: the connection's Overview tab.
    pub(super) fn open_overview(
        &mut self,
        _: &OpenOverview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .ws
            .current()
            .is_some_and(|c| c.runs_sql() || c.is_connected())
        {
            return;
        }
        self.ws
            .open_tab(ObjectTab::new(ObjectKind::Overview, None, "Overview"));
        self.ensure_overview(window, cx);
        if let Some(v) = self.overview() {
            let focus = match v.side {
                Side::Map => v.map_focus.clone(),
                Side::Objects => v.list_focus.clone(),
            };
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// The Overview tab's state, made and loaded the first time it shows.
    pub(super) fn ensure_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.overview_key() else {
            return;
        };
        if self.overviews.contains_key(&key) {
            self.follow_sidebar(cx);
            return;
        }
        let documents = self.ws.current().is_some_and(|c| !c.runs_sql());
        let find = cx.new(|cx| InputState::new(window, cx).placeholder("Find a table"));
        let _find_events = cx.subscribe_in(
            &find,
            window,
            |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    this.find_changed(&text, cx);
                }
                InputEvent::PressEnter { .. } => {
                    this.go_to_found(cx);
                    if let Some(v) = this.overview() {
                        v.map_focus.focus(window, cx);
                    }
                }
                _ => {}
            },
        );
        let subset_name = cx.new(|cx| InputState::new(window, cx).placeholder("Save as subset"));
        let _subset_events = cx.subscribe_in(
            &subset_name,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.save_subset(&SaveSubset, window, cx);
                }
            },
        );
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter objects"));
        let _filter_events =
            cx.subscribe_in(&filter, window, |this, input, ev: &InputEvent, _, cx| {
                if let InputEvent::Change = ev {
                    let text = input.read(cx).value().to_string();
                    if let Some(v) = this.overview_mut() {
                        v.list.set_filter(&text);
                        v.list_row = v.list.step(None, 1);
                    }
                    this.show_definition(cx);
                    cx.notify();
                }
            });
        let view = OverviewView {
            database: key.1.clone(),
            side: Side::Map,
            loading: true,
            failed: None,
            objects: Vec::new(),
            relations: Arc::default(),
            full: Arc::default(),
            shown: Arc::default(),
            shown_from: Vec::new(),
            layout: None,
            laying_out: 0,
            camera: Rc::default(),
            bounds: Rc::default(),
            selected: None,
            second: None,
            edge: None,
            paths: Vec::new(),
            focus: None,
            hops: 1,
            only_matches: false,
            subsets: Vec::new(),
            subset: None,
            subset_name,
            _subset_events,
            options: layout::Options::default(),
            // A document database declares no references: its links are
            // all inferred, so they show from the start.
            inferred: documents,
            id_columns: None,
            find,
            _find_events,
            found: Vec::new(),
            drag: None,
            dragged: false,
            map_focus: cx.focus_handle(),
            places: BTreeMap::new(),
            fingerprint: 0,
            saved: None,
            list: ObjectList::default(),
            list_row: None,
            list_scroll: UniformListScrollHandle::new(),
            list_focus: cx.focus_handle(),
            filter,
            _filter_events,
            texts: HashMap::new(),
            reading: HashSet::new(),
            shown_text: None,
            searching: None,
            results: None,
            sidebar_seen: None,
        };
        self.overviews.insert(key.clone(), view);
        self.load_overview(key, cx);
    }

    /// Reads the database's objects (the sidebar's, when they are of
    /// this database) and relations, one after the other.
    fn load_overview(&mut self, key: (ConnectionId, String), cx: &mut Context<Self>) {
        let Some(c) = self.ws.find(key.0).map(|i| &self.ws.connections[i]) else {
            return;
        };
        let Some(handle) = c.handle() else { return };
        if cx.try_global::<Backend>().is_none() {
            return;
        }
        let listed = match &c.catalog.objects {
            Loaded::Ready(o) if c.catalog.database.as_deref() == Some(key.1.as_str()) => {
                Some(o.clone())
            }
            _ => None,
        };
        let database = key.1.clone();
        cx.spawn(async move |this, cx| {
            let load = |request: CatalogRequest, cx: &mut AsyncApp| {
                cx.update(|cx| cx.global::<Backend>().load(handle, request))
            };
            let result = async {
                let objects = match listed {
                    Some(o) => o,
                    None => {
                        let request = CatalogRequest::Objects {
                            database: database.clone(),
                        };
                        match catalog(&load(request, cx)).await? {
                            CatalogData::Objects(o) => o,
                            _ => return Err(DbError::ConnectionLost),
                        }
                    }
                };
                let request = CatalogRequest::Relations {
                    database: database.clone(),
                };
                match catalog(&load(request, cx)).await? {
                    CatalogData::Relations(r) => Ok((objects, r)),
                    _ => Err(DbError::ConnectionLost),
                }
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                let Some(v) = this.overviews.get_mut(&key) else {
                    return;
                };
                v.loading = false;
                match result {
                    Ok((objects, relations)) => {
                        v.list = ObjectList::new(&objects);
                        v.list_row = v.list.step(None, 1);
                        v.objects = objects;
                        v.relations = relations;
                        let infer = v.inferred && v.id_columns.is_none();
                        this.rebuild_graph(&key, true, cx);
                        if infer {
                            this.load_id_columns(key.clone(), cx);
                        }
                    }
                    Err(e) => v.failed = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The graph again (inferred links on or off), then the shown part
    /// and its layout. `places`: the saved places are read again.
    fn rebuild_graph(
        &mut self,
        key: &(ConnectionId, String),
        places: bool,
        cx: &mut Context<Self>,
    ) {
        let saved = places.then(|| {
            cx.try_global::<crate::storage::store::Store>()
                .and_then(|s| s.load_state().ok())
                .map(|l| l.value)
        });
        let Some(v) = self.overviews.get_mut(key) else {
            return;
        };
        let mut g = Graph::build(&v.objects, &v.relations);
        if v.inferred
            && let Some(columns) = &v.id_columns
        {
            g.infer(columns, &v.relations);
        }
        v.fingerprint = ov::fingerprint(&g);
        if let Some(state) = saved.flatten() {
            let map_key = crate::storage::store::AppState::map_key(key.0, &key.1);
            v.places = state.map_places(&map_key, v.fingerprint);
            v.subsets = state.subsets(&map_key).to_vec();
        }
        v.full = Arc::new(g);
        self.reshow(key, cx);
    }

    /// The shown part of the graph (whole, Focus or matches), laid out off
    /// the UI thread.
    fn reshow(&mut self, key: &(ConnectionId, String), cx: &mut Context<Self>) {
        let Some(v) = self.overviews.get_mut(key) else {
            return;
        };
        let selected = v.selected_full();
        let keep: Option<Vec<usize>> = match v.focus {
            Some((node, hops)) => Some(v.full.neighbourhood(node, hops as usize)),
            None if v.only_matches => {
                let q = v.find.read(cx).value().to_string();
                let mut m = ov::find(&v.full, &q, usize::MAX);
                m.sort_unstable();
                (!q.trim().is_empty()).then_some(m)
            }
            None => v
                .subset
                .as_ref()
                .and_then(|name| v.subsets.iter().find(|s| s.name == *name))
                .map(|s| {
                    let want: HashSet<&str> = s.tables.iter().map(String::as_str).collect();
                    (0..v.full.nodes.len())
                        .filter(|&i| want.contains(v.full.nodes[i].label().as_str()))
                        .collect()
                }),
        };
        let (shown, from) = match keep {
            Some(keep) => {
                let (g, from) = v.full.subset(&keep);
                (Arc::new(g), from)
            }
            None => (v.full.clone(), (0..v.full.nodes.len()).collect()),
        };
        v.shown = shown.clone();
        v.shown_from = from;
        // The old layout's cards are the old graph's: none until the new one.
        v.layout = None;
        v.selected = selected.and_then(|s| v.node_of_full(s));
        v.second = None;
        v.edge = None;
        v.paths.clear();
        v.laying_out += 1;
        let generation = v.laying_out;
        let options = v.options;
        // Places apply to the whole map; a part is laid out fresh.
        let places: HashMap<String, (f32, f32)> = if !v.part() {
            v.places.clone().into_iter().collect()
        } else {
            HashMap::new()
        };
        let key = key.clone();
        let task = cx.background_spawn(async move {
            let s = sizes();
            let mut l = layout::layout(&shown, &s, &options);
            l.apply_saved(&shown, &places, &s);
            l
        });
        cx.spawn(async move |this, cx| {
            let l = task.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = this.overviews.get_mut(&key)
                    && v.laying_out == generation
                {
                    v.layout = Some(Arc::new(l));
                    v.camera.set(None);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// A table chosen in the sidebar is selected on the map.
    fn follow_sidebar(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.ws.current() else { return };
        let chosen = c.catalog.selected;
        let object = chosen.and_then(|i| c.catalog.objects().get(i)).cloned();
        let Some(v) = self.overview_mut() else { return };
        if v.sidebar_seen == chosen {
            return;
        }
        v.sidebar_seen = chosen;
        let Some(o) = object else { return };
        if let Some(n) = v.shown.find(&(o.schema.clone(), o.name.clone())) {
            v.selected = Some(n);
            v.edge = None;
            centre_on(v, n);
            cx.notify();
        }
    }

    fn find_changed(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        v.found = ov::find(&v.shown, text, 50);
        if v.only_matches {
            self.reshow(&key, cx);
        }
        cx.notify();
    }

    /// ↵ in Find: the best match, selected and in view.
    fn go_to_found(&mut self, cx: &mut Context<Self>) {
        let Some(v) = self.overview_mut() else { return };
        let Some(&n) = v.found.first() else { return };
        select_node(v, n);
        centre_on(v, n);
        cx.notify();
    }

    /// Selects on the map, and in the sidebar.
    fn select_on_map(&mut self, node: Option<usize>, cx: &mut Context<Self>) {
        let Some(v) = self.overview_mut() else { return };
        match node {
            Some(n) => select_node(v, n),
            None => {
                v.selected = None;
                v.second = None;
                v.paths.clear();
            }
        }
        let name = node.map(|n| v.shown.nodes[n].key());
        if let Some(c) = self.ws.current_mut()
            && let Some((schema, name)) = name
        {
            let at = c
                .catalog
                .objects()
                .iter()
                .position(|o| o.schema == schema && o.name == name);
            if at.is_some() {
                c.catalog.selected = at;
            }
            let seen = c.catalog.selected;
            if let Some(v) = self.overview_mut() {
                v.sidebar_seen = seen;
            }
        }
        cx.notify();
    }

    // For tests.

    /// The map's graph and whether its layout is ready (tests).
    pub fn overview_map(&self) -> Option<(Arc<Graph>, bool)> {
        let v = self.overview()?;
        Some((v.shown.clone(), v.layout.is_some() && !v.loading))
    }

    /// Selects `name` on the map; `second`: as a ⇧-click does (tests).
    pub fn overview_select(&mut self, name: &str, second: bool, cx: &mut Context<Self>) {
        let Some(v) = self.overview_mut() else { return };
        let Some(n) = v.shown.nodes.iter().position(|n| n.name == name) else {
            return;
        };
        if second && let Some(s) = v.selected {
            v.second = Some(n);
            v.paths = v.shown.join_paths(s, n, PATHS);
            cx.notify();
        } else {
            self.select_on_map(Some(n), cx);
        }
    }

    /// The map at `scale`, about its middle (tests: each zoom level).
    pub fn overview_zoom(&mut self, scale: f32, cx: &mut Context<Self>) {
        if let Some(v) = self.overview()
            && let Some(l) = &v.layout
        {
            let all = MapRect {
                x: 0.0,
                y: 0.0,
                w: l.size.0,
                h: l.size.1,
            };
            v.camera
                .set(Some(Camera::centre_on(&all, view_size(v), scale)));
        }
        cx.notify();
    }

    /// The map's camera scale and its selected table's name (tests).
    pub fn overview_view(&self) -> Option<(Option<f32>, Option<String>)> {
        let v = self.overview()?;
        Some((
            v.camera.get().map(|c| c.scale),
            v.selected.map(|s| v.shown.nodes[s].name.clone()),
        ))
    }

    /// The join SQL shown for the two selected tables (tests).
    pub fn overview_join(&self) -> Option<String> {
        self.join_sql()
    }

    /// The Objects list's object names, in order (tests).
    pub fn overview_objects(&self) -> Vec<String> {
        let Some(v) = self.overview() else {
            return Vec::new();
        };
        v.list
            .rows
            .iter()
            .filter_map(|r| match r {
                ListRow::Object(i) => Some(v.list.objects[*i].name.clone()),
                ListRow::Section { .. } => None,
            })
            .collect()
    }

    /// Chooses `name` in the Objects list, as a click does (tests).
    pub fn overview_choose(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.overview() else { return };
        let row = v.list.rows.iter().position(|r| match r {
            ListRow::Object(i) => v.list.objects[*i].name == name,
            ListRow::Section { .. } => false,
        });
        if let Some(row) = row {
            self.choose_row(row, window, cx);
        }
    }

    /// The chosen object's definition: `None` while it reads (tests).
    pub fn overview_definition(&self) -> Option<Result<Option<String>, DbError>> {
        let v = self.overview()?;
        let object = v.list_row.and_then(|r| v.list.object_ref(r, &v.database))?;
        v.texts.get(&object).cloned()
    }

    /// Search code's matches as (object, line), once it has run (tests).
    pub fn overview_found(&self) -> Option<Vec<(String, usize)>> {
        let v = self.overview()?;
        if v.searching.is_some() {
            return None;
        }
        Some(
            v.results
                .as_ref()?
                .iter()
                .map(|f| (f.object.name.clone(), f.line))
                .collect(),
        )
    }

    /// Types into the Objects filter (tests).
    pub fn overview_filter(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = self.overview() {
            let filter = v.filter.clone();
            filter.update(cx, |f, cx| f.set_value(text.to_string(), window, cx));
        }
        if let Some(v) = self.overview_mut() {
            v.list.set_filter(text);
            v.list_row = v.list.step(None, 1);
        }
        self.show_definition(cx);
        cx.notify();
    }

    // Actions.

    pub(super) fn show_map(&mut self, _: &ShowMap, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = self.overview_mut() {
            v.side = Side::Map;
            v.map_focus.clone().focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn show_objects(
        &mut self,
        _: &ShowObjects,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(v) = self.overview_mut() {
            v.side = Side::Objects;
            v.list_focus.clone().focus(window, cx);
        }
        self.show_definition(cx);
        cx.notify();
    }

    pub(super) fn zoom_to_fit(&mut self, _: &ZoomToFit, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = self.overview_mut()
            && let Some(l) = &v.layout
        {
            let view = view_size(v);
            v.camera
                .set(Some(Camera::fit(l.size, view, metrics::SPACE[6])));
        }
        cx.notify();
    }

    pub(super) fn zoom_in(&mut self, _: &ZoomIn, _: &mut Window, cx: &mut Context<Self>) {
        self.zoom_by(1.25, cx);
    }

    pub(super) fn zoom_out(&mut self, _: &ZoomOut, _: &mut Window, cx: &mut Context<Self>) {
        self.zoom_by(0.8, cx);
    }

    fn zoom_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        if let Some(v) = self.overview()
            && let Some(mut cam) = v.camera.get()
        {
            let (w, h) = view_size(v);
            cam.zoom(factor, (w / 2.0, h / 2.0));
            v.camera.set(Some(cam));
        }
        cx.notify();
    }

    pub(super) fn find_on_map(
        &mut self,
        _: &FindOnMap,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(v) = self.overview_mut() {
            v.side = Side::Map;
            let find = v.find.clone();
            find.update(cx, |f, cx| f.focus(window, cx));
        }
        cx.notify();
    }

    pub(super) fn focus_selected(
        &mut self,
        _: &FocusSelected,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        let Some(node) = v.selected_full() else {
            return;
        };
        v.focus = Some((node, v.hops));
        v.subset = None;
        self.reshow(&key, cx);
    }

    pub(super) fn focus_hops(&mut self, a: &FocusHops, _: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        v.hops = a.hops.clamp(1, 3);
        if let Some((node, _)) = v.focus {
            v.focus = Some((node, v.hops));
            self.reshow(&key, cx);
        }
        cx.notify();
    }

    pub(super) fn show_whole_database(
        &mut self,
        _: &ShowWholeDatabase,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        v.focus = None;
        v.only_matches = false;
        v.subset = None;
        self.reshow(&key, cx);
    }

    pub(super) fn filter_to_matches(
        &mut self,
        _: &FilterToMatches,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        v.only_matches = !v.only_matches;
        v.focus = None;
        v.subset = None;
        self.reshow(&key, cx);
    }

    pub(super) fn toggle_unlinked(
        &mut self,
        _: &ToggleUnlinked,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        v.options.hide_unlinked = !v.options.hide_unlinked;
        self.reshow(&key, cx);
    }

    /// Inferred links: the id columns are read the first time.
    pub(super) fn toggle_inferred(
        &mut self,
        _: &ToggleInferredLinks,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        v.inferred = !v.inferred;
        if !v.inferred || v.id_columns.is_some() {
            self.rebuild_graph(&key, false, cx);
            return;
        }
        self.load_id_columns(key, cx);
    }

    /// The id columns read for inferred links, then the map built again.
    fn load_id_columns(&mut self, key: (ConnectionId, String), cx: &mut Context<Self>) {
        let Some(handle) = self.ws.current().and_then(|c| c.handle()) else {
            return;
        };
        let Some(b) = cx.try_global::<Backend>() else {
            return;
        };
        let events = b.load(
            handle,
            CatalogRequest::IdColumns {
                database: key.1.clone(),
            },
        );
        if let Some(v) = self.overviews.get_mut(&key) {
            v.loading = true;
        }
        cx.spawn(async move |this, cx| {
            let result = catalog(&events).await;
            let _ = this.update(cx, |this, cx| {
                let Some(v) = this.overviews.get_mut(&key) else {
                    return;
                };
                v.loading = false;
                match result {
                    Ok(CatalogData::IdColumns(columns)) => {
                        v.id_columns = Some(columns);
                        this.rebuild_graph(&key, false, cx);
                    }
                    Ok(_) => v.failed = Some(DbError::ConnectionLost),
                    Err(e) => {
                        v.inferred = false;
                        v.failed = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Tidy: dragged places forgotten, the map laid out again.
    pub(super) fn tidy_map(&mut self, _: &TidyMap, _: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        v.places.clear();
        self.save_places(&key, cx);
        self.reshow(&key, cx);
    }

    /// The shown part kept under the toolbar field's name (one of that
    /// name is replaced).
    pub(super) fn save_subset(
        &mut self,
        _: &SaveSubset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get(&key) else {
            return;
        };
        let name = v.subset_name.read(cx).value().trim().to_string();
        if name.is_empty() || !v.part() {
            return;
        }
        let subset = crate::storage::store::Subset {
            name: name.clone(),
            tables: v.shown.nodes.iter().map(|n| n.label()).collect(),
        };
        let field = v.subset_name.clone();
        field.update(cx, |f, cx| f.set_value(String::new(), window, cx));
        self.change_subsets(&key, cx, |state, map_key| {
            state.set_subset(map_key, subset.clone())
        });
        if let Some(v) = self.overviews.get_mut(&key) {
            v.focus = None;
            v.only_matches = false;
            v.subset = Some(name);
        }
        self.reshow(&key, cx);
    }

    pub(super) fn show_subset(&mut self, a: &ShowSubset, _: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        let Some(s) = v.subsets.get(a.index) else {
            return;
        };
        v.subset = Some(s.name.clone());
        v.focus = None;
        v.only_matches = false;
        self.reshow(&key, cx);
    }

    pub(super) fn forget_subset(
        &mut self,
        a: &ForgetSubset,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get(&key) else {
            return;
        };
        let Some(name) = v.subsets.get(a.index).map(|s| s.name.clone()) else {
            return;
        };
        self.change_subsets(&key, cx, |state, map_key| {
            state.forget_subset(map_key, &name)
        });
        if let Some(v) = self.overviews.get_mut(&key)
            && v.subset.as_ref() == Some(&name)
        {
            v.subset = None;
            self.reshow(&key, cx);
        }
        cx.notify();
    }

    /// The subsets changed by `change`: the map's list, and the saved
    /// state when there is a store.
    fn change_subsets(
        &mut self,
        key: &(ConnectionId, String),
        cx: &mut Context<Self>,
        change: impl Fn(&mut crate::storage::store::AppState, &str),
    ) {
        use crate::storage::store::{AppState, Store};
        let map_key = AppState::map_key(key.0, &key.1);
        if let Some(v) = self.overviews.get_mut(key) {
            let mut here = AppState::default();
            here.subsets
                .insert(map_key.clone(), std::mem::take(&mut v.subsets));
            change(&mut here, &map_key);
            v.subsets = here.subsets(&map_key).to_vec();
        }
        let Some(store) = cx.try_global::<Store>().cloned() else {
            return;
        };
        let saved = store.load_state().and_then(|l| {
            let mut state = l.value;
            change(&mut state, &map_key);
            store.save_state(&state)
        });
        if let Err(e) = saved {
            tracing::warn!("map subsets not saved: {e:#}");
        }
    }

    /// The saved subsets' names (tests).
    pub fn overview_subsets(&self) -> Vec<String> {
        self.overview()
            .map(|v| v.subsets.iter().map(|s| s.name.clone()).collect())
            .unwrap_or_default()
    }

    /// Types `name` in the toolbar's Save as subset field (tests).
    pub fn overview_subset_name(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(v) = self.overview() {
            let field = v.subset_name.clone();
            field.update(cx, |f, cx| f.set_value(name.to_string(), window, cx));
        }
    }

    fn save_places(&mut self, key: &(ConnectionId, String), cx: &mut Context<Self>) {
        let Some(v) = self.overviews.get(key) else {
            return;
        };
        let Some(store) = cx.try_global::<crate::storage::store::Store>().cloned() else {
            return;
        };
        let (places, fingerprint) = (v.places.clone(), v.fingerprint);
        let map_key = crate::storage::store::AppState::map_key(key.0, &key.1);
        let saved = store.load_state().and_then(|l| {
            let mut state = l.value;
            state.set_map_places(&map_key, fingerprint, places);
            store.save_state(&state)
        });
        if let Err(e) = saved {
            tracing::warn!("map places not saved: {e:#}");
        }
    }

    pub(super) fn copy_mermaid(&mut self, _: &CopyMermaid, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = self.overview() {
            let text = ov::export::mermaid(&v.shown);
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(super) fn copy_dbml(&mut self, _: &CopyDbml, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = self.overview() {
            let text = ov::export::dbml(&v.shown);
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(super) fn save_map_image(
        &mut self,
        _: &SaveMapImage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(v) = self.overview() else { return };
        if v.layout.is_none() {
            return;
        }
        let dir = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("/"));
        let name = format!("{} map.png", v.database);
        let chosen = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(path))) = chosen.await {
                let _ = this.update(cx, |this, cx| this.save_map_to(path, cx));
            }
        })
        .detach();
    }

    /// The map in front drawn to `path`: PNG, or SVG for a name ending
    /// `.svg`. Drawn off the UI thread; the outcome shows under Export.
    pub fn save_map_to(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get(&key) else {
            return;
        };
        let Some(l) = v.layout.clone() else { return };
        let g = v.shown.clone();
        let p = *Theme::get(cx).palette();
        let as_svg = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
        let written = cx.background_spawn({
            let path = path.clone();
            async move {
                let svg = ov::image::svg(&g, &l, &sizes(), &p);
                let bytes = if as_svg {
                    svg.into_bytes()
                } else {
                    ov::image::png(&svg)?
                };
                std::fs::write(&path, bytes)?;
                anyhow::Ok(())
            }
        });
        cx.spawn(async move |this, cx| {
            let note = match written.await {
                Ok(()) => format!("Saved {}.", path.display()),
                Err(e) => format!("The picture wasn't saved: {e:#}"),
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = this.overviews.get_mut(&key) {
                    v.saved = Some(note);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// What the last Save as Image did (tests).
    pub fn map_saved(&self) -> Option<String> {
        self.overview()?.saved.clone()
    }

    /// The first join path's SQL, built in rt-sql.
    fn join_sql(&self) -> Option<String> {
        let c = self.ws.current()?;
        let d = c.dialect()?;
        let v = self.overview()?;
        let (a, path) = (v.selected?, v.paths.first()?);
        let g = &v.shown;
        let table = |i: usize| c.object_ref(g.nodes[i].schema.as_deref(), &g.nodes[i].name);
        let links: Vec<rt_sql::relations::Link> = path
            .iter()
            .map(|&e| {
                let e = &g.edges[e];
                rt_sql::relations::Link {
                    child: table(e.from),
                    columns: e.columns.clone(),
                    parent: table(e.to),
                    referenced: e.referenced.clone(),
                }
            })
            .collect();
        Some(rt_sql::relations::join(&d, &table(a), &links))
    }

    pub(super) fn copy_join_sql(
        &mut self,
        _: &CopyJoinSql,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(sql) = self.join_sql() {
            cx.write_to_clipboard(ClipboardItem::new_string(sql));
        }
    }

    pub(super) fn open_join_in_sql(
        &mut self,
        _: &OpenJoinInSql,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(sql) = self.join_sql() {
            self.open_sql_tab(None, &sql, window, cx);
        }
    }

    pub(super) fn open_selected_table(
        &mut self,
        _: &OpenSelectedTable,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(v) = self.overview() else { return };
        let Some(n) = v.selected.map(|s| &v.shown.nodes[s]) else {
            return;
        };
        let kind = match n.kind {
            NodeKind::Table => ObjectKind::Table,
            NodeKind::View => ObjectKind::View,
        };
        let tab = ObjectTab::new(kind, n.schema.clone(), n.name.clone());
        self.ws.open_tab(tab);
        cx.notify();
    }

    /// An arrow key: the linked table nearest that way from the selected
    /// one (by the cards' centres).
    pub(super) fn step_on_map(&mut self, a: &StepOnMap, _: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.overview_mut() else { return };
        let (Some(s), Some(l)) = (v.selected, v.layout.clone()) else {
            if let Some(&n) = v.found.first() {
                select_node(v, n);
            }
            cx.notify();
            return;
        };
        let (sx, sy) = l.cards[s].rect.centre();
        let best = v
            .shown
            .edges_of(s)
            .map(|(_, e)| if e.from == s { e.to } else { e.from })
            .filter(|&m| m != s && l.cards[m].shown)
            .filter_map(|m| {
                let (x, y) = l.cards[m].rect.centre();
                let (dx, dy) = (x - sx, y - sy);
                let ahead = match a.dir {
                    0 => -dx,
                    1 => dx,
                    2 => -dy,
                    _ => dy,
                };
                (ahead > 0.0).then_some((dx * dx + dy * dy, m))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, m)| m);
        if let Some(m) = best {
            keep_in_view(v, m);
            self.select_on_map(Some(m), cx);
        }
        cx.notify();
    }

    // The map's input.

    fn map_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        v.map_focus.clone().focus(window, cx);
        let (Some(cam), Some(l)) = (v.camera.get(), v.layout.clone()) else {
            return;
        };
        let b = v.bounds.get();
        let (sx, sy) = (
            f32::from(e.position.x - b.origin.x),
            f32::from(e.position.y - b.origin.y),
        );
        // The minimap, in the bottom right corner.
        if let Some(m) = minimap_rect(v)
            && m.contains(sx, sy)
        {
            v.drag = Some(MapDrag::Minimap);
            minimap_move(v, sx, sy);
            cx.notify();
            return;
        }
        let (mx, my) = cam.to_model(sx, sy);
        v.dragged = false;
        let detail = ov::detail(cam.scale);
        let card = (detail != Detail::Far).then(|| l.card_at(mx, my)).flatten();
        if let Some(i) = card {
            let r = l.cards[i].rect;
            v.drag = Some(MapDrag::Card {
                card: i,
                grab: (mx - r.x, my - r.y),
            });
            if e.click_count >= 2 {
                v.drag = None;
                self.select_on_map(Some(i), cx);
                window.dispatch_action(Box::new(OpenSelectedTable), cx);
            } else if e.modifiers.shift
                && let Some(s) = v.selected.filter(|&s| s != i)
            {
                v.second = Some(i);
                v.paths = v.shown.join_paths(s, i, PATHS);
                v.edge = None;
                cx.notify();
            } else {
                self.select_on_map(Some(i), cx);
            }
            return;
        }
        v.drag = Some(MapDrag::Pan {
            from: e.position,
            offset: cam.offset,
        });
        // A line near the click, else a group, else nothing.
        let hit = metrics::MAP_HIT / cam.scale;
        let line = (detail != Detail::Far)
            .then(|| line_at(&l, mx, my, hit))
            .flatten();
        if let Some(line) = line {
            select_node(v, 0);
            v.selected = None;
            v.edge = Some(l.lines[line].edge);
        } else if let Some(gi) = l.group_at(mx, my) {
            let group = &l.groups[gi];
            if group.collapsed && group.kind == GroupKind::Unlinked {
                v.options.unlinked_open = true;
                v.options.hide_unlinked = false;
                v.drag = None;
                self.reshow(&key, cx);
                return;
            }
            if detail == Detail::Far {
                // A group, clicked far out: zoomed in on it.
                let view = view_size(v);
                let fit = Camera::fit((group.rect.w, group.rect.h), view, metrics::SPACE[6]);
                let scale = fit.scale.clamp(ov::MIDDLE, 1.0);
                v.camera
                    .set(Some(Camera::centre_on(&group.rect, view, scale)));
                v.drag = None;
            }
            v.edge = None;
        } else {
            v.edge = None;
        }
        cx.notify();
    }

    fn map_move(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        if e.pressed_button != Some(MouseButton::Left) {
            v.drag = None;
            return;
        }
        let Some(cam) = v.camera.get() else { return };
        let b = v.bounds.get();
        match v.drag {
            Some(MapDrag::Pan { from, offset }) => {
                let (dx, dy) = (
                    f32::from(e.position.x - from.x),
                    f32::from(e.position.y - from.y),
                );
                let mut c = cam;
                c.offset = (offset.0 + dx, offset.1 + dy);
                v.camera.set(Some(c));
                v.dragged = true;
                cx.notify();
            }
            Some(MapDrag::Card { card, grab }) => {
                let (mx, my) = cam.to_model(
                    f32::from(e.position.x - b.origin.x),
                    f32::from(e.position.y - b.origin.y),
                );
                if let Some(l) = v.layout.as_mut() {
                    let l = Arc::make_mut(l);
                    l.move_card(&v.shown, card, mx - grab.0, my - grab.1, &sizes());
                }
                v.dragged = true;
                cx.notify();
            }
            Some(MapDrag::Minimap) => {
                let (sx, sy) = (
                    f32::from(e.position.x - b.origin.x),
                    f32::from(e.position.y - b.origin.y),
                );
                minimap_move(v, sx, sy);
                cx.notify();
            }
            None => {}
        }
    }

    fn map_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        let drag = v.drag.take();
        if let Some(MapDrag::Card { card, .. }) = drag
            && v.dragged
            && v.focus.is_none()
            && !v.only_matches
            && let Some(l) = &v.layout
        {
            let label = v.shown.nodes[card].label();
            let r = l.cards[card].rect;
            v.places.insert(label, (r.x, r.y));
            self.save_places(&key, cx);
        }
        cx.notify();
    }

    fn map_scroll(&mut self, e: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.overview() else { return };
        let b = v.bounds.get();
        let Some(mut cam) = v.camera.get() else {
            return;
        };
        let d = e.delta.pixel_delta(px(metrics::ROW));
        let (dx, dy) = (f32::from(d.x), f32::from(d.y));
        if e.modifiers.platform || e.modifiers.control {
            let at = (
                f32::from(e.position.x - b.origin.x),
                f32::from(e.position.y - b.origin.y),
            );
            cam.zoom((dy / 200.0).exp(), at);
        } else {
            cam.pan(dx, dy);
        }
        v.camera.set(Some(cam));
        cx.notify();
    }

    fn map_pinch(&mut self, e: &PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.overview() else { return };
        let b = v.bounds.get();
        let Some(mut cam) = v.camera.get() else {
            return;
        };
        let at = (
            f32::from(e.position.x - b.origin.x),
            f32::from(e.position.y - b.origin.y),
        );
        cam.zoom(1.0 + e.delta, at);
        v.camera.set(Some(cam));
        cx.notify();
    }

    // Objects.

    pub(super) fn objects_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.step_list(1, cx);
    }

    pub(super) fn objects_previous(
        &mut self,
        _: &SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_list(-1, cx);
    }

    fn step_list(&mut self, by: isize, cx: &mut Context<Self>) {
        if let Some(v) = self.overview_mut() {
            v.list_row = v.list.step(v.list_row, by);
            if let Some(r) = v.list_row {
                v.list_scroll.scroll_to_item(r, ScrollStrategy::Center);
            }
        }
        self.show_definition(cx);
        cx.notify();
    }

    fn choose_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(v) = self.overview_mut() {
            v.list_row = Some(row);
            v.list_focus.clone().focus(window, cx);
        }
        self.show_definition(cx);
        cx.notify();
    }

    /// The chosen object's definition: read once, then shown highlighted.
    fn show_definition(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        if v.side != Side::Objects {
            return;
        }
        let Some(object) = v.list_row.and_then(|r| v.list.object_ref(r, &v.database)) else {
            v.shown_text = None;
            return;
        };
        if v.shown_text.as_ref().is_some_and(|(o, _)| *o == object) {
            return;
        }
        if v.texts.contains_key(&object) {
            self.pending_text = Some(object);
            return;
        }
        self.read_definition(&key, object, cx);
    }

    fn read_definition(
        &mut self,
        key: &(ConnectionId, String),
        object: ObjectRef,
        cx: &mut Context<Self>,
    ) {
        let Some(v) = self.overviews.get_mut(key) else {
            return;
        };
        if !v.reading.insert(object.clone()) {
            return;
        }
        let Some(handle) = self
            .ws
            .find(key.0)
            .and_then(|i| self.ws.connections[i].handle())
        else {
            return;
        };
        let Some(b) = cx.try_global::<Backend>() else {
            return;
        };
        let events = b.load(handle, CatalogRequest::Definition(object.clone()));
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let text = match catalog(&events).await {
                Ok(CatalogData::Definition(t)) => Ok(t),
                Ok(_) => Err(DbError::ConnectionLost),
                Err(e) => Err(e),
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = this.overviews.get_mut(&key) {
                    v.reading.remove(&object);
                    v.texts.insert(object.clone(), text);
                    this.pending_text = Some(object);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Puts a definition read into a highlighted view (needs the window).
    pub(super) fn ensure_definition_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(object) = self.pending_text.take() else {
            return;
        };
        let Some(v) = self.overview_mut() else { return };
        let chosen = v.list_row.and_then(|r| v.list.object_ref(r, &v.database));
        if chosen.as_ref() != Some(&object) {
            return;
        }
        let Some(Ok(Some(text))) = v.texts.get(&object) else {
            v.shown_text = None;
            return;
        };
        let shown = cut(text);
        let state = sql_editor::state(&shown, None, window, cx);
        if let Some(v) = self.overview_mut() {
            v.shown_text = Some((object, state));
        }
    }

    pub(super) fn copy_definition(
        &mut self,
        _: &CopyDefinition,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(text) = self.chosen_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    pub(super) fn open_definition_in_sql(
        &mut self,
        _: &OpenDefinitionInSql,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(text) = self.chosen_text() {
            self.open_sql_tab(None, &text, window, cx);
        }
    }

    /// The chosen object's whole definition, when read (or the function
    /// tab's).
    fn chosen_text(&self) -> Option<String> {
        if let Some(text) = self.function_text() {
            return Some(text);
        }
        let v = self.overview()?;
        let object = v.list_row.and_then(|r| v.list.object_ref(r, &v.database))?;
        v.texts.get(&object)?.as_ref().ok()?.clone()
    }

    /// Search code: every definition not read yet is read, one at a time,
    /// then all are searched for the filter's text.
    pub(super) fn search_code(&mut self, _: &SearchCode, _: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.overview_key() else {
            return;
        };
        let Some(handle) = self.ws.current().and_then(|c| c.handle()) else {
            return;
        };
        let Some(v) = self.overviews.get_mut(&key) else {
            return;
        };
        if v.searching.is_some() {
            return;
        }
        let todo: Vec<ObjectRef> = v
            .list
            .objects
            .iter()
            .map(|o| objects::reference(o, &v.database))
            .filter(|o| !v.texts.contains_key(o))
            .collect();
        let stop = Rc::new(Cell::new(false));
        v.searching = Some(Searching {
            done: 0,
            total: todo.len(),
            stop: stop.clone(),
        });
        v.side = Side::Objects;
        cx.spawn(async move |this, cx| {
            for object in todo {
                if stop.get() {
                    break;
                }
                let events = cx.update(|cx| {
                    cx.global::<Backend>()
                        .load(handle, CatalogRequest::Definition(object.clone()))
                });
                let text = match catalog(&events).await {
                    Ok(CatalogData::Definition(t)) => Ok(t),
                    Ok(_) => Err(DbError::ConnectionLost),
                    Err(e) => Err(e),
                };
                let lost = matches!(text, Err(DbError::ConnectionLost));
                let _ = this.update(cx, |this, cx| {
                    if let Some(v) = this.overviews.get_mut(&key) {
                        v.texts.insert(object, text);
                        if let Some(s) = v.searching.as_mut() {
                            s.done += 1;
                        }
                        cx.notify();
                    }
                });
                if lost {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if let Some(v) = this.overviews.get_mut(&key) {
                    v.searching = None;
                }
                this.run_search(cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn cancel_search_code(
        &mut self,
        _: &CancelSearchCode,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = self.overview().and_then(|v| v.searching.as_ref()) {
            s.stop.set(true);
        }
        cx.notify();
    }

    /// The texts read so far, searched for the filter's text.
    fn run_search(&mut self, cx: &mut Context<Self>) {
        let Some(v) = self.overview_mut() else { return };
        let query = v.filter.read(cx).value().to_string();
        let texts: HashMap<ObjectRef, Option<String>> = v
            .texts
            .iter()
            .filter_map(|(o, t)| t.as_ref().ok().map(|t| (o.clone(), t.clone())))
            .collect();
        v.results = Some(objects::search(&texts, &query, FOUND_MAX));
        cx.notify();
    }

    fn choose_found(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.overview_mut() else { return };
        let Some(f) = v.results.as_ref().and_then(|r| r.get(i)).cloned() else {
            return;
        };
        let row = v.list.rows.iter().position(|r| match r {
            ListRow::Object(o) => objects::reference(&v.list.objects[*o], &v.database) == f.object,
            ListRow::Section { .. } => false,
        });
        if let Some(row) = row {
            self.choose_row(row, window, cx);
        }
    }

    // Drawing.

    /// The Overview tab's body.
    pub(super) fn overview_body(
        &self,
        v: &OverviewView,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bar = div()
            .flex_none()
            .h(px(metrics::TOOLBAR))
            .px(px(metrics::SPACE[4]))
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[3]))
            .border_b_1()
            .border_color(color(p.hair))
            .bg(color(p.ground))
            .child(crate::components::segmented(
                "overview-side",
                vec![
                    ("Map", v.side == Side::Map, Some(Box::new(ShowMap))),
                    (
                        "Objects",
                        v.side == Side::Objects,
                        Some(Box::new(ShowObjects)),
                    ),
                ],
                p,
            ))
            .child(div().text_color(color(p.muted)).child(summary(v)))
            .child(div().flex_1());
        let bar = match v.side {
            Side::Map => self.map_tools(bar, v, p),
            Side::Objects => self.object_tools(bar, v, p),
        };
        let body = if let Some(e) = &v.failed {
            let (title, hint) = match connect_result::failed(e) {
                connect_result::Note::Failed { title, hint, .. } => (title, hint),
                connect_result::Note::Ok(t) => (t, String::new()),
            };
            error_banner(title, hint, p).into_any_element()
        } else {
            match v.side {
                Side::Map => self.map_body(v, p, cx),
                Side::Objects => self.objects_body(v, p, cx),
            }
        };
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(color(p.panel))
            .child(bar)
            .child(body)
            .into_any_element()
    }

    fn map_tools(&self, bar: Div, v: &OverviewView, p: &Palette) -> Div {
        let focus_on = v.focus.is_some();
        bar.child(
            div().w(px(metrics::FILTER_COLUMN)).child(
                form::field(p)
                    .child(
                        Icon::new(IconName::Search)
                            .size_3p5()
                            .text_color(color(p.muted)),
                    )
                    .child(
                        Input::new(&v.find)
                            .appearance(false)
                            .with_size(Size::XSmall),
                    ),
            ),
        )
        .child(crate::components::segmented(
            "map-filter",
            vec![
                (
                    "Only matches",
                    v.only_matches,
                    Some(Box::new(FilterToMatches)),
                ),
                (
                    "Focus",
                    focus_on,
                    if focus_on {
                        Some(Box::new(ShowWholeDatabase) as Box<dyn Action>)
                    } else if v.selected.is_some() {
                        Some(Box::new(FocusSelected))
                    } else {
                        None
                    },
                ),
            ],
            p,
        ))
        .when(focus_on, |d| {
            d.child(crate::components::segmented(
                "map-hops",
                (1..=3u8)
                    .map(|h| {
                        (
                            ["1", "2", "3"][h as usize - 1],
                            v.hops == h,
                            Some(Box::new(FocusHops { hops: h }) as Box<dyn Action>),
                        )
                    })
                    .collect(),
                p,
            ))
        })
        .when(v.focus.is_some() || v.only_matches, |d| {
            d.child(
                div().w(px(metrics::FILTER_COLUMN)).child(
                    form::field(p)
                        .child(
                            Icon::new(IconName::Plus)
                                .size_3p5()
                                .text_color(color(p.muted)),
                        )
                        .child(
                            Input::new(&v.subset_name)
                                .appearance(false)
                                .with_size(Size::XSmall),
                        ),
                ),
            )
        })
        .child(crate::components::segmented(
            "map-links",
            vec![
                ("Inferred", v.inferred, Some(Box::new(ToggleInferredLinks))),
                (
                    "Unlinked",
                    !v.options.hide_unlinked,
                    Some(Box::new(ToggleUnlinked)),
                ),
            ],
            p,
        ))
        .child(button(
            "zoom-fit",
            "Fit",
            Some(IconName::Maximize),
            ButtonKind::Ghost,
            Box::new(ZoomToFit),
            p,
        ))
    }

    fn object_tools(&self, bar: Div, v: &OverviewView, p: &Palette) -> Div {
        let bar = bar.child(
            div().w(px(metrics::FILTER_COLUMN)).child(
                form::field(p)
                    .child(
                        Icon::new(IconName::Search)
                            .size_3p5()
                            .text_color(color(p.muted)),
                    )
                    .child(
                        Input::new(&v.filter)
                            .appearance(false)
                            .with_size(Size::XSmall),
                    ),
            ),
        );
        match &v.searching {
            Some(s) => bar
                .child(
                    div()
                        .text_color(color(p.muted))
                        .child(format!("Reading {} of {}", s.done, s.total)),
                )
                .child(button(
                    "cancel-search",
                    "Cancel",
                    Some(IconName::CircleStop),
                    ButtonKind::Ghost,
                    Box::new(CancelSearchCode),
                    p,
                )),
            None => bar.child(button(
                "search-code",
                "Search Code",
                Some(IconName::Search),
                ButtonKind::Ghost,
                Box::new(SearchCode),
                p,
            )),
        }
    }

    fn map_body(&self, v: &OverviewView, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(l) = v.layout.clone() else {
            return div()
                .flex_1()
                .pt(px(metrics::SPACE[6]))
                .child(skeleton_bars(p))
                .into_any_element();
        };
        if l.cards.is_empty() {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .child(empty_state(
                    "No tables",
                    "This database has no tables or views.",
                    p,
                ))
                .into_any_element();
        }
        let panel = self.map_panel(v, &l, p);
        let scene = Scene {
            graph: v.shown.clone(),
            layout: l,
            camera: v.camera.clone(),
            selected: v.selected,
            second: v.second,
            edge: v.edge,
            path: v.paths.first().cloned().unwrap_or_default(),
            found: v.found.iter().take(1).copied().collect(),
            names_up_to: crate::storage::settings::current(cx).overview_names_up_to,
            palette: *p,
            bounds: v.bounds.clone(),
        };
        let canvas = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| scene.paint(bounds, window, cx),
        )
        .size_full();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(
                div()
                    .id("overview-map")
                    .key_context(MAP)
                    .track_focus(&v.map_focus)
                    .on_action(cx.listener(Self::step_on_map))
                    .on_action(cx.listener(Self::open_selected_table))
                    .on_action(cx.listener(Self::zoom_in))
                    .on_action(cx.listener(Self::zoom_out))
                    .on_action(cx.listener(Self::zoom_to_fit))
                    .on_action(cx.listener(Self::find_on_map))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .relative()
                    .overflow_hidden()
                    .bg(color(p.ground))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::map_down))
                    .on_mouse_move(cx.listener(Self::map_move))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::map_up))
                    .on_scroll(cx.listener(Self::map_scroll))
                    .on_pinch(cx.listener(Self::map_pinch))
                    .child(canvas),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(metrics::MAP_PANEL))
                    .h_full()
                    .border_l_1()
                    .border_color(color(p.rule))
                    .bg(color(p.panel))
                    .child(panel),
            )
            .into_any_element()
    }

    /// The side panel: the selected table, line, or join; else the key.
    fn map_panel(&self, v: &OverviewView, l: &Layout, p: &Palette) -> AnyElement {
        let g = &v.shown;
        let title = |t: String| {
            div()
                .font(fonts::ui(FontWeight::BOLD))
                .text_size(px(type_scale::PANEL_TITLE))
                .text_color(color(p.ink))
                .child(t)
        };
        let muted = |t: String| div().text_color(color(p.muted)).child(t);
        let mut col = div()
            .id("map-panel")
            .size_full()
            .overflow_y_scroll()
            .p(px(metrics::SPACE[5]))
            .flex()
            .flex_col()
            .gap(px(metrics::SPACE[2]));
        if let (Some(a), Some(b)) = (v.selected, v.second) {
            col = col
                .child(title(format!("{} → {}", g.nodes[a].name, g.nodes[b].name)))
                .child(group_label("Join", None, p));
            if v.paths.is_empty() {
                return col
                    .child(muted("No chain of keys links these two tables.".into()))
                    .into_any_element();
            }
            for (k, path) in v.paths.iter().enumerate() {
                let mut at = a;
                let steps: Vec<String> = path
                    .iter()
                    .map(|&e| {
                        let e = &g.edges[e];
                        at = if e.from == at { e.to } else { e.from };
                        g.nodes[at].name.clone()
                    })
                    .collect();
                col = col.child(
                    div()
                        .text_color(color(if k == 0 { p.ink } else { p.muted }))
                        .child(format!("{} → {}", g.nodes[a].name, steps.join(" → "))),
                );
            }
            return col
                .child(
                    div()
                        .flex()
                        .gap(px(metrics::SPACE[2]))
                        .child(button(
                            "copy-join",
                            "Copy JOIN",
                            Some(IconName::Copy),
                            ButtonKind::Ghost,
                            Box::new(CopyJoinSql),
                            p,
                        ))
                        .child(button(
                            "join-sql-tab",
                            "Open in SQL",
                            Some(IconName::FileCode),
                            ButtonKind::Ghost,
                            Box::new(OpenJoinInSql),
                            p,
                        )),
                )
                .into_any_element();
        }
        if let Some(e) = v.edge {
            let edge = &g.edges[e];
            col = col
                .child(title(format!(
                    "{} → {}",
                    g.nodes[edge.from].name, g.nodes[edge.to].name
                )))
                .child(group_label(
                    match edge.kind {
                        EdgeKind::Foreign => "Foreign key",
                        EdgeKind::View => "View reads",
                        EdgeKind::Inferred => "Inferred link",
                    },
                    None,
                    p,
                ))
                .children(edge.name.clone().map(&muted));
            for line in g.meaning(e) {
                col = col.child(div().text_color(color(p.ink)).child(line));
            }
            return col.into_any_element();
        }
        let Some(s) = v.selected else {
            col = col
                .child(title(v.database.clone()))
                .child(muted(
                    "Click a table to see its links. ⇧-click a second to see how to join them."
                        .into(),
                ))
                .child(group_label("Lines", None, p))
                .child(legend("Foreign key", p.line, p))
                .child(legend("On delete cascade", p.warn, p))
                .child(legend("View reads a table", p.teal, p))
                .child(legend("Inferred from a column name", p.faint, p))
                .when(!v.subsets.is_empty(), |d| {
                    d.child(group_label("Subsets", None, p)).children(
                        v.subsets.iter().enumerate().map(|(i, s)| {
                            subset_line(i, &s.name, v.subset.as_ref() == Some(&s.name), p)
                        }),
                    )
                })
                .child(group_label("Export", None, p))
                .child(
                    div()
                        .flex()
                        .gap(px(metrics::SPACE[2]))
                        .child(button(
                            "copy-mermaid",
                            "Mermaid",
                            Some(IconName::Copy),
                            ButtonKind::Ghost,
                            Box::new(CopyMermaid),
                            p,
                        ))
                        .child(button(
                            "copy-dbml",
                            "DBML",
                            Some(IconName::Copy),
                            ButtonKind::Ghost,
                            Box::new(CopyDbml),
                            p,
                        ))
                        .child(button(
                            "save-map-image",
                            "Image…",
                            Some(IconName::ArrowDown),
                            ButtonKind::Ghost,
                            Box::new(SaveMapImage),
                            p,
                        )),
                )
                .children(v.saved.clone().map(&muted))
                .child(button(
                    "tidy-map",
                    "Tidy",
                    None,
                    ButtonKind::Ghost,
                    Box::new(TidyMap),
                    p,
                ));
            return col.into_any_element();
        };
        let n = &g.nodes[s];
        col = col
            .child(title(n.label()))
            .child(muted(match (n.kind, n.rows) {
                (NodeKind::View, _) => "View".into(),
                (NodeKind::Table, Some(r)) => {
                    format!("Table, about {}", crate::model::text::plural(r, "row"))
                }
                (NodeKind::Table, None) => "Table".into(),
            }))
            .when(l.cards[s].hub, |d| {
                d.child(muted(
                    "Shared: many tables point here, so their lines end in a short stub.".into(),
                ))
            });
        let out: Vec<usize> = g
            .edges_of(s)
            .filter(|(_, e)| e.from == s)
            .map(|(i, _)| i)
            .collect();
        let into: Vec<usize> = g
            .edges_of(s)
            .filter(|(_, e)| e.to == s && e.from != s)
            .map(|(i, _)| i)
            .collect();
        let line = |i: usize, other: usize| {
            let e = &g.edges[i];
            let mark = match e.kind {
                EdgeKind::Foreign if e.cascades() => " · cascade",
                EdgeKind::Inferred => " · inferred",
                _ => "",
            };
            let index = if e.kind == EdgeKind::Foreign && !e.indexed {
                " · no index"
            } else {
                ""
            };
            div().text_color(color(p.ink)).child(format!(
                "{} ({}){mark}{index}",
                g.nodes[other].name,
                e.columns.join(", ")
            ))
        };
        if !out.is_empty() {
            col = col.child(group_label("Refers to", Some(out.len()), p));
            for i in out {
                let e = &g.edges[i];
                col = col.child(if e.kind == EdgeKind::View {
                    div()
                        .text_color(color(p.ink))
                        .child(g.nodes[e.to].name.clone())
                } else {
                    line(i, e.to)
                });
            }
        }
        if !into.is_empty() {
            col = col.child(group_label("Referred to by", Some(into.len()), p));
            for i in into {
                let e = &g.edges[i];
                col = col.child(if e.kind == EdgeKind::View {
                    div()
                        .text_color(color(p.ink))
                        .child(format!("{} (view)", g.nodes[e.from].name))
                } else {
                    line(i, e.from)
                });
            }
        }
        let unindexed = g
            .edges
            .iter()
            .filter(|e| e.from == s && e.kind == EdgeKind::Foreign && !e.indexed)
            .count();
        if unindexed > 0 {
            col = col.child(div().text_color(color(p.warn)).child(format!(
                "{} without an index: deleting from the table it points at reads all of {}.",
                crate::model::text::plural(unindexed as u64, "key"),
                n.name
            )));
        }
        col.child(
            div()
                .flex()
                .gap(px(metrics::SPACE[2]))
                .child(button(
                    "open-selected",
                    label::OPEN,
                    None,
                    ButtonKind::Ghost,
                    Box::new(OpenSelectedTable),
                    p,
                ))
                .child(button(
                    "focus-selected",
                    "Focus",
                    None,
                    ButtonKind::Ghost,
                    Box::new(FocusSelected),
                    p,
                )),
        )
        .into_any_element()
    }

    fn objects_body(&self, v: &OverviewView, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let list = if v.list.objects.is_empty() && !v.loading {
            div()
                .p(px(metrics::SPACE[5]))
                .text_color(color(p.muted))
                .child("No views, triggers, functions or procedures")
                .into_any_element()
        } else {
            uniform_list(
                "overview-objects",
                v.list.rows.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    let p = Theme::get(cx).palette();
                    range.map(|r| this.object_row(r, p, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&v.list_scroll)
            .flex_1()
            .into_any_element()
        };
        let right: AnyElement = match &v.results {
            Some(found) => self.found_list(found, p, cx),
            None => self.definition(v, p),
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(
                div()
                    .id("object-list")
                    .key_context(OBJECT_LIST)
                    .track_focus(&v.list_focus)
                    .on_action(cx.listener(Self::objects_next))
                    .on_action(cx.listener(Self::objects_previous))
                    .flex_none()
                    .w(px(metrics::OBJECT_LIST))
                    .h_full()
                    .flex()
                    .flex_col()
                    .bg(color(p.side))
                    .border_r_1()
                    .border_color(color(p.rule))
                    .child(list),
            )
            .child(right)
            .into_any_element()
    }

    fn object_row(&self, r: usize, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let row = div()
            .id(("overview-object", r))
            .w_full()
            .h(px(metrics::ROW))
            .flex()
            .items_center();
        let Some(v) = self.overview() else {
            return row.into_any_element();
        };
        match v.list.rows.get(r) {
            None => row.into_any_element(),
            Some(ListRow::Section { section, count }) => row
                .child(
                    group_label(section.title(), Some(*count), p)
                        .w_full()
                        .pt_0()
                        .pb_0(),
                )
                .into_any_element(),
            Some(ListRow::Object(i)) => {
                let o = &v.list.objects[*i];
                let on = v.list_row == Some(r);
                row.px(px(metrics::SPACE[5]))
                    .gap(px(metrics::SPACE[2]))
                    .cursor_pointer()
                    .when(on, |d| d.bg(color(p.sel)).font(fonts::ui(FontWeight::BOLD)))
                    .hover(|s| s.bg(color(p.sel)))
                    .child(div().min_w_0().truncate().child(match &o.schema {
                        Some(s) if v.full.nodes.iter().any(|n| n.schema.as_deref() != Some(s)) => {
                            format!("{s}.{}", o.name)
                        }
                        _ => o.name.clone(),
                    }))
                    .when_some(o.table.clone(), |d, t| {
                        d.child(
                            div()
                                .flex_none()
                                .text_color(color(p.faint))
                                .child(format!("on {t}")),
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(v) = this.overview_mut() {
                            v.results = None;
                        }
                        this.choose_row(r, window, cx)
                    }))
                    .into_any_element()
            }
        }
    }

    fn definition(&self, v: &OverviewView, p: &Palette) -> AnyElement {
        let base = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(color(p.panel));
        let Some(object) = v.list_row.and_then(|r| v.list.object_ref(r, &v.database)) else {
            return base
                .child(empty_state(
                    "Nothing chosen",
                    "Choose a view, trigger or function.",
                    p,
                ))
                .into_any_element();
        };
        let head = div()
            .flex_none()
            .px(px(metrics::SPACE[5]))
            .py(px(metrics::SPACE[3]))
            .flex()
            .items_center()
            .gap(px(metrics::SPACE[2]))
            .border_b_1()
            .border_color(color(p.hair))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font(fonts::ui(FontWeight::BOLD))
                    .child(object.name.clone()),
            );
        let used_by = self.used_by(v, &object);
        let body: AnyElement = match v.texts.get(&object) {
            None => div()
                .p(px(metrics::SPACE[5]))
                .text_color(color(p.muted))
                .child("Reading the definition…")
                .into_any_element(),
            Some(Err(e)) => {
                let (title, hint) = match connect_result::failed(e) {
                    connect_result::Note::Failed { title, hint, .. } => (title, hint),
                    connect_result::Note::Ok(t) => (t, String::new()),
                };
                error_banner(title, hint, p).into_any_element()
            }
            Some(Ok(None)) => div()
                .p(px(metrics::SPACE[5]))
                .text_color(color(p.muted))
                .child("The server has no definition to show (built in, or not readable).")
                .into_any_element(),
            Some(Ok(Some(text))) => {
                let cut_note = (text.len() > SHOWN_MAX).then(|| {
                    div()
                        .px(px(metrics::SPACE[5]))
                        .text_color(color(p.warn))
                        .child("Over 1 MB: the start is shown. Copy takes it all.")
                });
                let editor = v
                    .shown_text
                    .as_ref()
                    .filter(|(o, _)| *o == object)
                    .map(|(_, e)| e.clone());
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .children(cut_note)
                    .child(div().flex_1().min_h_0().children(editor.map(|e| {
                        sql_editor::read_only(&e, type_scale::CODE_DDL as u8).into_any_element()
                    })))
                    .into_any_element()
            }
        };
        let has_text = matches!(v.texts.get(&object), Some(Ok(Some(_))));
        base.child(head.when(has_text, |d| {
            d.child(button(
                "copy-definition",
                "Copy All",
                Some(IconName::Copy),
                ButtonKind::Ghost,
                Box::new(CopyDefinition),
                p,
            ))
            .child(button(
                "definition-sql",
                "Open in SQL",
                Some(IconName::FileCode),
                ButtonKind::Ghost,
                Box::new(OpenDefinitionInSql),
                p,
            ))
        }))
        .children((!used_by.is_empty()).then(|| {
            div()
                .flex_none()
                .px(px(metrics::SPACE[5]))
                .py(px(metrics::SPACE[1]))
                .text_color(color(p.muted))
                .child(used_by)
        }))
        .child(body)
        .into_any_element()
    }

    /// "Used by": a function's triggers (from the texts read), a view's
    /// readers and what it reads, a trigger's table.
    fn used_by(&self, v: &OverviewView, object: &ObjectRef) -> String {
        match object.kind {
            rt_core::ObjectKind::Function | rt_core::ObjectKind::Procedure => {
                let texts: HashMap<ObjectRef, Option<String>> = v
                    .texts
                    .iter()
                    .filter_map(|(o, t)| t.as_ref().ok().map(|t| (o.clone(), t.clone())))
                    .collect();
                let callers = objects::callers(&object.name, &texts);
                if callers.is_empty() {
                    String::new()
                } else {
                    format!("Called by triggers: {}", callers.join(", "))
                }
            }
            rt_core::ObjectKind::View | rt_core::ObjectKind::MaterializedView => {
                let g = &v.full;
                let Some(n) = g.find(&(object.schema.clone(), object.name.clone())) else {
                    return String::new();
                };
                let reads: Vec<&str> = g
                    .edges
                    .iter()
                    .filter(|e| e.from == n && e.kind == EdgeKind::View)
                    .map(|e| g.nodes[e.to].name.as_str())
                    .collect();
                let read_by: Vec<&str> = g
                    .edges
                    .iter()
                    .filter(|e| e.to == n && e.kind == EdgeKind::View)
                    .map(|e| g.nodes[e.from].name.as_str())
                    .collect();
                let mut out = Vec::new();
                if !reads.is_empty() {
                    out.push(format!("Reads {}", reads.join(", ")));
                }
                if !read_by.is_empty() {
                    out.push(format!("read by {}", read_by.join(", ")));
                }
                out.join("; ")
            }
            rt_core::ObjectKind::Trigger => object
                .table
                .as_ref()
                .map(|t| format!("On {t}"))
                .unwrap_or_default(),
            rt_core::ObjectKind::Table => String::new(),
        }
    }

    fn found_list(&self, found: &[Found], p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let head = div()
            .flex_none()
            .px(px(metrics::SPACE[5]))
            .py(px(metrics::SPACE[3]))
            .border_b_1()
            .border_color(color(p.hair))
            .font(fonts::ui(FontWeight::BOLD))
            .child(if found.len() >= FOUND_MAX {
                format!("The first {FOUND_MAX} matching lines")
            } else {
                crate::model::text::plural(found.len() as u64, "matching line")
            });
        let rows = found.iter().enumerate().map(|(i, f)| {
            div()
                .id(("found", i))
                .px(px(metrics::SPACE[5]))
                .py(px(metrics::NUDGE))
                .cursor_pointer()
                .hover(|s| s.bg(color(p.sel)))
                .flex()
                .gap(px(metrics::SPACE[2]))
                .child(
                    div()
                        .flex_none()
                        .font(fonts::ui(FontWeight::BOLD))
                        .child(format!("{}:{}", f.object.name, f.line)),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font(fonts::mono(FontWeight::NORMAL))
                        .text_color(color(p.muted))
                        .child(f.text.clone()),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(v) = this.overview_mut() {
                        v.results = None;
                    }
                    this.choose_found(i, window, cx)
                }))
        });
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(head)
            .child(
                div()
                    .id("found-lines")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .into_any_element()
    }
}

/// Selects node `n`, clearing a join and a line.
fn select_node(v: &mut OverviewView, n: usize) {
    v.selected = Some(n);
    v.second = None;
    v.edge = None;
    v.paths.clear();
}

fn view_size(v: &OverviewView) -> (f32, f32) {
    let b = v.bounds.get();
    (
        f32::from(b.size.width).max(1.0),
        f32::from(b.size.height).max(1.0),
    )
}

/// Node `n` in the middle, at least at middle zoom.
fn centre_on(v: &mut OverviewView, n: usize) {
    let Some(l) = &v.layout else { return };
    let scale = v.camera.get().map_or(1.0, |c| c.scale).max(ov::NEAR);
    v.camera.set(Some(Camera::centre_on(
        &l.cards[n].rect,
        view_size(v),
        scale,
    )));
}

/// Node `n` brought into view if it is out of it.
fn keep_in_view(v: &mut OverviewView, n: usize) {
    let (Some(l), Some(cam)) = (&v.layout, v.camera.get()) else {
        return;
    };
    let seen = cam.visible(view_size(v));
    let r = l.cards[n].rect;
    if !(seen.contains(r.x, r.y) && seen.contains(r.right(), r.bottom())) {
        v.camera
            .set(Some(Camera::centre_on(&r, view_size(v), cam.scale)));
    }
}

/// The minimap's place on the canvas, when the map is bigger than the
/// window.
fn minimap_rect(v: &OverviewView) -> Option<MapRect> {
    let (l, cam) = (v.layout.as_ref()?, v.camera.get()?);
    let (w, h) = view_size(v);
    let (mw, mh) = metrics::MINIMAP;
    let bigger = l.size.0 * cam.scale > w || l.size.1 * cam.scale > h;
    (bigger && w > mw * 2.0 && h > mh * 2.0).then(|| MapRect {
        x: w - mw - metrics::SPACE[4],
        y: h - mh - metrics::SPACE[4],
        w: mw,
        h: mh,
    })
}

/// The minimap's scale and inset for the whole map.
fn minimap_fit(l: &Layout, m: &MapRect) -> (f32, f32, f32) {
    let s = (m.w / l.size.0.max(1.0)).min(m.h / l.size.1.max(1.0));
    (
        s,
        m.x + (m.w - l.size.0 * s) / 2.0,
        m.y + (m.h - l.size.1 * s) / 2.0,
    )
}

/// A press or drag on the minimap centres the map there.
fn minimap_move(v: &mut OverviewView, sx: f32, sy: f32) {
    let (Some(m), Some(l), Some(cam)) = (minimap_rect(v), v.layout.clone(), v.camera.get()) else {
        return;
    };
    let (s, ox, oy) = minimap_fit(&l, &m);
    let (mx, my) = ((sx - ox) / s, (sy - oy) / s);
    let at = MapRect {
        x: mx,
        y: my,
        w: 0.0,
        h: 0.0,
    };
    v.camera
        .set(Some(Camera::centre_on(&at, view_size(v), cam.scale)));
}

/// The line whose segment passes within `hit` of the point.
fn line_at(l: &Layout, x: f32, y: f32, hit: f32) -> Option<usize> {
    let probe = MapRect {
        x: x - hit,
        y: y - hit,
        w: hit * 2.0,
        h: hit * 2.0,
    };
    l.index
        .lines(&probe)
        .into_iter()
        .filter_map(|i| {
            let d = l.lines[i]
                .points
                .windows(2)
                .map(|w| segment_distance((x, y), w[0], w[1]))
                .fold(f32::MAX, f32::min);
            (d <= hit).then_some((d, i))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, i)| i)
}

fn segment_distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx * dx + dy * dy;
    let t = if len == 0.0 {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len).clamp(0.0, 1.0)
    };
    let (cx, cy) = (a.0 + t * dx, a.1 + t * dy);
    ((p.0 - cx).powi(2) + (p.1 - cy).powi(2)).sqrt()
}

/// The tab bar's words: what the map holds.
fn summary(v: &OverviewView) -> String {
    if v.loading && v.layout.is_none() {
        return "Reading the database…".into();
    }
    let tables = v
        .shown
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Table)
        .count();
    let views = v.shown.nodes.len() - tables;
    let keys = v
        .shown
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Foreign)
        .count();
    let mut out = format!(
        "{}, {}, {}",
        crate::model::text::plural(tables as u64, "table"),
        crate::model::text::plural(views as u64, "view"),
        crate::model::text::plural(keys as u64, "key"),
    );
    if v.part() {
        out = format!("{out} of {}", v.full.nodes.len());
    }
    if let Some(name) = &v.subset {
        out = format!("{name}: {out}");
    }
    out
}

/// A saved subset in the side panel: a click shows it, the mark after it
/// forgets it.
fn subset_line(index: usize, name: &str, shown: bool, p: &Palette) -> Stateful<Div> {
    div()
        .id(("map-subset", index))
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[1]))
        .cursor_pointer()
        .text_color(color(if shown { p.focus } else { p.ink }))
        .when(shown, |d| d.font(fonts::ui(FontWeight::BOLD)))
        .hover(|d| d.text_color(color(p.focus)))
        .on_click(move |_, window, cx| {
            window.dispatch_action(Box::new(ShowSubset { index }), cx);
        })
        .child(div().flex_1().min_w_0().truncate().child(name.to_string()))
        .child(
            div()
                .id(("map-subset-forget", index))
                .text_color(color(p.faint))
                .hover(|d| d.text_color(color(p.ink)))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    window.dispatch_action(Box::new(ForgetSubset { index }), cx);
                })
                .child(Icon::new(IconName::Close).size_3()),
        )
}

/// A line's colour in the panel's key.
fn legend(name: &'static str, ink: u32, p: &Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(metrics::SPACE[2]))
        .child(
            div()
                .w(px(metrics::SPACE[6]))
                .h(px(metrics::FRAME))
                .bg(color(ink)),
        )
        .child(div().text_color(color(p.ink)).child(name))
}

/// The start of a text too long to show whole.
fn cut(text: &str) -> String {
    if text.len() <= SHOWN_MAX {
        return text.to_string();
    }
    let mut end = SHOWN_MAX;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// What one frame of the map draws, moved into the canvas.
struct Scene {
    graph: Arc<Graph>,
    layout: Arc<Layout>,
    camera: Rc<Cell<Option<Camera>>>,
    selected: Option<usize>,
    second: Option<usize>,
    edge: Option<usize>,
    path: Vec<usize>,
    found: Vec<usize>,
    names_up_to: usize,
    palette: Palette,
    bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl Scene {
    fn paint(self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        self.bounds.set(bounds);
        let view = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let l = &self.layout;
        let g = &self.graph;
        let p = &self.palette;
        // The first frame: where it opens.
        // The first frame knows the window's size: the map opens there.
        let cam = match self.camera.get() {
            Some(c) => c,
            None => {
                let c = ov::opening(l, view, g.nodes.len(), self.names_up_to);
                self.camera.set(Some(c));
                c
            }
        };
        let o = bounds.origin;
        let at = |x: f32, y: f32| {
            let (sx, sy) = cam.to_screen(x, y);
            point(o.x + px(sx), o.y + px(sy))
        };
        let rect =
            |r: &MapRect| Bounds::new(at(r.x, r.y), size(px(r.w * cam.scale), px(r.h * cam.scale)));
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            let seen = cam.visible(view);
            let detail = ov::detail(cam.scale);
            // Schema areas.
            for a in &l.areas {
                if !a.rect.intersects(&seen) {
                    continue;
                }
                window.paint_quad(outline(rect(&a.rect), color(p.rule), BorderStyle::Dashed));
                text(
                    window,
                    cx,
                    &a.schema,
                    at(a.rect.x + 6.0, a.rect.y + 4.0),
                    type_scale::GROUP_LABEL,
                    p.muted,
                    true,
                );
            }
            // Groups: frames, or blocks far out.
            for gr in &l.groups {
                if !gr.rect.intersects(&seen) {
                    continue;
                }
                let r = rect(&gr.rect);
                if detail == Detail::Far || gr.collapsed {
                    window.paint_quad(quad(
                        r,
                        px(metrics::RADIUS),
                        color(p.raised),
                        px(1.0),
                        color(p.rule),
                        BorderStyle::Solid,
                    ));
                } else {
                    window.paint_quad(outline(r, color(p.hair), BorderStyle::Solid));
                }
                let name = if gr.collapsed {
                    format!("{} — click to show", gr.name)
                } else {
                    gr.name.clone()
                };
                let size = if detail == Detail::Far {
                    type_scale::BODY
                } else {
                    (type_scale::GROUP_LABEL * cam.scale).max(type_scale::BLOCK_LABEL)
                };
                if f32::from(r.size.width) > 40.0 {
                    text(
                        window,
                        cx,
                        &fit(&name, f32::from(r.size.width) - 8.0, size),
                        point(r.origin.x + px(4.0), r.origin.y + px(3.0)),
                        size,
                        p.muted,
                        true,
                    );
                }
            }
            // Lines between groups, far out.
            if detail == Detail::Far {
                for b in &l.bundles {
                    let (ax, ay) = l.groups[b.a].rect.centre();
                    let (bx, by) = l.groups[b.b].rect.centre();
                    let width = 1.0 + ((b.keys + b.views) as f32).log2().max(0.0);
                    let mut path = PathBuilder::stroke(px(width));
                    path.move_to(at(ax, ay));
                    path.line_to(at(bx, by));
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color(if b.keys == 0 { p.teal } else { p.line }));
                    }
                }
                for (i, c) in l.cards.iter().enumerate() {
                    if !c.shown || !c.rect.intersects(&seen) {
                        continue;
                    }
                    let ink = match g.nodes[i].kind {
                        NodeKind::View => p.teal,
                        NodeKind::Table => p.line,
                    };
                    let mut fill: Hsla = color(ink).into();
                    fill.a = if g.nodes[i].rows == Some(0) {
                        0.15
                    } else {
                        0.45
                    };
                    window.paint_quad(gpui_kit::fill(rect(&c.rect), fill));
                }
                self.highlights(window, &rect, l);
                return;
            }
            // Lines.
            let related = |e: usize| {
                let edge = &g.edges[e];
                self.selected
                    .is_some_and(|s| edge.from == s || edge.to == s)
            };
            for i in l.index.lines(&seen) {
                let line = &l.lines[i];
                let e = &g.edges[line.edge];
                let on_path = self.path.contains(&line.edge);
                let chosen = self.edge == Some(line.edge);
                let (ink, dash) = match e.kind {
                    EdgeKind::View => (p.teal, Some(4.0)),
                    EdgeKind::Inferred => (p.faint, Some(2.0)),
                    EdgeKind::Foreign if e.cascades() => (p.warn, None),
                    EdgeKind::Foreign => (p.line, None),
                };
                let ink = if on_path {
                    p.ok
                } else if chosen || related(line.edge) {
                    p.focus
                } else {
                    ink
                };
                let width = if on_path || chosen || related(line.edge) {
                    2.0
                } else {
                    1.0
                };
                let mut path = PathBuilder::stroke(px(width));
                if let Some(d) = dash {
                    path = path.dash_array(&[px(d * 2.0), px(d)]);
                }
                for (k, &(x, y)) in line.points.iter().enumerate() {
                    if k == 0 {
                        path.move_to(at(x, y));
                    } else {
                        path.line_to(at(x, y));
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, color(ink));
                }
                if line.stub
                    && let Some(&(x, y)) = line.points.last()
                {
                    let size = (type_scale::BLOCK_LABEL * cam.scale).max(9.0);
                    let label = format!("→ {}", g.nodes[e.to].name);
                    let left = line.points[0].0 > x;
                    let tx = if left {
                        x - label.len() as f32 * size * 0.6 / cam.scale
                    } else {
                        x + 2.0
                    };
                    text(
                        window,
                        cx,
                        &label,
                        at(tx, y - size / cam.scale / 2.0),
                        size,
                        p.muted,
                        false,
                    );
                }
                // Ends, near in: how many on each side.
                if detail == Detail::Near
                    && e.kind != EdgeKind::View
                    && line.points.len() >= 2
                    && !line.stub
                {
                    let size = type_scale::DELTA;
                    let (cx0, cy0) = line.points[0];
                    let (px1, py1) = line.points[line.points.len() - 1];
                    let child = if e.one_to_one { "0..1" } else { "*" };
                    let parent = if e.optional { "0..1" } else { "1" };
                    let dir0 = if line.points[1].0 >= cx0 { 3.0 } else { -14.0 };
                    let dir1 = if line.points[line.points.len() - 2].0 <= px1 {
                        -16.0
                    } else {
                        3.0
                    };
                    text(
                        window,
                        cx,
                        child,
                        at(cx0 + dir0, cy0 - 12.0),
                        size,
                        p.muted,
                        false,
                    );
                    text(
                        window,
                        cx,
                        parent,
                        at(px1 + dir1, py1 - 12.0),
                        size,
                        p.muted,
                        false,
                    );
                }
            }
            // A selected hub's lines in full (they are stubs otherwise).
            if let Some(s) = self.selected.filter(|&s| l.cards[s].hub) {
                for e in g.edges.iter().filter(|e| e.to == s && e.from != s) {
                    let (a, b) = (l.cards[e.from].rect, l.cards[s].rect);
                    if !l.cards[e.from].shown {
                        continue;
                    }
                    let (ax, ay) = a.centre();
                    let (bx, by) = b.centre();
                    let mut path = PathBuilder::stroke(px(1.5));
                    path.move_to(at(ax, ay));
                    path.line_to(at(ax, by));
                    path.line_to(at(bx, by));
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color(p.focus));
                    }
                }
            }
            // Cards.
            for i in l.index.cards(&seen) {
                let c = &l.cards[i];
                if !c.shown {
                    continue;
                }
                let n = &g.nodes[i];
                let r = rect(&c.rect);
                let empty = n.rows == Some(0);
                let view = n.kind == NodeKind::View;
                let border = if view { p.teal } else { p.rule };
                window.paint_quad(quad(
                    r,
                    px(metrics::RADIUS),
                    color(if self.found.contains(&i) {
                        p.sel
                    } else {
                        p.panel
                    }),
                    px(1.0),
                    color(border),
                    if view {
                        BorderStyle::Dashed
                    } else {
                        BorderStyle::Solid
                    },
                ));
                let header_h = sizes().header * cam.scale;
                let name_size =
                    (type_scale::BODY * cam.scale).clamp(type_scale::BLOCK_LABEL, type_scale::BODY);
                let width = f32::from(r.size.width) - 8.0;
                let ink = if empty { p.faint } else { p.ink };
                let ny = r.origin.y + px(((header_h - name_size * 1.25) / 2.0).max(0.0));
                text(
                    window,
                    cx,
                    &fit(&n.name, width, name_size),
                    point(r.origin.x + px(4.0), ny),
                    name_size,
                    ink,
                    true,
                );
                if detail == Detail::Near {
                    if let Some(rows) = n.rows {
                        let label = crate::model::text::thousands(rows);
                        let w = label.len() as f32 * type_scale::DELTA * 0.62;
                        text(
                            window,
                            cx,
                            &label,
                            point(
                                r.origin.x + px(f32::from(r.size.width) - w - 4.0),
                                r.origin.y + px(2.0),
                            ),
                            type_scale::DELTA,
                            p.faint,
                            false,
                        );
                    }
                    window.paint_quad(gpui_kit::fill(
                        Bounds::new(
                            point(r.origin.x, r.origin.y + px(header_h)),
                            size(r.size.width, px(1.0)),
                        ),
                        color(p.hair),
                    ));
                    let row_h = sizes().row * cam.scale;
                    let key_size = (type_scale::GROUP_LABEL * cam.scale)
                        .clamp(type_scale::DELTA, type_scale::GROUP_LABEL);
                    let more = n.keys.len().saturating_sub(c.key_rows.saturating_sub(1));
                    for (k, key) in n.keys.iter().take(c.key_rows).enumerate() {
                        let y = r.origin.y
                            + px(header_h + row_h * k as f32 + (row_h - key_size * 1.25) / 2.0);
                        if k + 1 == c.key_rows && n.keys.len() > c.key_rows {
                            text(
                                window,
                                cx,
                                &format!("+{more} more"),
                                point(r.origin.x + px(6.0), y),
                                key_size,
                                p.faint,
                                false,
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
                            && g.edges.iter().any(|e| {
                                e.from == i
                                    && e.kind == EdgeKind::Foreign
                                    && !e.indexed
                                    && e.columns.first() == Some(&key.name)
                            });
                        text(
                            window,
                            cx,
                            mark,
                            point(r.origin.x + px(6.0), y),
                            key_size * 0.85,
                            if unindexed { p.warn } else { p.faint },
                            true,
                        );
                        text(
                            window,
                            cx,
                            &fit(&key.name, width - 44.0 * cam.scale, key_size),
                            point(r.origin.x + px(6.0 + 40.0 * cam.scale), y),
                            key_size,
                            ink,
                            false,
                        );
                    }
                }
            }
            self.highlights(window, &rect, l);
            // The minimap.
            let (mw, mh) = metrics::MINIMAP;
            let bigger = l.size.0 * cam.scale > view.0 || l.size.1 * cam.scale > view.1;
            if bigger && view.0 > mw * 2.0 && view.1 > mh * 2.0 {
                let m = MapRect {
                    x: view.0 - mw - metrics::SPACE[4],
                    y: view.1 - mh - metrics::SPACE[4],
                    w: mw,
                    h: mh,
                };
                let mb = Bounds::new(point(o.x + px(m.x), o.y + px(m.y)), size(px(m.w), px(m.h)));
                window.paint_quad(quad(
                    mb,
                    px(metrics::RADIUS),
                    color(p.panel),
                    px(1.0),
                    color(p.rule),
                    BorderStyle::Solid,
                ));
                let (s, ox, oy) = minimap_fit(l, &m);
                let mini = |r: &MapRect| {
                    Bounds::new(
                        point(o.x + px(ox + r.x * s), o.y + px(oy + r.y * s)),
                        size(px((r.w * s).max(1.0)), px((r.h * s).max(1.0))),
                    )
                };
                for gr in &l.groups {
                    window.paint_quad(gpui_kit::fill(mini(&gr.rect), color(p.raised)));
                }
                window.paint_quad(outline(mini(&seen), color(p.focus), BorderStyle::Solid));
            }
        });
    }

    /// Selection and the join's ends, over the cards.
    fn highlights(
        &self,
        window: &mut Window,
        rect: &dyn Fn(&MapRect) -> Bounds<Pixels>,
        l: &Layout,
    ) {
        let p = &self.palette;
        for (n, ink) in [(self.selected, p.focus), (self.second, p.ok)] {
            if let Some(n) = n.filter(|&n| l.cards[n].shown) {
                let r = rect(&l.cards[n].rect);
                let grow = px(2.0);
                let r = Bounds::new(
                    point(r.origin.x - grow, r.origin.y - grow),
                    size(r.size.width + grow * 2.0, r.size.height + grow * 2.0),
                );
                window.paint_quad(quad(
                    r,
                    px(metrics::RADIUS),
                    transparent_black(),
                    px(2.0),
                    color(ink),
                    BorderStyle::Solid,
                ));
            }
        }
    }
}

/// `name` cut to about `width` pixels at `size`, with "…".
fn fit(name: &str, width: f32, size: f32) -> String {
    let fits = (width / (size * 0.6)).floor().max(0.0) as usize;
    if name.chars().count() <= fits {
        name.to_string()
    } else if fits <= 1 {
        String::new()
    } else {
        let mut s: String = name.chars().take(fits - 1).collect();
        s.push('…');
        s
    }
}

/// One line of text at `origin` (its top left).
fn text(
    window: &mut Window,
    cx: &mut App,
    s: &str,
    origin: Point<Pixels>,
    size: f32,
    ink: u32,
    bold: bool,
) {
    if s.is_empty() {
        return;
    }
    let font = fonts::ui(if bold {
        FontWeight::BOLD
    } else {
        FontWeight::NORMAL
    });
    let run = TextRun {
        len: s.len(),
        font,
        color: color(ink).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line =
        window
            .text_system()
            .shape_line(SharedString::from(s.to_string()), px(size), &[run], None);
    let _ = line.paint(origin, px(size * 1.25), TextAlign::Left, None, window, cx);
}
