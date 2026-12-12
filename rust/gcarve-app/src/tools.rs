//! Pointer tools (Qt app: app/canvas_input.cpp): select / move / marquee, node editing, the shape tools, polyline,
//! pen, arc, measure, dimension, text; snapping and hit testing.

#[allow(unused_imports)] // a file may only use it under one cfg
use gcarve_ui::i18n;
use crate::canvas::{Canvas, CtxMenu, Drag, Request, Snap, Tool, View, HIT_PX, NODE_PX, SNAP_PX};
use crate::dialogs::prefs::{SNAP_CENTRES, SNAP_EDGE, SNAP_GRID, SNAP_MIDPOINTS, SNAP_POINTS, SNAP_QUADRANTS};
use crate::widgets::TipExt;
use crate::popups::SizePopup;
use crate::theme;
use crate::units;
use eframe::egui::{self, Pos2, Shape, Stroke};
use gcarve_core::document::Dimension;
use gcarve_core::geom::{self, bounds, dist, make_ellipse, make_polyline, make_rect, nearest, pt, seg_count, split_segment, transformed, Affine, Builder, Contour, Node, Pt};
use gcarve_core::vecops::{make_polygon, make_star};
use std::collections::BTreeSet;
use std::f64::consts::PI;

/// Arc from a through m to b (a straight line if the points are collinear).
pub fn arc_through(a: Pt, m: Pt, b: Pt) -> Contour {
    let d = 2.0 * (a.x * (m.y - b.y) + m.x * (b.y - a.y) + b.x * (a.y - m.y));
    if d.abs() < 1e-12 || dist(a, b) < 1e-12 {
        return make_polyline(&[a, b], false);
    }
    let (a2, m2, b2) = (a.x * a.x + a.y * a.y, m.x * m.x + m.y * m.y, b.x * b.x + b.y * b.y);
    let c = pt((a2 * (m.y - b.y) + m2 * (b.y - a.y) + b2 * (a.y - m.y)) / d, (a2 * (b.x - m.x) + m2 * (a.x - b.x) + b2 * (m.x - a.x)) / d);
    let r = dist(c, a);
    let norm = |v: f64| v.rem_euclid(2.0 * PI);
    let a0 = (a.y - c.y).atan2(a.x - c.x);
    let sb = norm((b.y - c.y).atan2(b.x - c.x) - a0);
    let sm = norm((m.y - c.y).atan2(m.x - c.x) - a0);
    let sweep = if sm < sb { sb } else { sb - 2.0 * PI }; // go the way that passes through m
    let mut bld = Builder::default();
    bld.start(a);
    bld.arc(c.x, c.y, r, r, 0.0, a0, sweep);
    bld.c.nodes.last_mut().unwrap().p = b;
    bld.c
}

/// The Arc tool's shape from the points clicked so far and the pointer `p`. mode 0: start, end, a point it passes
/// through; 1: centre, start, end (the shorter way round); 2: start and end of a half circle (anticlockwise). With too
/// few points for an arc yet: the line to the pointer.
pub(crate) fn arc_shape(mode: u8, pts: &[Pt], p: Pt) -> Option<Contour> {
    let line = |a: Pt| Some(make_polyline(&[a, p], false));
    let arc = |c: Pt, from: Pt, sweep: f64| {
        let mut b = Builder::default();
        b.start(from);
        b.arc(c.x, c.y, dist(c, from), dist(c, from), 0.0, (from.y - c.y).atan2(from.x - c.x), sweep);
        b.c
    };
    match (mode, pts) {
        (_, []) => None,
        (2, [a]) if dist(*a, p) > 1e-9 => Some(arc(pt((a.x + p.x) / 2.0, (a.y + p.y) / 2.0), *a, PI)),
        (1, [c, s]) if dist(*c, *s) > 1e-9 && dist(*c, p) > 1e-9 => {
            let turn = ((p.y - c.y).atan2(p.x - c.x) - (s.y - c.y).atan2(s.x - c.x)).rem_euclid(2.0 * PI);
            let sweep = if turn > PI { turn - 2.0 * PI } else { turn };
            (sweep.abs() > 1e-6).then(|| arc(*c, *s, sweep))
        }
        (0, [a, b]) => Some(arc_through(*a, p, *b)),
        (_, [a, ..]) => line(*pts.last().unwrap_or(a)),
    }
}

fn len(p: Pt) -> f64 {
    p.x.hypot(p.y)
}

/// The tool options bar above the drawing: the active tool's icon and name, its settings (polygon sides, star
/// points, corner style and radius), then a line on how to use it. `look` = shell::tool_look.
pub fn options_bar(ui: &mut eframe::egui::Ui, canvas: &mut Canvas, look: (&'static str, &'static str, egui::Color32)) {
    // narrow windows (phones): the bar scrolls sideways instead of running its fields off the edge
    egui::ScrollArea::horizontal().id_salt("tool-options").scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| options_row(ui, canvas, look));
}

fn options_row(ui: &mut eframe::egui::Ui, canvas: &mut Canvas, look: (&'static str, &'static str, egui::Color32)) {
    use crate::widgets::{Button, SpinBox};
    let (icon, name, tint) = look;
    ui.horizontal_centered(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (r, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
        gcarve_ui::icons::paint(ui, icon, r, 18.0, tint);
        ui.label(egui::RichText::new(i18n::t(name)).strong());
        ui.separator();
        let hint = match canvas.tool {
            Tool::Select => i18n::t("Click a vector to select it, drag a box to select several. Shift adds."),
            Tool::Nodes => i18n::t("Drag a node to move it. Shift-click or drag a box to pick several. Double-click the outline to add a node, right-click for more."),
            Tool::Rect | Tool::Ellipse => i18n::t("Drag to draw, or click once to type an exact size."),
            Tool::Polygon => {
                ui.label(i18n::t("Sides"));
                ui.add(SpinBox::new(&mut canvas.polygon_sides, 3..=64).width(84.0));
                i18n::t("Drag to draw, or click once to type an exact size.")
            }
            Tool::Star => {
                ui.label(i18n::t("Points"));
                ui.add(SpinBox::new(&mut canvas.star_points, 3..=64).width(84.0));
                i18n::t("Drag to draw, or click once to type an exact size.")
            }
            Tool::Polyline => i18n::t("Click each point. Double-click or Enter finishes, Delete takes back the last point."),
            Tool::Pen => i18n::t("Click for a corner, drag for a curve. Enter finishes."),
            Tool::Arc => {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (v, label) in [(0, i18n::t("3 points")), (1, i18n::t("Center")), (2, i18n::t("2 points"))] {
                    if ui.add(Button::new(label).primary(canvas.arc_mode == v)).clicked() && canvas.arc_mode != v {
                        canvas.arc_mode = v;
                        canvas.arc_pts.clear();
                    }
                }
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.add_space(6.0);
                match canvas.arc_mode {
                    1 => i18n::t("Click the center, where the arc starts, then where it ends."),
                    2 => i18n::t("Click the start and the end: a half circle between them."),
                    _ => i18n::t("Click the start, the end, then a point the arc passes through."),
                }
            }
            Tool::Freehand => i18n::t("Drag to draw. The line is smoothed when you let go."),
            Tool::Measure => i18n::t("Click two points to measure between them."),
            Tool::Dimension => i18n::t("Click a corner or a side of a shape, then another (the same side twice = its length), then where the line goes. Double-click a dimension to set its size."),
            Tool::Angle => i18n::t("Click the corner, then a point on each arm."),
            Tool::Text => i18n::t("Click where the text goes."),
            Tool::Corner => {
                if canvas.corner_size.is_empty() {
                    canvas.corner_size = units::text(&canvas.doc, 0.125);
                }
                ui.spacing_mut().item_spacing.x = 2.0;
                for (v, label) in [(0, i18n::t("Dogbone")), (1, i18n::t("T-bone")), (2, i18n::t("Round"))] {
                    if ui.add(Button::new(label).primary(canvas.corner_style == v)).clicked() {
                        canvas.corner_style = v;
                    }
                }
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.add_space(6.0);
                ui.label(i18n::t("Radius")).tip(i18n::t("For a dogbone or T-bone: half your bit's diameter (a 1/4 in bit = 0.125)"));
                units::num_field(ui, "corner-size", &mut canvas.corner_size, &canvas.doc, true, 84.0);
                i18n::t("Hover a corner to preview, click to make it. Click it again to put the sharp corner back.")
            }
        };
        // the hint takes what room is left; on a narrow window it goes
        if ui.available_width() > 220.0 {
            ui.add(egui::Label::new(egui::RichText::new(hint).color(theme::text_dim())).truncate());
        }
    });
}

/// Dimension tool: what a click would take: the point, its anchor (shape, node; a side = -node - 2), a side's ends
type DimPick = (Pt, (i32, i32), Option<(Pt, Pt)>);

impl Canvas {
    /// A hit / snap / node radius in screen pixels with the Larger handles preference applied.
    pub(crate) fn px(&self, base: f64) -> f64 {
        base * self.hit_scale
    }

    /// Nearest shape node within SNAP_PX, else the grid point (Qt Canvas::snapAt). kind 0 when snapping is off.
    pub fn snap_at(&self, p: Pt, exclude: &BTreeSet<i32>) -> Snap {
        // object snaps: always for Measure / Dimension (they need exact points), else with the Snap switch;
        // the per-kind checkboxes (Snap settings) apply to both
        let objects = self.snap || matches!(self.tool, Tool::Measure | Tool::Dimension);
        let r = self.px(self.snap_prefs.px) / self.zoom();
        // guides pull whenever nothing closer (a point, an edge) takes the pointer, also with Snap off
        let guided = |q: Pt| match self.guide_snap(q, r) {
            (g, true) => Snap { kind: 1, to: g, d: dist(q, g), shape: -1, node: -1, what: "guide" },
            _ => Snap { kind: 0, to: q, d: 0.0, shape: -1, node: -1, what: "" }, // no snap: NOT shape 0, node 0 (the derived default made every loose click look like a corner of shape 0)
        };
        if !objects {
            return guided(p);
        }
        let k = self.snap_prefs.kinds;
        let mut best = Snap { kind: 0, to: p, d: r, shape: -1, node: -1, what: "" };
        let mut edge = best;
        let mut take = |q: Pt, shape: i32, node: i32, what: &'static str| {
            let bit = match what { "point" => SNAP_POINTS, "midpoint" => SNAP_MIDPOINTS, "centre" => SNAP_CENTRES, _ => SNAP_QUADRANTS };
            if k & bit == 0 {
                return;
            }
            let d = dist(q, p);
            if d < best.d || (best.kind == 0 && d <= best.d) {
                // ties keep the first: a node beats the midpoint / quadrant at the same spot
                best = Snap { kind: 2, to: q, d, shape, node, what };
            }
        };
        for s in &self.doc.shapes {
            if exclude.contains(&s.id) || !self.doc.shape_visible(s) {
                continue;
            }
            let b = bounds(&s.c);
            let c = pt((b.x0 + b.x1) / 2.0, (b.y0 + b.y1) / 2.0);
            if p.x < b.x0 - r || p.x > b.x1 + r || p.y < b.y0 - r || p.y > b.y1 + r {
                if s.c.closed {
                    take(c, s.id, -1, "centre"); // only the centre can still be near
                }
                continue;
            }
            for (i, n) in s.c.nodes.iter().enumerate() {
                take(n.p, s.id, i as i32, "point");
            }
            for i in 0..seg_count(&s.c) {
                let g = geom::segment(&s.c, i);
                take(if g.curve { geom::cubic_at(&g, 0.5) } else { pt((g.p0.x + g.p1.x) / 2.0, (g.p0.y + g.p1.y) / 2.0) }, s.id, -1, "midpoint");
            }
            if s.c.closed {
                // ponytail: bounds centre / quadrants: exact for circles, ellipses, rectangles; a fair guess otherwise
                take(c, s.id, -1, "centre");
                for q in [pt(b.x1, c.y), pt(c.x, b.y1), pt(b.x0, c.y), pt(c.x, b.y0)] {
                    if nearest(&s.c, q).d < 1e-6 {
                        take(q, s.id, -1, "quadrant"); // only where the outline really passes
                    }
                }
            }
            if k & SNAP_EDGE == 0 {
                continue;
            }
            let h = nearest(&s.c, p);
            if h.d <= edge.d {
                let g = geom::segment(&s.c, h.seg);
                let q = if g.curve { geom::cubic_at(&g, h.t) } else { pt(g.p0.x + (g.p1.x - g.p0.x) * h.t, g.p0.y + (g.p1.y - g.p0.y) * h.t) };
                edge = Snap { kind: 2, to: q, d: h.d, shape: s.id, node: -1, what: "on edge" };
            }
        }
        if best.kind == 2 {
            return best;
        }
        if edge.kind == 2 {
            return edge;
        }
        if !self.snap || k & SNAP_GRID == 0 {
            return guided(p);
        }
        let g = self.grid_step();
        let q = pt((p.x / g).round() * g, (p.y / g).round() * g);
        // a guide near the pointer wins over the grid line on its axis
        let (gq, on_guide) = self.guide_snap(p, r);
        let q = pt(if gq.x != p.x { gq.x } else { q.x }, if gq.y != p.y { gq.y } else { q.y });
        Snap { kind: 1, to: q, d: dist(p, q), shape: -1, node: -1, what: if on_guide { "guide" } else { "" } }
    }
    pub(crate) fn snapped(&self, p: Pt) -> Pt {
        self.snap_at(p, &BTreeSet::new()).to
    }

    /// Topmost editable shape within HIT_PX of a document point.
    /// The straight side of a shape under `q`: (shape id, the node it starts at, its two ends). Curved segments
    /// don't count (a dimension can't sit square on them).
    pub(crate) fn side_at(&self, q: Pt) -> Option<(i32, i32, Pt, Pt)> {
        let tol = self.px(HIT_PX) / self.zoom();
        let mut best: Option<(f64, (i32, i32, Pt, Pt))> = None;
        for s in self.doc.shapes.iter().rev().filter(|s| self.doc.shape_editable(s)) {
            let b = bounds(&s.c);
            if q.x < b.x0 - tol || q.x > b.x1 + tol || q.y < b.y0 - tol || q.y > b.y1 + tol {
                continue;
            }
            let hit = nearest(&s.c, q);
            let n = s.c.nodes.len();
            if hit.d > tol || n < 2 || best.as_ref().is_some_and(|(d, _)| *d <= hit.d) {
                continue;
            }
            let (i, j) = (hit.seg % n, (hit.seg + 1) % n);
            if s.c.nodes[i].has_out || s.c.nodes[j].has_in || dist(s.c.nodes[i].p, s.c.nodes[j].p) < 1e-9 {
                continue;
            }
            best = Some((hit.d, (s.id, i as i32, s.c.nodes[i].p, s.c.nodes[j].p)));
        }
        best.map(|(_, e)| e)
    }

    pub fn hit_shape(&self, q: Pt) -> Option<i32> {
        let tol = self.px(HIT_PX) / self.zoom();
        let mut bd = tol + 1e-12;
        let mut best = None;
        for s in self.doc.shapes.iter().rev().filter(|s| self.doc.shape_editable(s)) {
            let b = bounds(&s.c);
            if q.x < b.x0 - tol || q.x > b.x1 + tol || q.y < b.y0 - tol || q.y > b.y1 + tol {
                continue;
            }
            let d = nearest(&s.c, q).d;
            if d < bd {
                bd = d;
                best = Some(s.id);
            }
        }
        best
    }

    /// (shape, node, part) under a screen point: part 0 = the point, 1 = in handle, 2 = out handle.
    pub(crate) fn hit_node(&self, s: Pos2) -> Option<(i32, usize, u8)> {
        let view = self.view.as_ref()?;
        let mut bd = self.px(NODE_PX);
        let mut best = None;
        for id in &self.sel {
            let Some(sh) = self.doc.find(*id) else { continue };
            for (i, n) in sh.c.nodes.iter().enumerate() {
                let mut test = |p: Pt, part: u8, bias: f64| {
                    let q = view.to_screen(p);
                    let d = (q - s).length() as f64 - bias;
                    if d <= bd {
                        bd = d;
                        best = Some((*id, i, part));
                    }
                };
                if self.node_shown(*id, i) {
                    if n.has_in {
                        test(n.inh, 1, 2.0);
                    }
                    if n.has_out {
                        test(n.out, 2, 2.0);
                    }
                }
                test(n.p, 0, 0.0);
            }
        }
        best
    }

    pub(crate) fn hit_dimension(&self, s: Pos2) -> Option<usize> {
        let view = self.view.as_ref()?;
        let mut best = self.px(HIT_PX) as f32 + 2.0;
        let mut hit = None;
        for (i, dm) in self.doc.dimensions.iter().enumerate() {
            if dm.axis == 3 {
                // on the arc: right distance from the corner, inside the sweep
                let w = view.to_doc(s);
                let (a0, sweep) = dm.arc();
                let t = (w.y - dm.vertex.y).atan2(w.x - dm.vertex.x);
                let rel = (t - a0).rem_euclid(std::f64::consts::TAU);
                let within = if sweep >= 0.0 { rel <= sweep } else { rel >= std::f64::consts::TAU + sweep };
                let dd = ((dist(w, dm.vertex) - dm.offset.abs()).abs() * f64::from(view.zoom)) as f32;
                if within && dd < best {
                    best = dd;
                    hit = Some(i);
                }
                continue;
            }
            let (ea, eb) = dm.ends();
            let d = eb - ea;
            let l = dist(ea, eb);
            if l < 1e-9 {
                continue;
            }
            let n = pt(-d.y / l, d.x / l);
            let (a2, b2) = (view.to_screen(ea + n * dm.offset), view.to_screen(eb + n * dm.offset));
            let v = b2 - a2;
            let len2 = v.length_sq();
            let t = if len2 > 0.0 { ((s - a2).dot(v) / len2).clamp(0.0, 1.0) } else { 0.0 };
            let mut dd = (a2 + v * t - s).length();
            // the number counts too: people click (and double-click) the label, which sits beside the line's middle
            let mid = a2 + v * 0.5;
            if (s.x - mid.x).abs() < 46.0 && (s.y - mid.y).abs() < 26.0 {
                dd = dd.min(best - 0.5);
            }
            if dd < best {
                best = dd;
                hit = Some(i);
            }
        }
        hit
    }

    /// Adds a shape, selects it, records undo.
    pub fn add_shape(&mut self, c: Contour) -> i32 {
        self.doc.checkpoint();
        let id = self.doc.add(c, None);
        self.drew = true; // the app counts a first drawn shape (web, anonymous)
        self.sel = BTreeSet::from([id]);
        self.mutated();
        id
    }

    /// Size popup result (Qt addSizedShape): a shape centred at (cx, cy), inches.
    pub fn add_sized_shape(&mut self, tool: Tool, cx: f64, cy: f64, w: f64, h: f64) {
        if w <= 0.0 || h <= 0.0 {
            self.status = i18n::t("Width and height must be > 0").into();
            return;
        }
        let c = match tool {
            Tool::Rect => make_rect(cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0),
            Tool::Ellipse => make_ellipse(cx, cy, w / 2.0, h / 2.0),
            Tool::Polygon => make_polygon(pt(cx, cy), w / 2.0, self.polygon_sides, 0.0),
            Tool::Star => make_star(pt(cx, cy), w / 2.0, w / 2.0 * self.star_ratio, self.star_points, 0.0),
            _ => return,
        };
        self.add_shape(c);
        self.status = i18n::t("Added shape; use the inspector or Variables to constrain it").into();
    }

    pub(crate) fn open_size_popup(&mut self, at: Pos2, centre: Pt) {
        let w = units::text(&self.doc, 1.0);
        let (cx, cy) = (units::text(&self.doc, centre.x), units::text(&self.doc, centre.y));
        self.size_popup = Some(SizePopup { tool: self.tool, at, w: w.clone(), h: w, cx, cy, lock: self.tool == Tool::Ellipse, fresh: true });
    }

    pub(crate) fn finish_poly(&mut self, close: bool) {
        if self.poly.len() >= 2 {
            let c = make_polyline(&self.poly, close && self.poly.len() >= 3);
            self.add_shape(c);
        }
        self.poly.clear();
    }

    pub(crate) fn finish_pen(&mut self, close: bool) {
        if self.pen.nodes.len() >= 2 {
            let mut c = std::mem::take(&mut self.pen);
            if close && c.nodes.len() >= 3 {
                c.closed = true;
            }
            self.add_shape(c);
        }
        self.pen = Contour::default();
    }

    /// Move the selection by `raw` with the selection's corners and centre snapping (node snaps beat grid snaps).
    fn apply_move(&mut self, raw: Pt) {
        let r = self.move_rect;
        let refs = [pt(r.x0, r.y0), pt(r.x1, r.y0), pt(r.x0, r.y1), pt(r.x1, r.y1), pt((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0)];
        let mut best = Snap::default();
        let mut delta = raw;
        for rf in refs {
            let target = rf + raw;
            let s = self.snap_at(target, &self.sel);
            if s.kind == 0 {
                continue;
            }
            if best.kind == 0 || s.kind > best.kind || (s.kind == best.kind && s.d < best.d) {
                best = s;
                delta = raw + (s.to - target);
            }
        }
        self.snap_mark = (best.kind == 2).then_some(best);
        for o in &self.orig {
            if let Some(s) = self.doc.find_mut(o.id) {
                s.c = transformed(&o.c, &Affine::translate(delta.x, delta.y));
            }
        }
        self.mutated();
    }

    fn apply_node_drag(&mut self, raw: Pt) {
        if self.node_part == 0 && self.node_set.len() > 1 {
            // several nodes: they all move by what the one under the pointer moves (it snaps as a single node does)
            let o = self.orig_c.nodes[self.node_idx as usize];
            let sn = self.snap_at(o.p + raw, &self.orig_multi.iter().map(|(id, _)| *id).collect());
            self.snap_mark = (sn.kind == 2).then_some(sn);
            let d = if sn.kind != 0 { sn.to - o.p } else { raw };
            for (id, orig) in self.orig_multi.clone() {
                let mut c = orig;
                for (i, n) in c.nodes.iter_mut().enumerate() {
                    if self.node_set.contains(&(id, i)) {
                        (n.p, n.inh, n.out) = (n.p + d, n.inh + d, n.out + d);
                    }
                }
                if let Some(s) = self.doc.find_mut(id) {
                    s.c = c;
                }
            }
            self.mutated();
            return;
        }
        let mut c = self.orig_c.clone();
        let idx = self.node_idx as usize;
        let o = self.orig_c.nodes[idx];
        let n = &mut c.nodes[idx];
        if self.node_part == 0 {
            let s = self.snap_at(o.p + raw, &BTreeSet::from([self.node_shape]));
            self.snap_mark = (s.kind == 2).then_some(s);
            let d = if s.kind != 0 { s.to - o.p } else { raw };
            n.p = o.p + d;
            n.inh = o.inh + d;
            n.out = o.out + d;
        } else {
            let (h, other) = if self.node_part == 1 { (&mut n.inh, &mut n.out) } else { (&mut n.out, &mut n.inh) };
            *h = (if self.node_part == 1 { o.inh } else { o.out }) + raw;
            let (a, b) = (o.inh - o.p, o.out - o.p);
            let (la, lb) = (len(a), len(b));
            // dragging one handle of a smooth node keeps the other one collinear
            if o.has_in && o.has_out && la > 1e-9 && lb > 1e-9 && (a.x * b.y - a.y * b.x).abs() / (la * lb) < 0.02 && a.x * b.x + a.y * b.y < 0.0 {
                let dir = *h - n.p;
                if len(dir) > 1e-9 {
                    *other = n.p - dir * ((if self.node_part == 1 { lb } else { la }) / len(dir));
                }
            }
        }
        if let Some(s) = self.doc.find_mut(self.node_shape) {
            s.c = c;
        }
        self.mutated();
    }

    fn press_select(&mut self, s: Pos2, mut w: Pt, shift: bool, drag: bool) {
        // all sheets shown: a press on another sheet's board (not on a shape of this one) makes that sheet active
        if self.hit_shape(w).is_none() {
            if let Some(j) = self.other_sheet_at(w) {
                let d = self.switch_sheet_keep_view(j);
                w = w + d;
                if drag {
                    self.press_w = w;
                }
            }
        }
        if let Some(dh) = self.hit_dimension(s) {
            self.sel_dim = dh as i32;
            self.sel.clear();
            self.sel_changed();
            return;
        }
        self.sel_dim = -1;
        match self.hit_shape(w) {
            Some(id) => {
                if shift && self.sel.contains(&id) {
                    let g = self.doc.find(id).map(|s| s.group).unwrap_or(0);
                    self.sel.remove(&id);
                    if g != 0 {
                        let members: Vec<i32> = self.doc.shapes.iter().filter(|sh| sh.group == g).map(|sh| sh.id).collect();
                        for m in members {
                            self.sel.remove(&m);
                        }
                    }
                } else if shift {
                    self.sel.insert(id);
                } else if !self.sel.contains(&id) {
                    self.sel = BTreeSet::from([id]);
                }
                self.sel_changed();
                if drag && self.sel.contains(&id) && !self.refuse_locked() {
                    self.doc.checkpoint();
                    self.break_constraints_on_move();
                    self.orig = self.sel.iter().filter_map(|i| self.doc.find(*i).cloned()).collect();
                    self.move_rect = self.sel_rect;
                    self.drag = Drag::Move;
                }
            }
            None => {
                if !shift {
                    self.sel.clear();
                }
                self.relief_pick = self.hit_relief(w).unwrap_or(-1);
                // a finger on empty canvas pans (phones and tablets have no right button and no space bar)
                let touch = drag && self.touching;
                if touch {
                    self.touch_pan = true;
                } else if drag && !self.start_relief_drag(w) {
                    self.drag = Drag::Marquee; // a 3D model under the pointer is dragged into place instead
                }
                self.sel_changed();
            }
        }
    }

    fn press_nodes(&mut self, s: Pos2, w: Pt, shift: bool, drag: bool) {
        if let Some((shape, idx, part)) = self.hit_node(s) {
            let key = (shape, idx);
            if self.node_idx >= 0 {
                self.node_set.insert((self.node_shape, self.node_idx as usize)); // the single pick joins the set
            }
            if shift && part == 0 && !drag && self.node_set.contains(&key) {
                // Shift / Ctrl / Cmd-click on a picked node takes it out
                self.node_set.remove(&key);
                match self.node_set.iter().next_back().copied() {
                    Some((sh, i)) => (self.node_shape, self.node_idx) = (sh, i as i32),
                    None => self.node_idx = -1,
                }
                self.status = i18n::tf("{n} nodes selected", &[("n", &self.node_set.len())]);
                return;
            }
            if !shift && !(part == 0 && drag && self.node_set.contains(&key)) {
                self.node_set.clear(); // a plain press picks this node alone; dragging one of several keeps them
            }
            if part == 0 {
                self.node_set.insert(key);
            }
            self.node_shape = shape;
            self.node_idx = idx as i32;
            self.node_part = part;
            if self.node_set.len() > 1 {
                self.status = i18n::tf("{n} nodes selected", &[("n", &self.node_set.len())]);
            }
            let held = part == 0 && self.node_set.iter().any(|(id, i)| self.doc.find(*id).is_some_and(|s| s.node_locked(*i)));
            if drag && held {
                self.refuse(i18n::t("Locked in place: this point can't be dragged. Right-click it and choose Unlock first."));
            } else if drag {
                self.orig_c = self.doc.find(shape).map(|s| s.c.clone()).unwrap_or_default();
                let ids: BTreeSet<i32> = self.node_set.iter().map(|k| k.0).collect();
                self.orig_multi = ids.into_iter().filter_map(|id| self.doc.find(id).map(|s| (id, s.c.clone()))).collect();
                self.doc.checkpoint();
                self.drag = Drag::Node;
            }
        } else {
            self.node_set.clear();
            self.node_idx = -1;
            match self.hit_shape(w) {
                Some(id) => {
                    if !shift {
                        self.sel.clear();
                    }
                    self.sel.insert(id);
                    self.node_shape = id;
                }
                None if drag => {
                    // a drag that starts on nothing: a box that picks the nodes inside it
                    self.marquee_add = shift;
                    self.drag = Drag::Marquee;
                    return;
                }
                None => self.sel.clear(),
            }
            self.sel_changed();
        }
    }

    /// Nodes tool, box-select: every node inside the box, of the selected shapes (or, with nothing selected, of any
    /// shape: those shapes become selected). Shift / Ctrl / Cmd at the press adds to what is picked.
    pub(crate) fn marquee_nodes(&mut self, a: Pt, b: Pt) {
        let r = gcarve_core::geom::Rect { x0: a.x.min(b.x), y0: a.y.min(b.y), x1: a.x.max(b.x), y1: a.y.max(b.y) };
        if !self.marquee_add {
            self.node_set.clear();
            self.node_idx = -1;
        }
        let any = self.sel.is_empty();
        let mut found = Vec::new();
        for s in self.doc.shapes.iter().filter(|s| self.doc.shape_editable(s) && (any || self.sel.contains(&s.id))) {
            for (i, n) in s.c.nodes.iter().enumerate() {
                if n.p.x >= r.x0 && n.p.x <= r.x1 && n.p.y >= r.y0 && n.p.y <= r.y1 {
                    found.push((s.id, i));
                }
            }
        }
        for (id, i) in found {
            self.sel.insert(id);
            self.node_set.insert((id, i));
            (self.node_shape, self.node_idx, self.node_part) = (id, i as i32, 0);
        }
        self.sel_changed();
        self.status = i18n::tf("{n} nodes selected", &[("n", &self.node_set.len())]);
    }

    /// Double-click in the Nodes tool: toggle corner/smooth on a node, or insert a node on a segment.
    fn double_click_nodes(&mut self, s: Pos2, w: Pt) {
        self.node_set.clear(); // node numbers are about to change
        if let Some((shape, idx, 0)) = self.hit_node(s) {
            self.doc.checkpoint();
            let c = &mut self.doc.find_mut(shape).unwrap().c;
            let cnt = c.nodes.len();
            let n = c.nodes[idx];
            if n.has_in || n.has_out {
                c.nodes[idx].has_in = false;
                c.nodes[idx].has_out = false;
            } else if c.closed || (idx > 0 && idx < cnt - 1) {
                let pv = c.nodes[(idx + cnt - 1) % cnt].p;
                let nx = c.nodes[(idx + 1) % cnt].p;
                let dir = nx - pv;
                let dl = len(dir);
                if dl > 1e-12 {
                    let dir = dir * (1.0 / dl);
                    let m = &mut c.nodes[idx];
                    m.inh = m.p - dir * (dist(m.p, pv) / 3.0);
                    m.has_in = true;
                    m.out = m.p + dir * (dist(m.p, nx) / 3.0);
                    m.has_out = true;
                }
            }
            self.node_shape = shape;
            self.node_idx = idx as i32;
            self.mutated();
            return;
        }
        let tol = self.px(HIT_PX) / self.zoom();
        for id in self.sel.clone() {
            let Some(sh) = self.doc.find(id) else { continue };
            let hit = nearest(&sh.c, w);
            if hit.d <= tol && seg_count(&sh.c) > 0 {
                self.doc.checkpoint();
                let sh = self.doc.find_mut(id).unwrap();
                split_segment(&mut sh.c, hit.seg, hit.t.clamp(0.02, 0.98));
                shift_node_binds(&mut sh.bind, hit.seg as i32 + 1, 1);
                self.doc.shift_dimension_nodes(id, hit.seg as i32 + 1, 1);
                self.node_shape = id;
                self.node_idx = hit.seg as i32 + 1;
                self.mutated();
                return;
            }
        }
    }

    /// One frame of pointer input for the current tool; draws previews; returns the status text.
    pub(crate) fn input(&mut self, ui: &mut egui::Ui, resp: &egui::Response, rect: egui::Rect, painter: &egui::Painter) -> String {
        let view = self.view.as_ref().unwrap();
        let (zoom, origin) = (view.zoom, view.origin);
        let view = View { zoom, origin };
        let (shift, press_origin, hover) = ui.input(|i| (i.modifiers.shift || i.modifiers.command || i.modifiers.ctrl, i.pointer.press_origin(), i.pointer.hover_pos())); // "add to what is picked": any of the three
        let pointer = resp.interact_pointer_pos().or(hover);
        let hover_w = pointer.map(|p| view.to_doc(p));
        let hover_snap = hover_w.map(|w| if self.tool.draws() && self.drag == Drag::None { self.snap_at(w, &BTreeSet::new()) } else { Snap { to: w, ..Default::default() } });
        let mut status = self.cursor_text.clone();
        if let Some(sn) = hover_snap {
            // blank until the pointer has been over the laid-out canvas (no "X inf"); the last reading stays after it leaves
            if pointer.is_some_and(|p| rect.contains(p)) && sn.to.x.is_finite() && sn.to.y.is_finite() {
                self.cursor_text = format!("X {}  Y {}", units::text(&self.doc, sn.to.x), units::fmt(&self.doc, sn.to.y));
            }
            status = self.cursor_text.clone();
            if sn.kind == 2 && self.drag == Drag::None {
                self.snap_mark = Some(sn);
            } else if self.drag == Drag::None {
                self.snap_mark = None;
            }
        }
        let primary = egui::PointerButton::Primary;
        let dbl = resp.double_clicked_by(primary);
        let clicked = resp.clicked_by(primary) && !dbl;
        let drag_started = resp.drag_started_by(primary) && !ui.input(|i| i.key_down(egui::Key::Space));
        let press_w = press_origin.map(|p| view.to_doc(p)).unwrap_or_default();
        if drag_started {
            self.press_w = press_w;
        }
        let screen = pointer.unwrap_or_default();

        // right-click without dragging: context menus (popups.rs draws them)
        if resp.secondary_clicked() {
            self.ctx_menu = CtxMenu::Shape;
            if let Some(w) = hover_w {
                self.ctx_at = w;
                if self.tool == Tool::Nodes {
                    if let Some((shape, idx, 0)) = self.hit_node(screen) {
                        self.node_shape = shape;
                        self.node_idx = idx as i32;
                        self.ctx_menu = CtxMenu::Node(shape, idx);
                    }
                }
                if self.ctx_menu == CtxMenu::Shape {
                    if let Some(dh) = self.tool.eq(&Tool::Select).then(|| self.hit_dimension(screen)).flatten() {
                        self.sel_dim = dh as i32;
                        self.sel.clear();
                        self.sel_changed();
                        self.ctx_menu = CtxMenu::Dimension(dh);
                    } else if matches!(self.tool, Tool::Rect | Tool::Ellipse | Tool::Polygon | Tool::Star) {
                        self.ctx_menu = CtxMenu::None;
                        let c = self.snapped(w);
                        self.open_size_popup(screen, c);
                    } else if let Some(id) = self.hit_shape(w) {
                        if !self.sel.contains(&id) {
                            self.sel = BTreeSet::from([id]);
                            self.sel_changed();
                        }
                    }
                }
            }
        }

        // Picture Settings open: a drag that starts on the picture (not on a vector) moves it
        if self.pic_pick.0 > 0 {
            self.pic_pick.0 -= 1;
            let i = self.pic_pick.1;
            if drag_started && self.hit_shape(press_w).is_none() {
                if let Some(p) = self.doc.pictures.get(i) {
                    if (p.x..=p.x + p.w).contains(&press_w.x) && (p.y..=p.y + p.h).contains(&press_w.y) {
                        self.pic_drag = Some(press_w);
                    }
                }
            }
            if let Some(last) = self.pic_drag {
                if let (Some(w), Some(p)) = (hover_w, self.doc.pictures.get_mut(i)) {
                    (p.x, p.y) = (p.x + w.x - last.x, p.y + w.y - last.y);
                    self.pic_drag = Some(w);
                    self.dirty = true;
                }
                if resp.drag_stopped() {
                    self.pic_drag = None;
                }
                return status;
            }
        } else {
            self.pic_drag = None;
        }
        // placing tabs by hand (the toolpath dialog is open): a click goes to the dialog, nothing else reacts
        if self.tab_pick > 0 {
            self.tab_pick -= 1;
            if clicked {
                if let Some(w) = hover_w {
                    self.tab_clicks.push(w);
                }
            }
            // drag a tab along the outline (the dialog moves it while the pointer moves)
            if drag_started {
                self.tab_drag = Some((press_w, press_w, false));
            }
            if let (Some(d), Some(w)) = (self.tab_drag.as_mut(), hover_w) {
                d.1 = w;
            }
            if resp.drag_stopped() {
                if let Some(d) = self.tab_drag.as_mut() {
                    d.2 = true;
                }
            }
            // VCarve's tab cursors: ✕ over a tab (a click deletes it), + elsewhere
            if let Some(w) = hover_w {
                let on_tab = self.tab_marks.iter().chain(&self.tab_marks_auto).any(|p| dist(pt(p[0], p[1]), w) < 0.3);
                cursor_badge(painter, screen, if on_tab { Badge::Remove } else { Badge::Add });
            }
            return format!("{status}   click the part's outline to add or remove a tab, drag a tab to move it");
        }
        match self.tool {
            Tool::Select => {
                if dbl {
                    if let Some(w) = hover_w {
                        if let Some(dh) = self.hit_dimension(screen) {
                            self.sel_dim = dh as i32;
                            self.sel.clear();
                            self.sel_changed();
                            self.open_dim_popup(dh, screen);
                        } else if let Some(id) = self.hit_shape(w).is_none().then(|| self.hit_relief(w)).flatten() {
                            self.relief_pick = id;
                            self.requests.push(Request::EditRelief(id));
                        } else if let Some(id) = self.hit_shape(w) {
                            let text = self.doc.find(id).map(|s| s.text).unwrap_or(0);
                            self.sel = BTreeSet::from([id]);
                            self.sel_changed();
                            if text != 0 {
                                self.requests.push(Request::EditText(text));
                            } else {
                                self.node_shape = id;
                                self.node_idx = -1;
                                self.set_tool(Tool::Nodes);
                            }
                        }
                    }
                } else if clicked {
                    if let Some(w) = hover_w {
                        self.press_select(screen, w, shift, false);
                    }
                } else if drag_started {
                    match self.hit_handle(press_origin.unwrap_or_default()) {
                        Some(h) => self.start_handle_drag(h, press_w),
                        None => self.press_select(press_origin.unwrap_or_default(), press_w, shift, true),
                    }
                } else if self.drag == Drag::None {
                    if let Some(h) = pointer.filter(|_| resp.hovered()).and_then(|p| self.hit_handle(p)) {
                        ui.ctx().set_cursor_icon(Canvas::handle_cursor(h));
                    }
                }
                match self.drag {
                    Drag::Scale(_) | Drag::Rotate | Drag::Pivot => {
                        if let Some(w) = hover_w {
                            status = self.apply_handle_drag(w, shift);
                        }
                    }
                    Drag::Move => {
                        if let Some(w) = hover_w {
                            self.apply_move(w - self.press_w);
                        }
                    }
                    Drag::ReliefMove => {
                        if let Some(w) = hover_w {
                            self.relief_drag_to(w);
                        }
                    }
                    Drag::Marquee => {
                        // egui forgets the press position on the release frame: the start is kept in press_w
                        if let Some(b) = pointer {
                            let a = view.to_screen(self.press_w);
                            let r = egui::Rect::from_two_pos(a, b);
                            let window = b.x >= a.x;
                            let col = if window { theme::accent() } else { theme::orange() };
                            painter.rect_stroke(r, 0.0, Stroke::new(1.0, col), egui::StrokeKind::Inside);
                            painter.rect_filled(r, 0.0, col.gamma_multiply(0.15));
                            if resp.drag_stopped() && self.tool == Tool::Nodes {
                                self.marquee_nodes(self.press_w, view.to_doc(b));
                            } else if resp.drag_stopped() {
                                self.marquee_select(self.press_w, view.to_doc(b));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Tool::Nodes => {
                if dbl {
                    if let Some(w) = hover_w {
                        self.double_click_nodes(screen, w);
                    }
                } else if clicked {
                    if let Some(w) = hover_w {
                        self.press_nodes(screen, w, shift, false);
                    }
                } else if drag_started {
                    self.press_nodes(press_origin.unwrap_or_default(), press_w, shift, true);
                }
                if self.drag == Drag::Node {
                    if let Some(w) = hover_w {
                        self.apply_node_drag(w - self.press_w);
                    }
                }
            }
            Tool::Rect | Tool::Ellipse | Tool::Polygon | Tool::Star => {
                let radial = matches!(self.tool, Tool::Polygon | Tool::Star);
                if clicked {
                    if let Some(w) = hover_w {
                        let c = self.snapped(w);
                        self.open_size_popup(screen, c);
                    }
                } else if drag_started {
                    self.box_a = self.snapped(press_w);
                    self.box_b = self.box_a;
                    self.drag = if radial { Drag::DrawRadial } else { Drag::DrawBox };
                }
                if matches!(self.drag, Drag::DrawBox | Drag::DrawRadial) {
                    if let Some(w) = hover_w {
                        let mut b = self.snapped(w);
                        let a = self.box_a;
                        if shift && !radial {
                            let (dx, dy) = (b.x - a.x, b.y - a.y);
                            let m = dx.abs().max(dy.abs());
                            b = pt(a.x + if dx < 0.0 { -m } else { m }, a.y + if dy < 0.0 { -m } else { m });
                        } else if shift {
                            let r = dist(a, b);
                            let ang = ((b.y - a.y).atan2(b.x - a.x) / (PI / 12.0)).round() * (PI / 12.0);
                            b = pt(a.x + r * ang.cos(), a.y + r * ang.sin());
                        }
                        self.box_b = b;
                    }
                    let preview = self.preview_shape();
                    if let Some(c) = &preview {
                        let pts = self.screen_pts(&view, c);
                        painter.add(Shape::closed_line(pts, Stroke::new(1.0, theme::accent())));
                    }
                    let (a, b) = (self.box_a, self.box_b);
                    status = if radial {
                        format!("R {}", units::fmt(&self.doc, dist(a, b)))
                    } else {
                        format!("W {}  H {}", units::text(&self.doc, (b.x - a.x).abs()), units::fmt(&self.doc, (b.y - a.y).abs()))
                    };
                    if resp.drag_stopped() {
                        self.drag = Drag::None;
                        if let Some(c) = preview {
                            self.add_shape(c);
                        } else {
                            self.open_size_popup(screen, a);
                        }
                    }
                }
            }
            Tool::Polyline => {
                if dbl {
                    self.finish_poly(false);
                } else if clicked {
                    if let Some(w) = hover_w {
                        if self.poly.len() >= 3 && (view.to_screen(self.poly[0]) - screen).length() < self.px(SNAP_PX) as f32 {
                            self.finish_poly(true);
                        } else {
                            let p = self.snapped(w);
                            if self.poly.last().is_none_or(|l| dist(*l, p) > 1e-9) {
                                self.poly.push(p);
                            }
                        }
                    }
                }
                if !self.poly.is_empty() {
                    let mut pts: Vec<Pos2> = self.poly.iter().map(|p| view.to_screen(*p)).collect();
                    if let Some(sn) = hover_snap {
                        pts.push(view.to_screen(sn.to));
                    }
                    painter.add(Shape::line(pts, Stroke::new(1.0, theme::accent())));
                    status = format!("{status}   {} points · click the start or double-click to finish, Delete takes back the last point, Esc cancels", self.poly.len());
                }
            }
            Tool::Pen => {
                if dbl {
                    self.finish_pen(false);
                } else if clicked || drag_started {
                    let w = if drag_started { press_w } else { hover_w.unwrap_or_default() };
                    let near_start = self.pen.nodes.len() >= 2 && (view.to_screen(self.pen.nodes[0].p) - screen).length() < self.px(SNAP_PX) as f32;
                    if near_start && clicked {
                        self.finish_pen(true);
                    } else {
                        self.pen.nodes.push(Node::at(self.snapped(w)));
                        if drag_started {
                            self.drag = Drag::Pen;
                        }
                    }
                }
                if self.drag == Drag::Pen {
                    if let (Some(w), Some(n)) = (hover_w, self.pen.nodes.last_mut()) {
                        n.out = w; // dragging pulls out symmetric handles -> smooth node
                        n.inh = n.p * 2.0 - w;
                        n.has_in = true;
                        n.has_out = true;
                    }
                    if resp.drag_stopped() {
                        self.drag = Drag::None;
                        if self.pen.nodes.len() == 1 {
                            self.pen.nodes[0].has_in = false; // first node: only an out handle matters
                        }
                    }
                }
                if !self.pen.nodes.is_empty() {
                    let mut c = self.pen.clone();
                    if let Some(sn) = hover_snap {
                        if self.drag != Drag::Pen {
                            c.nodes.push(Node::at(sn.to));
                        }
                    }
                    let pts = self.screen_pts(&view, &c);
                    painter.add(Shape::line(pts, Stroke::new(1.0, theme::accent())));
                    for n in &self.pen.nodes {
                        let p = view.to_screen(n.p);
                        painter.circle_stroke(p, 3.0, Stroke::new(1.0, theme::accent()));
                        for (has, h) in [(n.has_in, n.inh), (n.has_out, n.out)] {
                            if has {
                                painter.line_segment([p, view.to_screen(h)], Stroke::new(1.0, theme::text_dim()));
                            }
                        }
                    }
                    status = format!("{status}   click = corner, drag = curve; click the start to close, double-click/Enter to finish");
                }
            }
            Tool::Arc => {
                // clicks an arc takes: 3 points and centre = three, 2 points (half circle) = two
                let need = if self.arc_mode == 2 { 2 } else { 3 };
                if clicked {
                    if let Some(w) = hover_w {
                        let p = self.snapped(w);
                        if self.arc_pts.len() + 1 < need {
                            if self.arc_pts.last().is_none_or(|f| dist(*f, p) > 1e-9) {
                                self.arc_pts.push(p);
                            }
                        } else if let Some(c) = arc_shape(self.arc_mode, &self.arc_pts, p).filter(|c| c.nodes.iter().any(|n| n.has_in || n.has_out)) {
                            self.arc_pts.clear();
                            self.add_shape(c);
                        }
                    }
                }
                if let (Some(sn), false) = (hover_snap, self.arc_pts.is_empty()) {
                    if let Some(c) = arc_shape(self.arc_mode, &self.arc_pts, sn.to) {
                        let pts = self.screen_pts(&view, &c);
                        painter.add(Shape::line(pts, Stroke::new(1.0, theme::accent())));
                    }
                }
                let next = match (self.arc_mode, self.arc_pts.len()) {
                    (1, 0) => i18n::t("click the arc's center"),
                    (1, 1) => i18n::t("click where the arc starts"),
                    (_, 0) => i18n::t("click where the arc starts"),
                    (0, 2) => i18n::t("click a point the arc passes through"),
                    _ => i18n::t("click the arc's end"),
                };
                status = format!("{status}   {next}");
            }
            Tool::Freehand => {
                if drag_started {
                    self.freehand = vec![press_w];
                }
                if !self.freehand.is_empty() {
                    if let Some(w) = hover_w {
                        // a point every 2 screen px is plenty: the fit smooths the rest
                        if self.freehand.last().is_some_and(|l| dist(*l, w) * self.zoom() >= 2.0) {
                            self.freehand.push(w);
                        }
                    }
                    let pts: Vec<egui::Pos2> = self.freehand.iter().map(|p| view.to_screen(*p)).collect();
                    painter.add(Shape::line(pts, Stroke::new(1.5, theme::accent())));
                    status = format!("{status}   draw; end where you started to close the shape");
                    if resp.drag_stopped() {
                        let stroke = std::mem::take(&mut self.freehand);
                        if let Some(c) = freehand_contour(&stroke, self.px(SNAP_PX) / self.zoom()) {
                            self.add_shape(c);
                        }
                    }
                }
            }
            Tool::Measure => {
                if clicked {
                    if let Some(w) = hover_w {
                        if self.measure.len() >= 2 {
                            self.measure.clear();
                            self.measure_text.clear();
                        }
                        self.measure.push(self.snapped(w));
                        if self.measure.len() == 2 {
                            let (a, b) = (self.measure[0], self.measure[1]);
                            let d = &self.doc;
                            self.measure_text = crate::i18n::tf("Distance {d}, ΔX {dx}, ΔY {dy}", &[("d", &units::fmt(d, dist(a, b))), ("dx", &units::fmt(d, (b.x - a.x).abs())), ("dy", &units::fmt(d, (b.y - a.y).abs()))]);
                        }
                    }
                }
                self.measure_seg = None;
                if let Some(&a) = self.measure.first() {
                    let b = self.measure.get(1).copied().or(hover_snap.map(|s| s.to)).unwrap_or(a);
                    self.measure_seg = Some((a, b));
                    painter.extend(gcarve_ui::widgets::dashed(&[view.to_screen(a), view.to_screen(b)], painter.clip_rect(), Stroke::new(1.0, theme::orange()), 4.0, 3.0));
                    painter.circle_filled(view.to_screen(a), 3.0, theme::orange());
                    painter.circle_filled(view.to_screen(b), 3.0, theme::orange());
                    let d = &self.doc;
                    status = if self.measure.len() == 2 { self.measure_text.clone() } else { format!("{status}   Distance {}", units::fmt(d, dist(a, b))) };
                }
            }
            Tool::Dimension => {
                // A dimension ties to shapes: each end is a corner (node) or a straight side. Empty space is not an
                // end (owner 2026-11-12: "I want it to connect to objects not nothing"); Measure is for loose points.
                let pick: Option<DimPick> = hover_w.and_then(|w| {
                    let sn = self.snap_at(w, &BTreeSet::new());
                    if sn.kind == 2 && sn.node >= 0 && self.doc.find(sn.shape).is_some() {
                        Some((sn.to, (sn.shape, sn.node), None))
                    } else {
                        self.side_at(w).map(|(id, n, p, q)| (pt((p.x + q.x) / 2.0, (p.y + q.y) / 2.0), (id, -n - 2), Some((p, q)))) // a side: node n, kept as -n - 2
                    }
                });
                if self.dim_pts.len() < 2 {
                    match pick {
                        Some((_, _, Some((p, q)))) => {
                            painter.line_segment([view.to_screen(p), view.to_screen(q)], Stroke::new(3.0, theme::accent())); // this side will be taken
                        }
                        Some((at, _, None)) => {
                            painter.circle_filled(view.to_screen(at), 5.0, theme::accent()); // this corner will be taken
                        }
                        None => {}
                    }
                }
                if dbl && self.dim_pts.is_empty() {
                    if let Some(dh) = self.hit_dimension(screen) {
                        self.sel_dim = dh as i32;
                        self.open_dim_popup(dh, screen);
                    }
                } else if clicked && self.dim_pts.len() < 2 && !(self.dim_pts.is_empty() && pick.is_none() && self.hit_dimension(screen).is_some()) {
                    match pick {
                        None => self.refuse(i18n::t("Dimension: click a corner or a straight side of a shape. It highlights when the click will take it. (Measure is the tool for loose points.)")),
                        Some((_, anchor, Some((p, q)))) if self.dim_anchors.first() == Some(&anchor) => {
                            // the same side again: its own length, corner to corner
                            let n = -anchor.1 - 2;
                            let cnt = self.doc.find(anchor.0).map_or(1, |s| s.c.nodes.len() as i32);
                            self.dim_pts = vec![p, q];
                            self.dim_anchors = vec![(anchor.0, n), (anchor.0, (n + 1) % cnt)];
                        }
                        Some((at, anchor, _)) => {
                            if self.dim_anchors.first() != Some(&anchor) {
                                self.dim_pts.push(at);
                                self.dim_anchors.push(anchor);
                            }
                        }
                    }
                } else if clicked && self.dim_pts.len() >= 2 {
                    // (a first click on an existing dimension picks nothing: 0.1.35 crashed here reading two points)
                    if let Some(w) = hover_w {
                        let (a, b) = (self.dim_pts[0], self.dim_pts[1]);
                        self.doc.checkpoint();
                        let end = |(s, n): (i32, i32)| if n <= -2 { (s, -n - 2, true) } else { (s, n, false) };
                        let (sa, sb) = (end(self.dim_anchors[0]), end(self.dim_anchors[1]));
                        let mut d = Dimension { a, b, shape_a: sa.0, node_a: sa.1, edge_a: sa.2, shape_b: sb.0, node_b: sb.1, edge_b: sb.2, axis: if sa.2 || sb.2 { 4 } else { 0 }, ..Default::default() };
                        self.doc.dimensions.push(d.clone());
                        self.doc.refresh_dimensions(); // a side dimension gets its direction here
                        let k = self.doc.dimensions.len() - 1;
                        d = self.doc.dimensions[k].clone();
                        let (ea, eb) = d.ends();
                        self.doc.dimensions[k].offset = dim_offset(ea, eb, w);
                        self.dim_pts.clear();
                        self.dim_anchors.clear();
                        self.sel_dim = k as i32;
                        self.status = i18n::tf("Dimension added: {b}. Type a length or a variable to set the size, or press Esc to only measure", &[("b", &(units::fmt(&self.doc, d.length())))]);
                        self.mutated();
                        self.open_dim_popup(k, screen); // straight to the length box, like sketching in CAD
                    }
                }
                if let (Some(&a), Some(hw)) = (self.dim_pts.first(), hover_w) {
                    // the preview is the dimension the next click makes: square across from a side, like the real one
                    let second = self.dim_pts.get(1).map(|b| (*b, self.dim_anchors[1])).or(pick.map(|p| (p.0, p.1)));
                    let (b, anchor_b) = second.unwrap_or((hw, (-1, -1)));
                    let side_of = |(s, n): (i32, i32)| -> Option<(Pt, Pt)> {
                        let sh = self.doc.find(s).filter(|_| n <= -2)?;
                        let (i, cnt) = ((-n - 2) as usize, sh.c.nodes.len());
                        Some((sh.c.nodes.get(i)?.p, sh.c.nodes[(i + 1) % cnt].p))
                    };
                    let mut d = Dimension { a, b, ..Default::default() };
                    if let Some((p, q)) = side_of(self.dim_anchors[0]).or(side_of(anchor_b)).filter(|(p, q)| dist(*p, *q) > 1e-9) {
                        d.axis = 4;
                        d.vertex = pt(-(q.y - p.y), q.x - p.x) * (1.0 / dist(p, q));
                    }
                    let (ea, eb) = d.ends();
                    d.offset = if self.dim_pts.len() == 2 { dim_offset(ea, eb, hw) } else { 0.5 };
                    if dist(ea, eb) > 1e-9 {
                        self.paint_dimension(painter, &view, &d, true, true);
                    }
                    status = format!("{status}   {}", if self.dim_pts.len() == 1 { i18n::t("now the second corner or side (the same side again = its own length)") } else { i18n::t("click where the dimension line goes") });
                } else {
                    status = format!("{status}   {}", i18n::t("click a corner or a straight side of a shape (a side highlights)"));
                }
            }
            Tool::Corner => {
                // VCarve's Create Fillets: hover a sharp corner = red preview + ✓, hover a fillet / dogbone = the sharp
                // corner it came from + ✕ (click takes it off), a corner that can't take it = ⊘
                if let Some(w) = hover_w {
                    let pick = self.corner_pick(screen, w);
                    if let Some((_, _, ref c, kind)) = pick {
                        if let Some(c) = c {
                            let pts = self.screen_pts(&view, c);
                            painter.add(Shape::line(pts, Stroke::new(2.0, egui::Color32::from_rgb(0xe5, 0x48, 0x4d))));
                        }
                        cursor_badge(painter, screen, kind);
                    }
                    if clicked {
                        match pick {
                            Some((id, k, Some(c), kind)) => self.corner_apply(id, k, c, kind == Badge::Remove),
                            Some(_) => self.status = i18n::t("Corners: that corner isn't between two straight lines, or its sides are too short for this radius").into(),
                            None => {}
                        }
                    }
                }
                status = format!("{status}   {}", i18n::t("click a corner to round it or add a dogbone, click one again to take it off"));
            }
            Tool::Angle => {
                if clicked {
                    if let Some(w) = hover_w {
                        let sn = self.snap_at(w, &BTreeSet::new());
                        if self.dim_pts.len() < 2 {
                            if self.dim_pts.last().is_none_or(|f| dist(*f, sn.to) > 1e-9) {
                                self.dim_pts.push(sn.to);
                                self.dim_anchors.push(if sn.node >= 0 { (sn.shape, sn.node) } else { (-1, -1) });
                            }
                        } else {
                            // corner, first arm, second arm: the arc sits at the first arm's distance (at most 2 in)
                            let (v, a, b) = (self.dim_pts[0], self.dim_pts[1], sn.to);
                            let (sa, sb) = (self.dim_anchors[1], if sn.node >= 0 { (sn.shape, sn.node) } else { (-1, -1) });
                            let r = (dist(v, a).min(dist(v, b)) * 0.6).clamp(0.05, 2.0);
                            self.doc.checkpoint();
                            let d = Dimension { a, b, vertex: v, offset: r, axis: 3, shape_a: sa.0, node_a: sa.1, shape_b: sb.0, node_b: sb.1, ..Default::default() };
                            self.status = i18n::tf("Angle added: {d}°", &[("d", &format!("{:.1}", d.degrees()))]);
                            self.doc.dimensions.push(d);
                            self.dim_pts.clear();
                            self.dim_anchors.clear();
                            self.mutated();
                        }
                    }
                }
                if let (Some(&v), Some(hw)) = (self.dim_pts.first(), hover_w) {
                    let to = hover_snap.map(|s| s.to).unwrap_or(hw);
                    if self.dim_pts.len() == 1 {
                        painter.extend(gcarve_ui::widgets::dashed(&[view.to_screen(v), view.to_screen(to)], painter.clip_rect(), Stroke::new(1.0, theme::accent()), 4.0, 3.0));
                    } else {
                        let a = self.dim_pts[1];
                        let r = (dist(v, a).min(dist(v, to)) * 0.6).clamp(0.05, 2.0);
                        self.paint_dimension(painter, &view, &Dimension { a, b: to, vertex: v, offset: r, axis: 3, ..Default::default() }, true, true);
                    }
                    status = format!("{status}   {}", if self.dim_pts.len() == 1 { i18n::t("click a point on the first arm") } else { i18n::t("click a point on the second arm") });
                } else {
                    status = format!("{status}   click the corner of the angle");
                }
            }
            Tool::Text => {
                if clicked {
                    self.requests.push(Request::Text(false));
                }
                status = format!("{status}   click to place text");
            }
        }
        if resp.drag_stopped() {
            self.touch_pan = false;
        }
        if resp.drag_stopped() && matches!(self.drag, Drag::Move | Drag::Node | Drag::Marquee | Drag::ReliefMove | Drag::Scale(_) | Drag::Rotate | Drag::Pivot) {
            if matches!(self.drag, Drag::Scale(_) | Drag::Rotate) {
                let m = self.xf_last;
                self.texts_follow(&m);
            }
            // all sheets shown: a selection dropped on another sheet's board moves to that sheet
            if self.drag == Drag::Move && self.drop_on_other_sheet().is_some() {
                self.gen_stale = false;
            }
            self.drag = Drag::None;
            self.snap_mark = None;
            if self.gen_stale {
                self.gen_stale = false;
                self.touch();
            }
        }
        if !matches!(self.tool, Tool::Select | Tool::Nodes) && resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let _ = rect;
        status // Qt cursorText: the pointer only (the inspector shows the selection size)
    }

    /// The shape being dragged out (None while too small to count as a drag, i.e. a click).
    fn preview_shape(&self) -> Option<Contour> {
        let (a, b) = (self.box_a, self.box_b);
        let zoom = self.zoom();
        match self.tool {
            Tool::Polygon | Tool::Star => {
                let r = dist(a, b);
                let rot = (b.y - a.y).atan2(b.x - a.x) - PI / 2.0;
                (r * zoom >= 3.0).then(|| if self.tool == Tool::Polygon { make_polygon(a, r, self.polygon_sides, rot) } else { make_star(a, r, r * self.star_ratio, self.star_points, rot) })
            }
            _ => {
                let (w, h) = ((b.x - a.x).abs(), (b.y - a.y).abs());
                (w * zoom >= 3.0 && h * zoom >= 3.0).then(|| if self.tool == Tool::Rect { make_rect(a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y)) } else { make_ellipse((a.x + b.x) / 2.0, (a.y + b.y) / 2.0, w / 2.0, h / 2.0) })
            }
        }
    }

    /// Inspector / node popup: node position in inches.
    pub fn node_at(&self, shape: i32, node: i32) -> Option<Pt> {
        self.doc.find(shape).and_then(|s| usize::try_from(node).ok().and_then(|i| s.c.nodes.get(i))).map(|n| n.p)
    }

    /// Node tool context menu: remove the node, or toggle corner/smooth (`convert`).
    pub fn remove_node(&mut self, shape: i32, node: i32) {
        self.node_set.clear(); // node numbers are about to change
        let Some(s) = self.doc.find(shape) else { return };
        if node < 0 || node as usize >= s.c.nodes.len() {
            return;
        }
        self.doc.checkpoint();
        let s = self.doc.find_mut(shape).unwrap();
        geom::remove_node(&mut s.c, node as usize);
        shift_node_binds(&mut s.bind, node, -1);
        let n = s.c.nodes.len();
        if n == 2 {
            s.c.closed = false;
        }
        self.doc.shift_dimension_nodes(shape, node, -1);
        if n < 2 {
            self.doc.shapes.retain(|s| s.id != shape);
            self.sel.remove(&shape);
        }
        self.node_idx = -1;
        self.mutated();
    }

    /// Delete with several nodes picked: all of them go, as one undo step. A shape left with fewer than two
    /// nodes goes with them.
    pub fn remove_nodes(&mut self) {
        let picked: Vec<(i32, usize)> = self.node_set.iter().rev().copied().collect(); // highest index first
        if picked.is_empty() {
            return;
        }
        self.doc.checkpoint();
        for (shape, node) in picked {
            let Some(s) = self.doc.find_mut(shape) else { continue };
            if node >= s.c.nodes.len() {
                continue;
            }
            geom::remove_node(&mut s.c, node);
            shift_node_binds(&mut s.bind, node as i32, -1);
            let n = s.c.nodes.len();
            if n == 2 {
                s.c.closed = false;
            }
            self.doc.shift_dimension_nodes(shape, node as i32, -1);
            if n < 2 {
                self.doc.shapes.retain(|s| s.id != shape);
                self.sel.remove(&shape);
            }
        }
        self.node_set.clear();
        self.node_idx = -1;
        self.mutated();
    }

    pub fn insert_node_after(&mut self, shape: i32, node: i32) {
        self.node_set.clear(); // node numbers are about to change
        let Some(s) = self.doc.find(shape) else { return };
        if node < 0 || node as usize >= seg_count(&s.c) {
            return;
        }
        self.doc.checkpoint();
        let s = self.doc.find_mut(shape).unwrap();
        split_segment(&mut s.c, node as usize, 0.5);
        shift_node_binds(&mut s.bind, node + 1, 1);
        self.doc.shift_dimension_nodes(shape, node + 1, 1);
        self.node_shape = shape;
        self.node_idx = node + 1;
        self.mutated();
    }

    /// Node tool ▸ right-click ▸ Make Start Point: the closed shape's node order is rotated so this node is the
    /// first one (profiles with "Start at the vector's first node" begin their cut there).
    pub fn make_start_point(&mut self, shape: i32, node: i32) {
        let Some(s) = self.doc.find(shape) else { return };
        if !s.c.closed || node <= 0 || node as usize >= s.c.nodes.len() {
            self.status = if s.c.closed && node == 0 { i18n::t("That node already is the start point.").into() } else { i18n::t("Start points are for closed shapes: pick a node of one.").into() };
            return;
        }
        // node-level variables and dimensions are numbered by node: rotating would point them at other nodes
        if s.bind.keys().any(|k| k.as_bytes().first().is_some_and(|b| matches!(b, b'n' | b's')) && k.contains('.')) || self.doc.dimensions.iter().any(|d| d.shape_a == shape || d.shape_b == shape) {
            self.status = i18n::t("This shape has node bindings or dimensions on its nodes: remove them first, then set the start point.").into();
            return;
        }
        self.doc.checkpoint();
        self.doc.find_mut(shape).unwrap().c.nodes.rotate_left(node as usize);
        self.node_idx = 0;
        self.mutated();
        self.status = i18n::t("Start point set: toolpaths with \"Start at the vector's first node\" begin here.").into();
    }

    pub fn toggle_node_smooth(&mut self, shape: i32, node: i32) {
        let Some(p) = self.node_at(shape, node) else { return };
        let view = self.view.as_ref().unwrap();
        let s = view.to_screen(p);
        self.sel.insert(shape);
        self.double_click_nodes(s, p);
    }
}

/// signed distance of q from the line a-b along the left normal
fn dim_offset(a: Pt, b: Pt, q: Pt) -> f64 {
    let d = b - a;
    let l = dist(a, b);
    if l < 1e-12 {
        return 0.5;
    }
    let n = pt(-d.y / l, d.x / l);
    (q.x - a.x) * n.x + (q.y - a.y) * n.y
}

/// Keeps `n<i>.x` / `s<i>.len` bindings pointing at the same nodes after an insert (+1) or remove (-1) at `at`.
pub fn shift_node_binds(bind: &mut gcarve_core::document::Bind, at: i32, delta: i32) {
    let old = std::mem::take(bind);
    for (k, e) in old {
        let kind = k.as_bytes().first().copied();
        let Some(dot) = k.find('.') else { bind.insert(k, e); continue };
        if !matches!(kind, Some(b'n') | Some(b's')) || dot < 2 || !k.as_bytes()[1].is_ascii_digit() {
            bind.insert(k, e);
            continue;
        }
        let Ok(mut i) = k[1..dot].parse::<i32>() else { bind.insert(k, e); continue };
        if delta < 0 && i == at {
            continue; // the node was removed: drop its bindings
        }
        if i >= at {
            i += delta;
        }
        bind.insert(format!("{}{}{}", k.as_bytes()[0] as char, i, &k[dot..]), e);
    }
}

/// a freehand stroke as a vector: closed when it ends within `close` of its start, straight runs thinned, round
/// runs fitted with arcs (0.01 in); None for a stroke too short to keep
pub(crate) fn freehand_contour(stroke: &[Pt], close: f64) -> Option<gcarve_core::geom::Contour> {
    if stroke.len() < 3 {
        return None;
    }
    let closed = stroke.len() > 8 && dist(stroke[0], stroke[stroke.len() - 1]) <= close;
    let raw = make_polyline(if closed { &stroke[..stroke.len() - 1] } else { stroke }, closed);
    let thin = gcarve_core::vecops::simplify_contours(&[raw], 0.0025).pop()?;
    let c = gcarve_core::vecops::refit_arcs(&thin, 0.01);
    (gcarve_core::geom::bounds(&c).w().max(gcarve_core::geom::bounds(&c).h()) > 0.01).then_some(c)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_freehand_loop_closes_into_a_few_curves() {
        use gcarve_core::geom::{bounds, pt};
        // a hand-drawn circle of 2 in radius, 200 points with a little wobble, ending just short of the start
        let stroke: Vec<_> = (0..200).map(|i| { let a = i as f64 / 199.0 * 6.2; let r = 2.0 + 0.003 * (i as f64 * 1.7).sin(); pt(r * a.cos(), r * a.sin()) }).collect();
        let c = super::freehand_contour(&stroke, 0.3).unwrap();
        let b = bounds(&c);
        assert!(c.closed && c.nodes.len() < 40 && (b.w() - 4.0).abs() < 0.1, "{} nodes, {b:?}", c.nodes.len());
        // an open wiggle stays open; a click (two points) is no shape
        let line: Vec<_> = (0..50).map(|i| pt(i as f64 * 0.1, 0.0)).collect();
        assert!(!super::freehand_contour(&line, 0.3).unwrap().closed);
        assert!(super::freehand_contour(&line[..2], 0.3).is_none());
    }

    use super::*;
    use gcarve_core::geom::make_rect;

    #[test]
    fn snapping_nodes_then_grid() {
        let mut c = Canvas { view: Some(View { zoom: 200.0, origin: Pos2::ZERO }), ..Default::default() };
        c.doc.add(make_rect(1.0, 1.0, 3.0, 2.0), None);
        assert_eq!(c.snap_at(pt(1.01, 1.01), &BTreeSet::new()).kind, 0); // snapping off
        c.snap = true;
        let s = c.snap_at(pt(1.01, 1.01), &BTreeSet::new());
        assert!(s.kind == 2 && s.to == pt(1.0, 1.0) && s.shape == 1 && s.node == 0);
        let s = c.snap_at(pt(2.43, 1.52), &BTreeSet::new());
        assert!(s.kind == 1 && (s.to.x - 2.4).abs() < 1e-12 && (s.to.y - 1.5).abs() < 1e-12, "{s:?}"); // 0.1 in grid at 200 px/in
        assert_eq!(c.snap_at(pt(1.01, 1.01), &BTreeSet::from([1])).kind, 1); // excluded shape
        // object snaps: midpoint, centre, on an edge
        let s = c.snap_at(pt(2.01, 1.99), &BTreeSet::new());
        assert!(s.what == "midpoint" && s.to == pt(2.0, 2.0) && s.node == -1, "{s:?}");
        let s = c.snap_at(pt(2.02, 1.51), &BTreeSet::new());
        assert!(s.what == "centre" && s.to == pt(2.0, 1.5), "{s:?}");
        let s = c.snap_at(pt(1.4, 1.01), &BTreeSet::new());
        assert!(s.what == "on edge" && (s.to.y - 1.0).abs() < 1e-12 && (s.to.x - 1.4).abs() < 1e-9, "{s:?}");
        // circle: quadrants and centre, and always on for the dimension tool even with Snap off
        c.doc.add(make_ellipse(5.0, 5.0, 1.0, 1.0), None);
        c.snap = false;
        c.tool = Tool::Dimension;
        let s = c.snap_at(pt(6.01, 5.02), &BTreeSet::new());
        assert!(s.kind == 2 && (s.to.x - 6.0).abs() < 1e-9 && (s.to.y - 5.0).abs() < 1e-9, "{s:?}");
        let s = c.snap_at(pt(5.01, 4.99), &BTreeSet::new());
        assert!(s.what == "centre" && (s.to.x - 5.0).abs() < 1e-9, "{s:?}");
        c.tool = Tool::Select;
        c.snap = true;
        assert_eq!(c.hit_shape(pt(2.0, 1.02)), Some(1));
        assert_eq!(c.hit_shape(pt(2.0, 1.5)), None);
    }

    #[test]
    fn snap_kinds_distance_and_fixed_grid() {
        use crate::dialogs::prefs::*;
        let mut c = Canvas { view: Some(View { zoom: 200.0, origin: Pos2::ZERO }), snap: true, ..Default::default() };
        c.doc.add(make_rect(1.0, 1.0, 3.0, 2.0), None);
        let at = |c: &Canvas, x, y| c.snap_at(pt(x, y), &BTreeSet::new());
        // points off: the corner falls through to the edge, midpoints off: to the edge too
        c.snap_prefs.kinds = SNAP_ALL & !SNAP_POINTS;
        assert_eq!(at(&c, 1.01, 1.01).what, "on edge");
        c.snap_prefs.kinds = SNAP_ALL & !SNAP_MIDPOINTS;
        assert_eq!(at(&c, 2.01, 1.99).what, "quadrant", "a rectangle's edge midpoint is also a quadrant");
        c.snap_prefs.kinds = SNAP_ALL & !SNAP_MIDPOINTS & !SNAP_QUADRANTS;
        assert_eq!(at(&c, 2.01, 1.99).what, "on edge");
        c.snap_prefs.kinds = SNAP_ALL & !SNAP_CENTRES;
        assert_eq!(at(&c, 2.02, 1.51).kind, 1, "center off: grid");
        c.snap_prefs.kinds = SNAP_ALL & !SNAP_EDGE;
        assert_eq!(at(&c, 1.4, 1.01).kind, 1, "edge off: grid");
        c.snap_prefs.kinds = SNAP_ALL & !SNAP_GRID;
        assert_eq!(at(&c, 2.43, 1.52).kind, 0, "grid off: free point");
        // Measure keeps object snaps with Snap off, but never the grid; the boxes still apply
        c.snap = false;
        c.tool = Tool::Measure;
        c.snap_prefs.kinds = SNAP_ALL;
        assert_eq!(at(&c, 1.01, 1.01).what, "point");
        assert_eq!(at(&c, 2.43, 1.52).kind, 0);
        c.snap_prefs.kinds = SNAP_ALL & !SNAP_POINTS & !SNAP_EDGE;
        assert_eq!(at(&c, 1.01, 1.01).kind, 0);
        // snap distance in px: 8 px = 0.04 in at 200 px/in, 2 px = 0.01 in
        c.snap_prefs.kinds = SNAP_ALL;
        assert_eq!(at(&c, 1.03, 1.0).what, "point");
        c.snap_prefs.px = 2.0;
        assert_eq!(at(&c, 1.03, 1.0).what, "on edge");
        // fixed grid spacing (inches)
        c.tool = Tool::Select;
        c.snap = true;
        c.grid.spacing = 0.25;
        let s = at(&c, 2.4, 1.6);
        assert!(s.kind == 1 && (s.to.x - 2.5).abs() < 1e-12 && (s.to.y - 1.5).abs() < 1e-12, "{s:?}");
    }

    #[test]
    fn arc_and_node_binds() {
        let c = arc_through(pt(0.0, 0.0), pt(1.0, 1.0), pt(2.0, 0.0));
        let b = bounds(&c);
        assert!((b.y1 - 1.0).abs() < 1e-3 && (b.w() - 2.0).abs() < 1e-6);
        let mut bind = gcarve_core::document::Bind::new();
        bind.insert("n2.x".into(), "a".into());
        bind.insert("s3.len".into(), "b".into());
        bind.insert("w".into(), "c".into());
        shift_node_binds(&mut bind, 2, 1);
        assert!(bind.contains_key("n3.x") && bind.contains_key("s4.len") && bind.contains_key("w"));
        shift_node_binds(&mut bind, 3, -1);
        assert!(!bind.contains_key("n3.x") && bind.contains_key("s3.len"));
    }
}

impl Canvas {
    /// Corner tool: what a click at the pointer would do. A node or curve of an existing fillet / dogbone → put the
    /// sharp corner back (Remove); a corner node → the chosen fillet (Add); None when nothing is near. The contour is
    /// the result to preview (None = this corner can't take it).
    fn corner_pick(&self, s: Pos2, w: Pt) -> Option<(i32, usize, Option<Contour>, Badge)> {
        let view = self.view.as_ref()?;
        let shapes = || self.doc.shapes.iter().filter(|sh| sh.text == 0 && self.doc.shape_editable(sh));
        // the nearest node within reach
        let mut best: Option<(f64, i32, usize)> = None;
        for sh in shapes() {
            for (i, nd) in sh.c.nodes.iter().enumerate() {
                let d = (view.to_screen(nd.p) - s).length() as f64;
                if d <= self.px(NODE_PX) * 1.5 && best.is_none_or(|b| d < b.0) {
                    best = Some((d, sh.id, i));
                }
            }
        }
        // else a curve under the pointer (the middle of a fillet)
        if best.is_none() {
            if let Some(id) = self.hit_shape(w) {
                let sh = self.doc.find(id)?;
                best = Some((0.0, id, nearest(&sh.c, w).seg));
            }
        }
        let (_, id, k) = best?;
        let c = &self.doc.find(id)?.c;
        if let Some((back, _)) = gcarve_core::vecops::sharpen_at(c, k) {
            return Some((id, k, Some(back), Badge::Remove));
        }
        let n = c.nodes.len();
        if !c.closed && (k == 0 || k + 1 == n) {
            return None;
        }
        let size = units::get(&self.doc, &self.corner_size, true).ok().filter(|v| *v > 0.0);
        let r = size.map(|v| if self.corner_style == 2 { v } else { v + 0.0005 }); // a hair over the bit radius, as dogbone_selection
        let at = |r: f64| gcarve_core::vecops::corner_at(c, k, r, self.corner_style, Some(w));
        let mut out = r.and_then(at);
        // a round too big for the corner's sides: the largest that fits (VCarve does the same). A dogbone is the
        // bit's size, so a smaller one would be no use.
        if let (None, 2, Some(r)) = (&out, self.corner_style, r) {
            let (mut lo, mut hi) = (0.0, r);
            for _ in 0..24 {
                let mid = (lo + hi) / 2.0;
                if at(mid).is_some() { lo = mid } else { hi = mid }
            }
            out = (lo > 0.002).then(|| at(lo)).flatten();
        }
        let kind = if out.is_some() { Badge::Add } else { Badge::No };
        Some((id, k, out, kind))
    }

    /// Corner tool click: the shape takes the previewed outline (one undo step); node bindings and dimensions on nodes
    /// after the corner follow
    fn corner_apply(&mut self, id: i32, k: usize, c: Contour, removing: bool) {
        let Some(old) = self.doc.find(id).map(|s| s.c.clone()) else { return };
        self.doc.checkpoint();
        let sh = self.doc.find_mut(id).unwrap();
        if removing {
            let removed = gcarve_core::vecops::sharpen_at(&old, k).map(|r| r.1).unwrap_or_default();
            sh.c = c;
            for &i in removed.iter().rev() {
                shift_node_binds(&mut sh.bind, i as i32, -1);
            }
            for &i in removed.iter().rev() {
                self.doc.shift_dimension_nodes(id, i as i32, -1);
            }
        } else {
            let added = c.nodes.len() as i32 - old.nodes.len() as i32;
            sh.c = c;
            shift_node_binds(&mut sh.bind, k as i32 + 1, added);
            self.doc.shift_dimension_nodes(id, k as i32 + 1, added);
        }
        self.mutated();
    }
}

#[cfg(test)]
mod node_set_tests {
    use super::*;
    use gcarve_core::geom::make_rect;

    #[test]
    fn several_picked_nodes_move_and_go_together() {
        let mut c = Canvas::default();
        let id = c.doc.add(make_rect(0.0, 0.0, 4.0, 2.0), None);
        c.sel = BTreeSet::from([id]);
        c.tool = Tool::Nodes;
        // the right side's two corners picked (as Shift-click leaves them), then dragged 1 in to the right by one of them
        let right: Vec<usize> = c.doc.find(id).unwrap().c.nodes.iter().enumerate().filter(|(_, n)| n.p.x > 3.9).map(|(i, _)| i).collect();
        assert_eq!(right.len(), 2);
        c.node_set = right.iter().map(|i| (id, *i)).collect();
        (c.node_shape, c.node_idx, c.node_part) = (id, right[0] as i32, 0);
        c.orig_c = c.doc.find(id).unwrap().c.clone();
        c.orig_multi = vec![(id, c.orig_c.clone())];
        c.snap = false;
        c.apply_node_drag(pt(1.0, 0.0));
        let b = bounds(&c.doc.find(id).unwrap().c);
        assert!((b.x1 - 5.0).abs() < 1e-9 && b.x0.abs() < 1e-9 && (b.y1 - 2.0).abs() < 1e-9, "the side moved as a side: {b:?}");
        // a box dragged over the left half picks the two left corners; with the key held it adds the right ones
        c.undo();
        c.node_set.clear();
        c.marquee_add = false;
        c.marquee_nodes(pt(-1.0, -1.0), pt(1.0, 3.0));
        assert!(c.node_set.len() == 2 && c.node_set.iter().all(|(_, i)| c.doc.find(id).unwrap().c.nodes[*i].p.x < 0.1), "{:?}", c.node_set);
        c.marquee_add = true;
        c.marquee_nodes(pt(3.0, -1.0), pt(5.0, 3.0));
        assert_eq!(c.node_set.len(), 4);
        c.node_set = right.iter().map(|i| (id, *i)).collect();
        c.apply_node_drag(pt(1.0, 0.0));
        // Delete takes both in one undo step, and the selection of nodes is empty after
        c.delete_selected();
        assert_eq!(c.doc.find(id).unwrap().c.nodes.len(), 2);
        assert!(c.node_set.is_empty() && c.node_idx < 0);
        c.undo();
        assert_eq!(c.doc.find(id).unwrap().c.nodes.len(), 4);
    }
}

#[cfg(test)]
mod corner_tab_tool_tests {
    use super::*;

    #[test]
    fn the_corner_tool_changes_one_corner_and_takes_it_off_again() {
        let mut c = Canvas { tool: Tool::Corner, ..Default::default() };
        let id = c.doc.add(make_rect(0.0, 0.0, 10.0, 6.0), None);
        c.corner_style = 2;
        c.corner_size = "1".into();
        let sq = c.doc.find(id).unwrap().c.clone();
        let round = gcarve_core::vecops::corner_at(&sq, 1, 1.0, 2, None).unwrap();
        c.corner_apply(id, 1, round, false);
        let n = c.doc.find(id).unwrap().c.nodes.len();
        assert!(n > 4, "the corner became a round: {n} nodes");
        assert!(c.doc.undo() && c.doc.find(id).unwrap().c.nodes.len() == 4, "one undo puts it back");
        assert!(c.doc.redo());
        // clicking the round again: the sharp corner comes back
        let (back, _) = gcarve_core::vecops::sharpen_at(&c.doc.find(id).unwrap().c, 1).unwrap();
        c.corner_apply(id, 1, back, true);
        assert_eq!(c.doc.find(id).unwrap().c.nodes.len(), 4, "sharp again");

        // the arc kinds: through three points, round a centre the shorter way, a half circle on two points
        let b = |c: &Contour| bounds(c);
        let half = arc_shape(2, &[pt(0.0, 0.0)], pt(2.0, 0.0)).unwrap();
        assert!((b(&half).y0 + 1.0).abs() < 1e-6 && b(&half).y1.abs() < 1e-6, "{:?}", b(&half));
        let quarter = arc_shape(1, &[pt(0.0, 0.0), pt(1.0, 0.0)], pt(0.0, 5.0)).unwrap();
        let end = quarter.nodes.last().unwrap().p;
        assert!(dist(end, pt(0.0, 1.0)) < 1e-6, "ends on the circle towards the click: {end:?}");
        assert!(arc_shape(1, &[pt(0.0, 0.0)], pt(1.0, 0.0)).is_some_and(|c| c.nodes.iter().all(|n| !n.has_out)), "only a line so far");
        assert!(arc_shape(0, &[pt(0.0, 0.0), pt(2.0, 0.0)], pt(1.0, 1.0)).is_some());

    }
}

/// what a click will do, drawn at the pointer (VCarve's tool cursors)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Badge {
    Add,
    Remove,
    No,
}

/// a small round badge just below right of the pointer: green + (add), red ✕ (remove / delete), grey ⊘ (can't)
pub(crate) fn cursor_badge(painter: &egui::Painter, at: Pos2, kind: Badge) {
    let c = at + egui::vec2(14.0, 14.0);
    let (fill, line) = match kind {
        Badge::Add => (egui::Color32::from_rgb(0x2f, 0xa8, 0x5a), egui::Color32::WHITE),
        Badge::Remove => (egui::Color32::from_rgb(0xe5, 0x48, 0x4d), egui::Color32::WHITE),
        Badge::No => (egui::Color32::from_rgb(0x6b, 0x6e, 0x76), egui::Color32::WHITE),
    };
    painter.circle(c, 7.0, fill, Stroke::new(1.0, egui::Color32::from_rgb(0x1b, 0x1c, 0x1f)));
    let s = Stroke::new(1.8, line);
    let d = 3.2;
    match kind {
        Badge::Add => {
            painter.line_segment([c - egui::vec2(d, 0.0), c + egui::vec2(d, 0.0)], s);
            painter.line_segment([c - egui::vec2(0.0, d), c + egui::vec2(0.0, d)], s);
        }
        Badge::Remove => {
            painter.line_segment([c - egui::vec2(d, d), c + egui::vec2(d, d)], s);
            painter.line_segment([c + egui::vec2(-d, d), c + egui::vec2(d, -d)], s);
        }
        Badge::No => {
            painter.circle_stroke(c, d + 0.5, s);
            painter.line_segment([c + egui::vec2(-d, d), c + egui::vec2(d, -d)], s);
        }
    }
}
