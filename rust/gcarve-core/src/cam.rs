// "And in the cutting of stones, to set them, and in carving of wood, to make any manner of cunning work." Exodus 35:33 (KJV)
//! CAM operations: tools, job setup, toolpath generation (C++ `core/cam.*`). Produces the post-processor IR (job.rs).
//! Offsets and booleans go through clipper2-rust with the same calls and precision as the C++ engine (Clipper2 C++);
//! the v-carve medial axis uses boostvoronoi (the Rust port of the Boost.Polygon Voronoi the C++ engine vendors).

use std::collections::{BTreeMap, HashMap};
use std::f64::consts::PI;

use boostvoronoi::prelude::{Builder as VBuilder, SourceCategory};
use clipper2_rust::{difference_d, inflate_paths_d, intersect_d, is_positive, simplify_paths, union_subjects_d, EndType, FillRule, JoinType, PathD, PathsD, PointD};

use crate::arcfit::{fit_arcs, DEFAULT_MAX_SWEEP, DEFAULT_TOL};
use crate::geom::{bounds, dist, dist_to_segment, flatten, lerp, make_polyline, make_rect, nearest, pt, transformed, Affine, Contour, Pt, Rect};
use crate::job::{Job, Move, MoveType, Toolpath};
use crate::order::{optimize_order, order_toolpaths};

// ---- input types (mirror core/cam.h; to be deduped with document.rs) -------------------------------------------------

// Input types live in document.rs (one definition for the document, project files and CAM); re-exported here.
pub use crate::document::{Entry, FeedPreset, Material, Op, OpType, Side, Tool, ToolType};

/// The preset named like the board, else one named like it in another UI language (a German "Sperrholz" board uses a
/// "Plywood" preset: `feeds::same_material`)
pub fn preset_for<'a>(t: &'a Tool, material: &str) -> Option<&'a FeedPreset> {
    let key = material.to_ascii_lowercase();
    t.presets.iter().find(|p| p.material.to_ascii_lowercase() == key).or_else(|| t.presets.iter().find(|p| crate::feeds::same_material(&p.material, material)))
}

/// Base tool with the matching preset applied.
pub fn effective_tool(t: &Tool, material: &str) -> Tool {
    let mut e = t.clone();
    if let Some(p) = preset_for(t, material) {
        e.feed_xy = p.feed_xy;
        e.feed_z = p.feed_z;
        e.rpm = p.rpm;
        if p.stepdown > 0.0 {
            e.stepdown = p.stepdown;
        }
    }
    e
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CamResult {
    pub paths: Vec<Toolpath>,
    pub warnings: Vec<String>,
}

// ---- helpers --------------------------------------------------------------------------------------------------------

const PREC: i32 = 5; // clipper decimal precision (1e-5 in)
const TOL: f64 = 0.0005; // curve flattening / arc tolerance, inches
const RAMP_SEG: f64 = 0.1; // max segment length on ramping laps, so Z changes smoothly and tabs clamp cleanly

/// `std::clamp` semantics (never panics when lo > hi, unlike `f64::clamp`).
pub(crate) fn clampf(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo {
        lo
    } else if hi < v {
        hi
    } else {
        v
    }
}

pub fn rapid_to(tp: &mut Toolpath, p: Pt, z: Option<f64>) {
    tp.moves.push(Move::rapid(Some(p.x), Some(p.y), z));
}
pub fn cut_to(tp: &mut Toolpath, p: Pt, z: Option<f64>) {
    tp.moves.push(Move::linear(Some(p.x), Some(p.y), z));
}
/// where the bit actually is after the moves so far (generators must not trust their own tracked position)
fn last_xy(tp: &Toolpath, fallback: Pt) -> Pt {
    let (mut x, mut y) = (None, None);
    for m in tp.moves.iter().rev() {
        if x.is_some() && y.is_some() {
            break;
        }
        if x.is_none() {
            x = m.x;
        }
        if y.is_none() {
            y = m.y;
        }
    }
    pt(x.unwrap_or(fallback.x), y.unwrap_or(fallback.y))
}
fn last_z(tp: &Toolpath) -> Option<f64> {
    tp.moves.last().and_then(|m| m.z)
}

/// Safety net for every toolpath: a rapid that moves sideways must start and end above the surface. A sideways rapid
/// from below Z0 gets a straight lift to `retract_z` first; one aimed below Z0 stays at `retract_z` (the next feed move
/// plunges).
pub fn enforce_safe_rapids(tp: &mut Toolpath, retract_z: f64) {
    let mut out = Vec::with_capacity(tp.moves.len());
    let (mut x, mut y, mut z): (Option<f64>, Option<f64>, Option<f64>) = (None, None, None);
    for &m in &tp.moves {
        let mut mv = m;
        let moved = |a: Option<f64>, b: Option<f64>| matches!((a, b), (Some(a), Some(b)) if (a - b).abs() > 1e-9);
        let sideways = mv.kind == MoveType::Rapid && (moved(mv.x, x) || moved(mv.y, y));
        if sideways {
            if z.is_some_and(|z| z < -1e-9) {
                out.push(Move::rapid(x, y, Some(retract_z)));
                z = Some(retract_z);
            }
            if mv.z.is_some_and(|v| v < -1e-9) {
                mv.z = Some(retract_z);
            }
            if mv.z.is_none() && z.is_some_and(|z| z < -1e-9) {
                mv.z = Some(retract_z);
            }
        }
        out.push(mv);
        if mv.x.is_some() {
            x = mv.x;
        }
        if mv.y.is_some() {
            y = mv.y;
        }
        if mv.z.is_some() {
            z = mv.z;
        }
    }
    tp.moves = out;
}

/// Rounded polygon offset at the CAM tolerance: + grows, - shrinks (empty when the region vanishes)
fn offset_region(region: &PathsD, delta: f64) -> PathsD {
    inflate_paths_d(region, delta, JoinType::Round, EndType::Polygon, 2.0, PREC, TOL)
}

fn to_path(c: &Contour) -> PathD {
    let mut p: PathD = flatten(c, TOL).into_iter().map(|q| PointD::new(q.x, q.y)).collect();
    if c.closed && p.len() > 1 {
        p.pop(); // flatten repeats the start point
    }
    p
}
fn pts_of(p: &PathD) -> Vec<Pt> {
    p.iter().map(|q| pt(q.x, q.y)).collect()
}
fn contour_of(p: &PathD) -> Contour {
    make_polyline(&pts_of(p), true)
}

/// Even-odd ray cast with half-open edges, so a point level with a vertex is counted once.
fn inside(p: Pt, poly: &PathD) -> bool {
    crate::geom::point_in_poly(p, poly.len(), |i| (poly[i].x, poly[i].y))
}

/// Offset rings (levels[0] = outermost) in cut order. Parent = nearest ring one level out, so rings along one wall or
/// around one island chain together; post-order (children first) cuts each local area inside-out before moving on.
fn order_rings(levels: &[PathsD]) -> Vec<(PathD, usize)> {
    struct R {
        path: PathD,
        level: usize,
        kids: Vec<usize>,
        start: Pt,
    }
    let mut rings: Vec<R> = Vec::new();
    let mut polys: Vec<Contour> = Vec::new();
    for (lv, paths) in levels.iter().enumerate() {
        for p in paths {
            rings.push(R { path: p.clone(), level: lv, kids: Vec::new(), start: pt(p[0].x, p[0].y) });
            polys.push(contour_of(p));
        }
    }
    for i in 0..rings.len() {
        if rings[i].level == 0 {
            continue;
        }
        let (mut bd, mut parent) = (1e300, None);
        for j in 0..rings.len() {
            if rings[j].level + 1 != rings[i].level {
                continue;
            }
            let d = nearest(&polys[j], rings[i].start).d;
            if d < bd {
                bd = d;
                parent = Some(j);
            }
        }
        if let Some(p) = parent {
            rings[p].kids.push(i);
        }
    }
    let mut order = Vec::new();
    let mut seen = vec![false; rings.len()];
    let mut walk = rings.first().map_or(Pt::default(), |r| r.start);
    fn visit(i: usize, rings: &[R], seen: &mut [bool], order: &mut Vec<usize>, walk: &mut Pt) {
        seen[i] = true;
        let mut kids = rings[i].kids.clone();
        while !kids.is_empty() {
            let (mut best, mut bd) = (0, 1e300);
            for (k, &kid) in kids.iter().enumerate() {
                let d = dist(*walk, rings[kid].start);
                if d < bd {
                    bd = d;
                    best = k;
                }
            }
            let k = kids.remove(best);
            visit(k, rings, seen, order, walk);
        }
        order.push(i);
        *walk = rings[i].start;
    }
    let mut roots: Vec<usize> = (0..rings.len()).filter(|&i| rings[i].level == 0).collect();
    roots.sort_by_key(|&r| !is_positive(&rings[r].path)); // stable: outer walls first, then islands
    while !roots.is_empty() {
        let (mut best, mut bd) = (0, 1e300);
        let outer = is_positive(&rings[roots[0]].path);
        for (k, &r) in roots.iter().enumerate() {
            if is_positive(&rings[r].path) != outer {
                break;
            }
            let d = dist(walk, rings[r].start);
            if d < bd {
                bd = d;
                best = k;
            }
        }
        let r = roots.remove(best);
        if !seen[r] {
            visit(r, &rings, &mut seen, &mut order, &mut walk);
        }
    }
    for i in 0..rings.len() {
        if !seen[i] {
            visit(i, &rings, &mut seen, &mut order, &mut walk);
        }
    }
    order.into_iter().map(|i| (std::mem::take(&mut rings[i].path), rings[i].level)).collect()
}

/// A sample along the cutter path. s = distance along the path, cumulative over laps of a closed path; in_tab decides
/// Z clamping.
#[derive(Clone, Copy)]
struct P {
    xy: Pt,
    z: f64,
    s: f64,
    in_tab: bool,
}

fn subdivide(pts: &[Pt], max_len: f64) -> Vec<Pt> {
    let mut out = vec![pts[0]];
    for i in 1..pts.len() {
        let n = ((dist(pts[i - 1], pts[i]) / max_len).ceil() as i32).max(1);
        for k in 1..=n {
            out.push(lerp(pts[i - 1], pts[i], k as f64 / n as f64));
        }
    }
    out
}

fn lengths(xy: &[Pt]) -> Vec<f64> {
    let mut s = vec![0.0];
    for i in 1..xy.len() {
        s.push(s[i - 1] + dist(xy[i - 1], xy[i]));
    }
    s
}

/// Depth per pass: the toolpath's own, else the bit's, else half the bit's width; never under 0.005 in. A stepdown of 0
/// (a bit edited to 0, or a project file) meant ~2 billion passes: the app froze, the web build ran out of memory.
pub fn step_down(op_stepdown: f64, tool: &Tool) -> f64 {
    let s = if op_stepdown > 0.0 { op_stepdown } else if tool.stepdown > 0.0 { tool.stepdown } else { tool.diameter / 2.0 };
    if s.is_finite() { s.max(MIN_PASS) } else { 0.125 }
}

/// The thinnest pass that is cut as typed (about 0.013 mm); thinner ones are raised to it with a warning.
pub const MIN_PASS: f64 = 0.0005;
/// Ends a warning about a setting that can't be cut as typed: the person may know better than we do.
pub const REPORT: &str = "If you think this is a mistake, tell us with Help › Report a Bug.";

fn passes_for(depth: f64, stepdown: f64) -> i32 {
    if !(stepdown > 0.0 && depth.is_finite()) {
        return 1;
    }
    ((depth / stepdown - 1e-9).ceil() as i32).clamp(1, 10_000)
}

/// Distance along `path` (`lens` = cumulative lengths) of the point nearest `p`, when the path comes within `reach`.
fn along(path: &[Pt], lens: &[f64], p: Pt, reach: f64) -> Option<f64> {
    let h = nearest(&make_polyline(path, false), p);
    (h.d <= reach && h.seg + 1 < lens.len()).then(|| lens[h.seg] + h.t * (lens[h.seg + 1] - lens[h.seg]))
}

/// Distances along the path of its corners: where it turns by more than 35° within `reach` (an outside cut rounds
/// each corner over the bit's radius, so the turn is spread over many short steps; long gentle curves have none).
fn corner_stations(path: &[Pt], lens: &[f64], reach: f64) -> Vec<f64> {
    let n = path.len();
    let closed = n > 2 && dist(path[0], path[n - 1]) < 1e-9;
    // signed turn at each vertex
    let mut turns: Vec<(f64, f64)> = Vec::new(); // (station, turn in radians)
    for i in 0..n {
        let (a, b, c) = if i > 0 && i + 1 < n {
            (path[i - 1], path[i], path[i + 1])
        } else if i == 0 && closed {
            (path[n - 2], path[0], path[1]) // the closing point counts once, as the first
        } else {
            continue;
        };
        let (u, v) = (b - a, c - b);
        if u.x.hypot(u.y) < 1e-9 || v.x.hypot(v.y) < 1e-9 {
            continue;
        }
        let t = (u.x * v.y - u.y * v.x).atan2(u.x * v.x + u.y * v.y);
        if t.abs() > 0.5f64.to_radians() {
            turns.push((lens[i], t));
        }
    }
    // runs of turning points closer than `reach` to the next: one corner each when they add up to enough
    let mut out = Vec::new();
    let mut i = 0;
    while i < turns.len() {
        let (mut j, mut sum) = (i, turns[i].1);
        while j + 1 < turns.len() && turns[j + 1].0 - turns[j].0 < reach && (turns[j + 1].1 > 0.0) == (turns[i].1 > 0.0) {
            j += 1;
            sum += turns[j].1;
        }
        if sum.abs() > 35f64.to_radians() {
            out.push((turns[i].0 + turns[j].0) / 2.0);
        }
        i = j + 1;
    }
    out
}

/// A tab centred at `c` moved to the nearest place within `reach` whose span (± `half`) keeps clear of every corner;
/// `c` itself when there is none.
fn off_corners(c: f64, corners: &[f64], half: f64, reach: f64, l: f64, closed: bool) -> f64 {
    let gap_to = |s: f64, k: f64| {
        let d = (s - k).abs();
        if closed { d.min(l - d) } else { d }
    };
    let free = |s: f64| (closed || (s - half >= 0.0 && s + half <= l)) && corners.iter().all(|&k| gap_to(s, k) >= half);
    let step = (half / 4.0).max(1e-3);
    let mut d = 0.0;
    while d <= reach {
        for s in [c + d, c - d] {
            let s = if closed { s.rem_euclid(l) } else { s };
            if free(s) {
                return s;
            }
        }
        d += step;
    }
    c
}

/// Where the evenly spaced (automatic) tabs go along a path: distances from its start. Empty when they don't fit.
fn auto_stations(path: &[Pt], lens: &[f64], closed: bool, op: &Op, tool: &Tool) -> Vec<f64> {
    let l = *lens.last().unwrap_or(&0.0);
    let w = op.tab_width + tool.diameter;
    // one every `tab_spacing` along this part's cut, else the same count on every part
    let count = if op.tab_spacing > 0.0 {
        let n = ((l / op.tab_spacing).round() as i32).clamp(1, 200);
        let n = if op.tab_max > 0 { n.min(op.tab_max) } else { n };
        n.max(op.tab_min) // the least wins over the most when they disagree
    } else {
        op.tab_count
    };
    // a small part gets fewer tabs (at least a tab's width of cut between them), not none
    let count = count.min((l / (2.0 * w)).floor() as i32);
    if count < 1 || l <= 0.0 {
        return Vec::new();
    }
    let gap = l / count as f64;
    let corners = if op.tab_corners { corner_stations(path, lens, tool.diameter.max(0.05)) } else { Vec::new() };
    (0..count)
        .map(|i| {
            let c = (i as f64 + if op.tab_at_start { 0.0 } else { 0.5 }) * gap;
            if corners.is_empty() { c } else { off_corners(c, &corners, w / 2.0 + tool.diameter / 2.0, gap / 2.0, l, closed) }
        })
        .collect()
}

/// The Tabs tool's starting point: about where the automatic tabs of `op` fall on this outline (measured on the
/// outline, not the cutter path, so a little off for a wide bit), as points that can become by-hand tabs.
pub fn auto_tab_points(outline: &Contour, op: &Op, tool: &Tool) -> Vec<Pt> {
    let mut path = flatten(outline, crate::geom::FLATTEN_TOL);
    if outline.closed && path.len() > 1 {
        path.push(path[0]);
    }
    let lens = lengths(&path);
    auto_stations(&path, &lens, outline.closed, op, tool)
        .into_iter()
        .map(|s| {
            let s = s.rem_euclid(*lens.last().unwrap());
            let i = lens.partition_point(|&x| x <= s).clamp(1, path.len() - 1);
            let t = (s - lens[i - 1]) / (lens[i] - lens[i - 1]).max(1e-12);
            path[i - 1] + (path[i] - path[i - 1]) * t
        })
        .collect()
}

/// Builds the moves for one cutter path. closed: pts[0] == pts.last(). `hole`: the ring cuts a hole out of a part,
/// so a scrap too small for tabs is let go without a warning.
fn cut_path(path: &[Pt], closed: bool, hole: bool, op: &Op, tool: &Tool, m: &Material, warn: &mut Vec<String>) -> Toolpath {
    let stepdown = step_down(op.stepdown, tool);
    let passes = passes_for(op.depth, stepdown);
    let lens = lengths(path);
    let l = *lens.last().unwrap();

    // tab spans along the lap
    let mut spans: Vec<(f64, f64)> = Vec::new();
    let w = op.tab_width + tool.diameter;
    // tabs placed by hand: the points that fall on this cut (the cutter path runs one radius off the outline)
    // tabs hold a part in a cut deeper than they are tall; in a shallower cut (engraving a line, a drag knife) they
    // would lift the bit above the surface and leave gaps
    let tabs = op.tabs && op.depth > op.tab_height + 1e-9;
    if op.tabs && !tabs && op.tab_height > 0.0 {
        let w = format!("{}: the tabs are taller than the cut is deep, so there are none. Make them lower or switch Tabs off. {REPORT}", op.name);
        if !warn.contains(&w) {
            warn.push(w);
        }
    }
    let by_hand: Vec<f64> = if tabs && op.tab_height > 0.0 && l > 0.0 { op.tab_points.iter().filter_map(|p| along(path, &lens, pt(p[0], p[1]), tool.diameter + 0.25)).collect() } else { Vec::new() };
    if !by_hand.is_empty() {
        spans = by_hand.iter().map(|&c| (c - w / 2.0, c + w / 2.0)).collect();
    } else if tabs && op.tab_count > 0 && op.tab_height > 0.0 && l > 0.0 {
        let at = auto_stations(path, &lens, closed, op, tool);
        if at.is_empty() && !hole {
            warn.push(format!("{}: tabs don't fit, skipped", op.name));
        }
        spans = at.iter().map(|&c| (c - w / 2.0, c + w / 2.0)).collect();
    }
    let local = |s: f64| if closed && l > 0.0 { s - (s / l).floor() * l } else { s };
    let in_tab = |s: f64| {
        let s = local(s);
        // a tab moved next to the start of a closed path reaches over it
        let wraps = |a: f64, b: f64| closed && ((s + l > a && s + l < b) || (s - l > a && s - l < b));
        spans.iter().any(|&(a, b)| (s > a && s < b) || wraps(a, b))
    };

    // laps: nominal Z per point
    let mut pts: Vec<P> = Vec::new();
    let lap = |pts: &mut Vec<P>, xy: &[Pt], s: &[f64], z0: f64, z1: f64, total: f64, off: f64| {
        for i in 0..xy.len() {
            if i == 0 {
                if let Some(b) = pts.last() {
                    if dist(b.xy, xy[0]) < 1e-12 && b.z == z0 {
                        continue; // lap joins
                    }
                }
            }
            let z = if total > 0.0 { z0 + (z1 - z0) * (s[i] / total).min(1.0) } else { z1 };
            pts.push(P { xy: xy[i], z, s: s[i] + off, in_tab: false });
        }
    };

    let pf = passes as f64;
    if closed && (op.entry == Entry::Spiral || op.entry == Entry::Ramp) {
        let fine = subdivide(path, RAMP_SEG);
        let fs = lengths(&fine);
        let over = if op.entry == Entry::Spiral { l } else { clampf(op.ramp_length, RAMP_SEG, l) }; // ramp distance per pass
        for k in 0..passes {
            let kf = k as f64;
            lap(&mut pts, &fine, &fs, -op.depth * kf / pf, -op.depth * (kf + 1.0) / pf, over, kf * l);
        }
        lap(&mut pts, path, &lens, -op.depth, -op.depth, 0.0, pf * l); // flat finishing lap
    } else {
        let fwd: Vec<Pt> = path.to_vec();
        let rev: Vec<Pt> = path.iter().rev().copied().collect();
        for k in 0..passes {
            let kf = k as f64;
            let z = -op.depth * (kf + 1.0) / pf;
            let back = !closed && k % 2 == 1; // open paths zig-zag instead of retracting
            let xy = if back { &rev } else { &fwd };
            let mut s = lengths(xy);
            if back {
                for v in &mut s {
                    *v = l - *v; // keep s measured from path start so tabs line up
                }
            }
            let off = if closed { kf * l } else { 0.0 };
            if op.entry == Entry::Ramp && !closed {
                // ramp from the previous pass depth to this one over ramp_length, then flat
                let z_prev = -op.depth * kf / pf;
                let fine = subdivide(xy, RAMP_SEG);
                let mut fs = lengths(&fine);
                if back {
                    for v in &mut fs {
                        *v = l - *v;
                    }
                }
                let along = lengths(&fine);
                let over = clampf(op.ramp_length, RAMP_SEG, l);
                for i in 0..fine.len() {
                    pts.push(P { xy: fine[i], z: z_prev + (z - z_prev) * (along[i] / over).min(1.0), s: fs[i] + off, in_tab: false });
                }
                continue;
            }
            if !pts.is_empty() {
                pts.push(P { xy: xy[0], z, s: s[0] + off, in_tab: false }); // plunge in place
            }
            lap(&mut pts, xy, &s, z, z, 0.0, off);
        }
        if op.entry == Entry::Ramp && !closed {
            // the last pass only reaches full depth after its ramp: run back along the line at full depth, or that
            // end of the cut stays shallow (a single pass left the whole ramp length too high)
            let back = passes % 2 == 1;
            let xy = if back { &rev } else { &fwd };
            let mut s = lengths(xy);
            if back {
                for v in &mut s {
                    *v = l - *v;
                }
            }
            lap(&mut pts, xy, &s, -op.depth, -op.depth, 0.0, 0.0);
        }
    }

    // tabs: split at span edges (and ramp edges for 3D tabs), then raise Z over the tab
    let ramp = if op.tab_ramped { op.tab_height.max(0.05) } else { 0.0 }; // 3D tabs: ~45 degree ramps, never shorter than 0.05"
    let tab_lift = |s: f64| {
        // how far above the floor (-depth) the tab profile is at s, 0 outside
        let s = local(s);
        let mut lift: f64 = 0.0;
        for &(a, b) in &spans {
            if s >= a && s <= b {
                return op.tab_height;
            }
            if ramp > 0.0 {
                let mut d_out = if s < a { a - s } else { s - b }; // distance outside the span (consider wrap for closed paths)
                if closed && l > 0.0 {
                    d_out = d_out.min((s + l - a).abs().min((s - l - b).abs()));
                }
                if d_out < ramp {
                    lift = lift.max(op.tab_height * (1.0 - d_out / ramp));
                }
            }
        }
        lift
    };
    let mut out: Vec<P> = Vec::new();
    if spans.is_empty() {
        out = pts;
    } else {
        for i in 0..pts.len() {
            let mut b = pts[i];
            b.in_tab = in_tab(b.s);
            if !out.is_empty() {
                let a = pts[i - 1];
                let mut cuts: Vec<f64> = Vec::new();
                let (lo, hi) = (a.s.min(b.s), a.s.max(b.s));
                let k0 = if closed && l > 0.0 { (lo / l).floor() as i32 } else { 0 };
                let k1 = if closed && l > 0.0 { (hi / l).floor() as i32 } else { 0 };
                for k in k0..=k1 {
                    let kl = k as f64 * l;
                    for &(x, y) in &spans {
                        for e in [x + kl, y + kl, x + kl - ramp, y + kl + ramp] {
                            if e > lo && e < hi {
                                cuts.push(e);
                            }
                        }
                    }
                }
                if a.s < b.s {
                    cuts.sort_by(|u, v| u.partial_cmp(v).unwrap());
                } else {
                    cuts.sort_by(|u, v| v.partial_cmp(u).unwrap());
                }
                cuts.dedup_by(|v, u| (*u - *v).abs() < 1e-9);
                for e in cuts {
                    let t = (e - a.s) / (b.s - a.s);
                    let entering = in_tab(e + if b.s > a.s { 1e-9 } else { -1e-9 });
                    let q = P { xy: lerp(a.xy, b.xy, t), z: a.z + (b.z - a.z) * t, s: e, in_tab: !entering };
                    out.push(q);
                    out.push(P { in_tab: entering, ..q });
                }
            }
            out.push(b);
        }
        for p in &mut out {
            let lift = if op.tab_ramped { tab_lift(p.s) } else if p.in_tab { op.tab_height } else { 0.0 }; // square tabs keep vertical walls
            if lift > 0.0 {
                p.z = p.z.max(-op.depth + lift);
            }
        }
    }

    let mut tp = Toolpath { name: op.name.clone(), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
    rapid_to(&mut tp, out[0].xy, Some(m.retract_z));
    for p in &out {
        let last = tp.moves.last().unwrap();
        if last.kind == MoveType::Linear && last.x == Some(p.xy.x) && last.y == Some(p.xy.y) && last.z == Some(p.z) {
            continue;
        }
        cut_to(&mut tp, p.xy, Some(p.z));
    }
    rapid_to(&mut tp, out.last().unwrap().xy, Some(m.retract_z));
    tp
}

fn depth_checks(op: &Op, m: &Material, res: &mut CamResult) -> bool {
    if op.depth <= 0.0 {
        res.warnings.push(format!("{}: depth must be > 0", op.name));
        return false;
    }
    if op.depth > m.t + 1e-9 {
        res.warnings.push(format!("{}: depth is deeper than the material", op.name));
    }
    true
}

fn indexed_name(name: &str, i: usize) -> String {
    if i > 0 {
        format!("{name} [{i}]")
    } else {
        name.to_string()
    }
}

// ---- generators -----------------------------------------------------------------------------------------------------

/// Lead-in / lead-out for a closed cut ring (`ring[0] == ring[last]`): the loop becomes
/// A → quarter arc → start → around the ring → start → quarter arc → B → A, so every pass plunges at A in the waste
/// and meets the line tangentially (no plunge mark on the part edge). `right` = the waste is on the right of the
/// travel direction. `keep_inside`: for inside cuts the leads must stay within the ring (None = no check).
fn with_leads(ring: &[Pt], radius: f64, right: bool, keep_inside: Option<&PathD>, keep_start: bool) -> Option<Vec<Pt>> {
    let n = ring.len();
    if n < 3 || radius <= 0.0 {
        return None;
    }
    // start in the middle of the longest straight run, not at a corner: there the arcs have room on both sides;
    // `keep_start` = the person picked the start point (Make Start Point): the lead meets the line there
    let mut r2 = ring.to_vec();
    if !keep_start {
        let k = (0..n - 1).max_by(|&a, &b| dist(ring[a], ring[a + 1]).total_cmp(&dist(ring[b], ring[b + 1])))?;
        let mid = lerp(ring[k], ring[k + 1], 0.5);
        r2 = vec![mid];
        r2.extend_from_slice(&ring[k + 1..n - 1]);
        r2.extend_from_slice(&ring[..=k]);
        r2.push(mid);
    }
    let (ring, n) = (&r2[..], r2.len());
    let unit = |a: Pt, b: Pt| { let d = dist(a, b); (d > 1e-12).then(|| pt((b.x - a.x) / d, (b.y - a.y) / d)) };
    let (t_in, t_out) = (unit(ring[0], ring[1])?, unit(ring[n - 2], ring[n - 1])?);
    let waste = |t: Pt| if right { pt(t.y, -t.x) } else { pt(-t.y, t.x) };
    let s = ring[0];
    const STEPS: usize = 8;
    let arc = |t: Pt, lead_in: bool| -> Vec<Pt> {
        let w = waste(t);
        let c = pt(s.x + w.x * radius, s.y + w.y * radius);
        (0..=STEPS).map(|k| {
            let a = std::f64::consts::FRAC_PI_2 * k as f64 / STEPS as f64;
            // in: from behind the start round to it; out: from it round and away, both tangent to the cut
            let (ft, fw) = if lead_in { (-a.cos(), -a.sin()) } else { (a.sin(), -a.cos()) };
            pt(c.x + (t.x * ft + w.x * fw) * radius, c.y + (t.y * ft + w.y * fw) * radius)
        }).collect()
    };
    let (lead_in, lead_out) = (arc(t_in, true), arc(t_out, false));
    if let Some(poly) = keep_inside {
        if lead_in.iter().chain(&lead_out).take(STEPS).chain(lead_out.iter().skip(1)).any(|&p| !inside(p, poly)) {
            return None;
        }
    }
    let mut out = lead_in; // ends at the start point
    out.extend_from_slice(&ring[1..]);
    out.extend_from_slice(&lead_out[1..]);
    out.push(out[0]); // back to A through the waste: the next pass plunges there
    Some(out)
}

/// contours: the op's shapes (nesting among them decides holes). Each resulting path starts with a rapid to retract
/// height and ends with a retract.
pub fn generate_profile(op: &Op, tool: &Tool, contours: &[Contour], m: &Material) -> CamResult {
    let mut res = CamResult::default();
    if !depth_checks(op, m, &mut res) {
        return res;
    }
    let r = tool.diameter / 2.0;
    // onion skin: the passes stop `skin` short; one lap per part at full depth (`skin_op`) comes after all of them.
    // Tabs are off with it: the skin holds the parts, and a tab cut from both depths would come out wrong.
    let skin = op.skin > 0.0 && op.skin < op.depth;
    if skin && op.tabs {
        res.warnings.push(format!("{}: onion skin holds the parts, tabs are left out", op.name));
    }
    let skin_op = Op { stepdown: op.depth, tabs: false, entry: Entry::Plunge, ..op.clone() };
    let held = Op { depth: op.depth - op.skin, tabs: false, ..op.clone() };
    let whole = op; // open lines: there is no part for a skin to hold, they are cut to full depth
    let op = if skin { &held } else { op };
    let mut skin_path: Option<Toolpath> = None;
    let polys: Vec<PathD> = contours.iter().map(to_path).collect();
    // bounding boxes: the hole test below is shapes × shapes, and a box test first makes it cheap on big drawings
    let boxes: Vec<[f64; 4]> = polys
        .iter()
        .map(|p| p.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, q| [b[0].min(q.x), b[1].min(q.y), b[2].max(q.x), b[3].max(q.y)]))
        .collect();

    for (i, c) in contours.iter().enumerate() {
        let mut poly = polys[i].clone();
        if poly.len() < 2 {
            continue;
        }
        if op.allowance > 0.0 && (!c.closed || op.side == Side::On) && !res.warnings.iter().any(|w| w.contains("the separate last pass is left out")) {
            // the last pass is a sideways allowance: a cut on the line has no side to leave it on
            res.warnings.push(format!("{}: a cut on the line has no side to leave stock on, the separate last pass is left out. {REPORT}", op.name));
        }
        if !c.closed {
            if op.side != Side::On {
                res.warnings.push(format!("{}: open shape cut on-line", op.name));
            }
            let tp = cut_path(&pts_of(&poly), false, false, whole, tool, m, &mut res.warnings);
            res.paths.push(tp);
            continue;
        }

        // hole = inside an odd number of the op's other closed shapes
        let p0 = pt(poly[0].x, poly[0].y);
        let in_box = |j: usize| p0.x >= boxes[j][0] && p0.x <= boxes[j][2] && p0.y >= boxes[j][1] && p0.y <= boxes[j][3];
        let depth = (0..contours.len()).filter(|&j| j != i && contours[j].closed && polys[j].len() > 2 && in_box(j) && inside(p0, &polys[j])).count();
        let hole = depth % 2 == 1;

        if !is_positive(&poly) {
            poly.reverse(); // CCW
        }
        let mut offs: PathsD = vec![poly.clone()];
        // separate last pass (VCarve "Do Separate Last Pass"): the stepped passes stay `allowance` off the line, then
        // one full-depth pass on the line takes the rest off, so the edge is cut once, lightly, without step marks
        let mut rough: PathsD = Vec::new();
        let mut waste_outside = None; // which side of the cut ring the waste is on (None: cutting on the line)
        if op.side != Side::On {
            let delta = if (op.side == Side::Outside) != hole { r } else { -r };
            waste_outside = Some(delta > 0.0);
            // `offset`: further into the waste (positive, stock left on the part) or past the line into the part
            let delta = delta + op.offset * delta.signum();
            offs = offset_region(&vec![poly.clone()], delta);
            if offs.is_empty() {
                res.warnings.push(format!("{}: a shape is too small for the tool", op.name));
                continue;
            }
            if op.allowance > 0.0 {
                rough = offset_region(&vec![poly], delta + op.allowance * if waste_outside == Some(true) { 1.0 } else { -1.0 });
            }
        } else if op.offset != 0.0 {
            offs = offset_region(&vec![poly], op.offset);
            if offs.is_empty() {
                res.warnings.push(format!("{}: a shape is too small for the offset", op.name));
                continue;
            }
        }
        // Climb milling with a CW spindle keeps the material on the cutter's right (G41 side): outside cuts run CW,
        // inside cuts CCW, matching VCarve (samples/compare). Pocket walls and bores follow the same rule.
        let mut ccw = (op.side == Side::Inside) != hole;
        if !op.climb {
            ccw = !ccw;
        }
        let finish_op = Op { stepdown: op.depth, ..op.clone() }; // the last pass: full depth in one go
        let split = rough.len(); // rough rings first, then the finishing rings, all in one toolpath so they stay in order
        let mut merged: Option<Toolpath> = None;
        for (n, mut o) in rough.into_iter().chain(offs).enumerate() {
            let op = if split > 0 && n >= split { &finish_op } else { op };
            if is_positive(&o) != ccw {
                o.reverse();
            }
            // start at the lowest point (then leftmost): stable and matches VCarve's circles; with `start_first` at
            // the point nearest the vector's first node, which the person set with Make Start Point
            let mut it = 0;
            if op.start_first && !c.nodes.is_empty() {
                let f = c.nodes[0].p;
                let d = |q: &PointD| (q.x - f.x).hypot(q.y - f.y);
                it = (0..o.len()).min_by(|&a, &b| d(&o[a]).total_cmp(&d(&o[b]))).unwrap_or(0);
            } else {
                for k in 1..o.len() {
                    let (a, b) = (o[k], o[it]);
                    if a.y < b.y - 1e-9 || ((a.y - b.y).abs() <= 1e-9 && a.x < b.x) {
                        it = k;
                    }
                }
            }
            o.rotate_left(it);
            let mut pts = pts_of(&o);
            pts.push(pts[0]);
            if let (Some(out), true) = (waste_outside, op.ramp_in > 0.0) {
                match with_leads(&pts, op.ramp_in, ccw == out, (!out).then_some(&o), op.start_first && !c.nodes.is_empty()) {
                    Some(p) => pts = p,
                    None => res.warnings.push(format!("{}: no room for the lead-in in a small shape, plunging on the line there", op.name)),
                }
            }
            let mut tp = cut_path(&pts, true, hole, op, tool, m, &mut res.warnings);
            if op.cutter_comp && waste_outside.is_some() {
                tp.comp = if op.climb { 41 } else { 42 };
            }
            if skin && n >= split {
                let mut s = cut_path(&pts, true, hole, &skin_op, tool, m, &mut res.warnings);
                s.comp = tp.comp;
                match &mut skin_path {
                    Some(all) => all.moves.extend(s.moves),
                    None => skin_path = Some(Toolpath { name: format!("{} (skin)", skin_op.name), ..s }),
                }
            }
            if split == 0 {
                res.paths.push(tp);
            } else if let Some(all) = &mut merged {
                all.moves.extend(tp.moves); // each ring starts and ends at the retract height
            } else {
                merged = Some(tp);
            }
        }
        res.paths.extend(merged);
    }
    if op.cutter_comp && !crate::postdef::find_post(&m.post).is_some_and(crate::postdef::knows_comp) {
        res.warnings.push(format!("{}: this machine's post can't write cutter compensation (G41/G42): the file has none", op.name));
    }
    // name repeats VCarve-style: "Profile", "Profile [1]", ...
    for (i, p) in res.paths.iter_mut().enumerate().skip(1) {
        p.name = indexed_name(&op.name, i);
    }
    res.paths.extend(skin_path); // last: `generate` keeps it there
    res
}

/// Offset-strategy pocket: concentric rings from the boundary inward, cut inside-out per depth pass.
/// ponytail: no raster strategy yet; add raster when a user needs it for long thin pockets.
pub fn generate_pocket(op: &Op, tool: &Tool, contours: &[Contour], m: &Material) -> CamResult {
    let mut res = CamResult::default();
    if !depth_checks(op, m, &mut res) {
        return res;
    }
    // Engraving fill (VCarve "Quick Engrave"): a V-bit or engraving bit only cuts as wide as its cone is at the cut
    // depth, so the walls are set in and the rings / rows spaced by that width, not by the bit's full diameter.
    let engrave;
    let tool = if tool.kind == ToolType::VBit && tool.angle > 0.0 && tool.angle < 180.0 {
        engrave = Tool { diameter: (2.0 * op.depth * (tool.angle.to_radians() / 2.0).tan()).clamp(0.004, tool.diameter.max(0.004)), ..tool.clone() };
        &engrave
    } else {
        tool
    };
    let r = tool.diameter / 2.0;
    let step = clampf(op.stepover, 0.05, 1.0) * tool.diameter;

    let mut polys = PathsD::new();
    for c in contours {
        if !c.closed {
            res.warnings.push(format!("{}: open shapes can't be pocketed, skipped", op.name));
            continue;
        }
        let p = to_path(c);
        if p.len() >= 3 {
            polys.push(p);
        }
    }
    if polys.is_empty() {
        return res;
    }
    // Even-odd union: nested shapes become islands, overlapping shapes merge. Holes come out clockwise.
    let region = union_subjects_d(&polys, FillRule::EvenOdd, PREC);
    let boundary = offset_region(&region, -(r + op.allowance));
    if boundary.is_empty() {
        res.warnings.push(format!("{}: pocket is too small for the tool", op.name));
        return res;
    }
    if op.adaptive && !matches!(tool.kind, ToolType::VBit | ToolType::BallNose | ToolType::RoundOver | ToolType::TaperedBall) {
        match pocket_adaptive(op, tool, &boundary, m) {
            Ok(tp) => {
                res.paths.push(tp);
                return res;
            }
            Err(why) => res.warnings.push(format!("{}: adaptive clearing: {why}; cut with rings instead", op.name)),
        }
    }
    if op.raster {
        res.paths.push(pocket_raster(op, tool, &boundary, step, m));
        return res;
    }
    // Each ring is the previous one moved in by a stepover (as the C++ engine does). Round joins add points ring after
    // ring (a 40 in pocket reached 1.3 million, a panel of 278 shapes 7 million), so a heavy ring is thinned by a
    // tenth of the arc tolerance before it is offset again: the shape stays within 0.00005 in per level, the point
    // count stays near the boundary's, and each offset stays cheap (offsetting from the boundary every time was 0.4 s
    // a ring on a busy panel).
    let mut levels = vec![boundary.clone()];
    loop {
        let mut prev = levels.last().unwrap().clone();
        if prev.iter().map(Vec::len).sum::<usize>() > 2000 {
            prev = simplify_paths(&prev, TOL / 10.0, true);
        }
        let next = offset_region(&prev, -step);
        if next.is_empty() {
            break;
        }
        levels.push(next);
        if levels.len() > 10000 {
            break; // safety
        }
    }
    let prof = std::env::var_os("GCARVE_PROF").is_some();
    if prof {
        eprintln!("pocket: {} levels, {} rings, {} points, boundary {} points", levels.len(), levels.iter().map(Vec::len).sum::<usize>(), levels.iter().flatten().map(Vec::len).sum::<usize>(), boundary.iter().map(Vec::len).sum::<usize>());
    }
    let inside_boundary = |q: Pt| boundary.iter().filter(|p| inside(q, p)).count() % 2 == 1;

    let mut rings: Vec<Vec<Pt>> = Vec::new();
    for (mut p, _) in order_rings(&levels) {
        let hole = !is_positive(&p);
        let mut ccw = !hole; // climb with CW spindle: outer walls CCW, island walls CW
        if !op.climb {
            ccw = !ccw;
        }
        if is_positive(&p) != ccw {
            p.reverse();
        }
        let mut pts = pts_of(&p);
        pts.push(pts[0]);
        rings.push(pts);
    }
    if rings.is_empty() {
        return res;
    }

    let stepdown = step_down(op.stepdown, tool);
    let passes = passes_for(op.depth, stepdown);
    let pf = passes as f64;
    let mut tp = Toolpath { name: op.name.clone(), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };

    let mut cur = rings[0][0];
    rapid_to(&mut tp, cur, Some(m.retract_z));
    let mut first = true;
    for k in 0..passes {
        let kf = k as f64;
        let z = -op.depth * (kf + 1.0) / pf;
        for (ri, ring) in rings.iter().enumerate() {
            // start each ring at its point nearest to where the cutter is
            let (mut bi, mut bd) = (0, 1e300);
            for (j, &q) in ring[..ring.len() - 1].iter().enumerate() {
                let d = dist(cur, q);
                if d < bd {
                    bd = d;
                    bi = j;
                }
            }
            let mut lp: Vec<Pt> = ring[bi..ring.len() - 1].to_vec();
            lp.extend_from_slice(&ring[..bi]);
            lp.push(lp[0]);

            // link: stay down if the straight move stays inside the pocket (already-cleared or to-be-cleared stock), else retract
            let mut safe = !first;
            let mut t = 1;
            while t < 8 && safe {
                safe = inside_boundary(lerp(cur, lp[0], t as f64 / 8.0)); // endpoints lie on rings, so test the interior only
                t += 1;
            }
            if !safe && !first {
                rapid_to(&mut tp, cur, Some(m.retract_z));
                rapid_to(&mut tp, lp[0], Some(m.retract_z));
            } else if !first {
                let lz = last_z(&tp);
                cut_to(&mut tp, lp[0], lz);
            }
            if op.entry == Entry::Ramp && ri == 0 {
                // first ring of the pass: ramp down along the loop instead of plunging
                let z_prev = -op.depth * kf / pf;
                let over = RAMP_SEG.max(op.ramp_length);
                let mut run = 0.0;
                let fine = subdivide(&lp, RAMP_SEG);
                for j in 0..fine.len() {
                    if j > 0 {
                        run += dist(fine[j - 1], fine[j]);
                    }
                    cut_to(&mut tp, fine[j], Some(z_prev + (z - z_prev) * (run / over).min(1.0)));
                }
                if run < over {
                    for &f in &fine[1..] {
                        cut_to(&mut tp, f, Some(z)); // short loop: one more flat lap
                    }
                }
            } else {
                cut_to(&mut tp, lp[0], Some(z)); // plunge (or already there)
                for &q in &lp[1..] {
                    cut_to(&mut tp, q, Some(z));
                }
            }
            cur = *lp.last().unwrap();
            first = false;
        }
    }
    rapid_to(&mut tp, cur, Some(m.retract_z));
    res.paths.push(tp);
    res
}

/// Two-bit pocket (VCarve "Use Larger Area Clearance Tool"): a larger end mill clears everything it can reach,
/// then the op's own (smaller) bit cuts only what was left: the corners and narrow parts. Two toolpaths, the first
/// with `Toolpath::tool` = the clearance bit so it posts to that bit's file. Without a larger clearance bit this is
/// the plain pocket.
pub fn generate_pocket_two(op: &Op, tool: &Tool, contours: &[Contour], m: &Material, clear_tool: Option<&Tool>) -> CamResult {
    let Some(big) = clear_tool.filter(|c| c.kind == ToolType::EndMill && c.diameter > tool.diameter + 1e-6) else {
        return generate_pocket(op, tool, contours, m);
    };
    let mut res = generate_pocket(op, big, contours, m);
    for p in &mut res.paths {
        p.name = format!("{} [clear]", op.name);
        p.tool = op.clear_tool;
    }
    let polys: PathsD = contours.iter().filter(|c| c.closed).map(to_path).filter(|p| p.len() >= 3).collect();
    if polys.is_empty() {
        return res;
    }
    // the pocket's finished outline (walls keep the allowance), what the big bit reaches of it, and the rest
    let region = offset_region(&union_subjects_d(&polys, FillRule::EvenOdd, PREC), -op.allowance);
    let (rb, rs) = (big.diameter / 2.0, tool.diameter / 2.0);
    let reached = offset_region(&offset_region(&region, -rb), rb);
    let rest = difference_d(&region, &reached, FillRule::NonZero, PREC);
    // slivers thinner than a few thousandths are only the rounding of the arcs: nothing to cut there
    let rest = offset_region(&offset_region(&rest, -0.003), 0.003);
    if rest.is_empty() {
        res.warnings.retain(|w| !w.contains("too small")); // nothing left for the small bit either way
        return res;
    }
    if res.paths.is_empty() {
        res.warnings.clear(); // the big bit doesn't fit at all: the small one does the whole pocket
        return generate_pocket(op, tool, contours, m);
    }
    // the small bit pockets the rest, widened by its own diameter so it enters from the cleared side, inside the walls
    let area = intersect_d(&offset_region(&rest, 2.0 * rs), &region, FillRule::NonZero, PREC);
    let small = Op { allowance: 0.0, raster: false, ..op.clone() };
    let mut fine = generate_pocket(&small, tool, &region_contours(&area), m);
    res.paths.append(&mut fine.paths);
    res.warnings.extend(fine.warnings.into_iter().filter(|w| !w.contains("too small")));
    res
}

/// Raster pocket clearing (VCarve "Raster"): back-and-forth rows `step` apart along `op.raster_angle` inside
/// `boundary` (the bit-centre region), then one lap round every wall to take off the scallops the row ends leave.
/// ponytail: a row that can't reach the next one in a straight line inside the pocket (islands, narrow necks) lifts
/// and rapids; chain the row pieces region by region if pockets with many islands lift too much.
/// The separate parts of a region (outer ring + the holes inside it), each as its own set of paths.
fn split_islands(region: &PathsD) -> Vec<PathsD> {
    let mut groups: Vec<PathsD> = region.iter().filter(|p| is_positive(p)).map(|p| vec![p.clone()]).collect();
    for hole in region.iter().filter(|p| !is_positive(p)) {
        let at = pt(hole[0].x, hole[0].y);
        if let Some(g) = groups.iter_mut().find(|g| inside(at, &g[0])) {
            g.push(hole.clone());
        }
    }
    groups
}

/// Adaptive clearing (adaptive.rs): the bit's load stays at `stepover` of its diameter everywhere. One plan per separate
/// part of the pocket (geometry is the same for every depth pass), a helix in at each part's roomiest spot, constant-load
/// runs linked by short moves at depth where the way is already cut, then a lap round the walls on every pass.
/// Radial chip thinning: at a sideways cut of `engage` the chip is thinner than at full width, so the feed can rise
/// by 1 / sqrt(1 - (1 - 2·engage / D)²) for the same chip. Capped at 1.5× (the bit's saved feed is a slot value
/// rounded for safety) and at the machine's feed limit.
fn chip_thinning(engage: f64, diameter: f64, feed: f64, m: &Material) -> f64 {
    let k = 1.0 - 2.0 * engage / diameter;
    let up = if k.abs() < 1.0 { (1.0 / (1.0 - k * k).sqrt()).clamp(1.0, 1.5) } else { 1.0 };
    let limit = m.machine.as_ref().map_or(0.0, |l| l.feed_xy);
    let faster = feed * up;
    if limit > 0.0 { faster.min(limit).max(feed) } else { faster }
}

fn pocket_adaptive(op: &Op, tool: &Tool, boundary: &PathsD, m: &Material) -> Result<Toolpath, String> {
    use crate::adaptive::{plan, Params};
    let r = tool.diameter / 2.0;
    let params = Params { radius: r, engage: clampf(op.stepover, 0.03, 0.5) * tool.diameter, climb: op.climb, max_steps: 400_000 };
    let polys = |ps: &PathsD| -> Vec<Vec<Pt>> { ps.iter().map(pts_of).collect() };
    let mut parts = Vec::new();
    for g in split_islands(boundary) {
        let material = offset_region(&g, r); // what the bit can reach from this part
        let mut p = plan(&polys(&g), &polys(&material), &params)?;
        // the path as long straight pieces and arcs of few points: the posts turn them into G2 / G3
        for c in &mut p.comps {
            for run in &mut c.runs {
                let open: PathD = run.pts.iter().map(|q| PointD::new(q.x, q.y)).collect();
                let slim = simplify_paths(&vec![open], 0.0012, false);
                if let Some(s) = slim.first().filter(|s| s.len() >= 2) {
                    run.pts = pts_of(s);
                }
            }
        }
        parts.push((g, p));
    }
    let stepdown = step_down(op.stepdown, tool);
    let passes = passes_for(op.depth, stepdown);
    let mut tp = Toolpath { name: op.name.clone(), tool: -1, feed_xy: if op.feed_boost { chip_thinning(params.engage, tool.diameter, tool.feed_xy, m) } else { tool.feed_xy }, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
    let mut cur: Option<Pt> = None;
    for (g, p) in &parts {
        for comp in &p.comps {
            let start = pt(comp.entry.x + comp.helix, comp.entry.y);
            for k in 0..passes {
                let (z_prev, z) = (-op.depth * k as f64 / passes as f64 + 0.0, -op.depth * (k + 1) as f64 / passes as f64);
                if let Some(c) = cur {
                    rapid_to(&mut tp, c, Some(m.retract_z));
                }
                rapid_to(&mut tp, start, Some(m.retract_z));
                cut_to(&mut tp, start, Some(z_prev)); // down through the part already cut above
                if comp.helix > 0.0 {
                    // a shallow helix about the entry: the hole it leaves is wider than the bit, so the first cut out is light
                    let pitch = (2.0 * PI * comp.helix * 3f64.to_radians().tan()).max(0.02);
                    let turns = ((z_prev - z) / pitch).ceil().max(1.0);
                    let n = (turns * 18.0) as usize;
                    for i in 1..=n {
                        let a = 2.0 * PI * turns * i as f64 / n as f64 * if op.climb { 1.0 } else { -1.0 };
                        cut_to(&mut tp, pt(comp.entry.x + comp.helix * a.cos(), comp.entry.y + comp.helix * a.sin()), Some(z_prev + (z - z_prev) * i as f64 / n as f64));
                    }
                } else {
                    cut_to(&mut tp, start, Some(z));
                }
                cur = Some(start);
                for (ri, run) in comp.runs.iter().enumerate() {
                    if ri > 0 {
                        let q = run.pts[0];
                        if run.down {
                            cut_to(&mut tp, q, Some(z));
                        } else {
                            rapid_to(&mut tp, cur.unwrap(), Some(m.retract_z));
                            rapid_to(&mut tp, q, Some(m.retract_z));
                            cut_to(&mut tp, q, Some(z));
                        }
                    }
                    for &q in &run.pts[1..] {
                        cut_to(&mut tp, q, Some(z));
                    }
                    cur = run.pts.last().copied();
                }
                // the walls: one lap round every edge of this part (outer rings CCW, island rings CW = climb)
                for ring in g {
                    let mut ring = ring.clone();
                    if !op.climb {
                        ring.reverse();
                    }
                    let mut pts = pts_of(&ring);
                    let from = cur.unwrap();
                    let bi = (0..pts.len()).min_by(|&a, &b| dist(from, pts[a]).total_cmp(&dist(from, pts[b]))).unwrap_or(0);
                    pts.rotate_left(bi);
                    pts.push(pts[0]);
                    rapid_to(&mut tp, from, Some(m.retract_z));
                    rapid_to(&mut tp, pts[0], Some(m.retract_z));
                    cut_to(&mut tp, pts[0], Some(z));
                    for &q in &pts[1..] {
                        cut_to(&mut tp, q, Some(z));
                    }
                    cur = Some(pts[0]);
                }
            }
        }
    }
    if let Some(c) = cur {
        rapid_to(&mut tp, c, Some(m.retract_z));
    }
    if tp.moves.is_empty() {
        return Err("nothing to clear".into());
    }
    Ok(tp)
}

fn pocket_raster(op: &Op, tool: &Tool, boundary: &PathsD, step: f64, m: &Material) -> Toolpath {
    let (sn, cs) = (op.raster_angle as f64).to_radians().sin_cos();
    let rot = |p: Pt| pt(p.x * cs + p.y * sn, -p.x * sn + p.y * cs); // rows become horizontal
    let back = |p: Pt| pt(p.x * cs - p.y * sn, p.x * sn + p.y * cs);
    let polys: Vec<Vec<Pt>> = boundary.iter().map(|p| pts_of(p).into_iter().map(rot).collect()).collect();
    let (y0, y1) = polys.iter().flatten().fold((1e300_f64, -1e300_f64), |(a, b), p| (a.min(p.y), b.max(p.y)));
    // rows: even-odd crossings of each scan line, as (x from, x to) pieces left to right
    let mut rows: Vec<(f64, Vec<(f64, f64)>)> = Vec::new();
    let n = (((y1 - y0) / step).ceil() as usize).max(1);
    for k in 0..=n {
        let y = (y0 + (y1 - y0) * k as f64 / n as f64).min(y1 - 1e-6).max(y0 + 1e-6); // first / last row just inside the walls
        let mut xs: Vec<f64> = Vec::new();
        for p in &polys {
            for i in 0..p.len() {
                let (a, b) = (p[i], p[(i + 1) % p.len()]);
                if (a.y <= y) != (b.y <= y) {
                    xs.push(a.x + (b.x - a.x) * (y - a.y) / (b.y - a.y));
                }
            }
        }
        xs.sort_by(f64::total_cmp);
        let pieces: Vec<(f64, f64)> = xs.as_chunks::<2>().0.iter().map(|c| (c[0], c[1])).filter(|c| c.1 - c.0 > 1e-6).collect();
        if !pieces.is_empty() {
            rows.push((y, pieces));
        }
    }
    let inside_boundary = |q: Pt| boundary.iter().filter(|p| inside(q, p)).count() % 2 == 1;
    let stepdown = step_down(op.stepdown, tool);
    let passes = passes_for(op.depth, stepdown);
    let mut tp = Toolpath { name: op.name.clone(), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
    for k in 0..passes {
        let (z_prev, z) = (-op.depth * k as f64 / passes as f64, -op.depth * (k + 1) as f64 / passes as f64);
        let mut cur: Option<Pt> = None;
        let mut flip = false;
        for (y, pieces) in &rows {
            let mut segs: Vec<(Pt, Pt)> = pieces.iter().map(|&(a, b)| (back(pt(a, *y)), back(pt(b, *y)))).collect();
            if flip {
                segs.reverse();
                for s in &mut segs {
                    *s = (s.1, s.0);
                }
            }
            flip = !flip;
            for (a, b) in segs {
                // stay down when the straight link to the next row piece lies inside the pocket
                let down = cur.is_some_and(|c| (1..8).all(|t| inside_boundary(lerp(c, a, t as f64 / 8.0))));
                if down {
                    cut_to(&mut tp, a, Some(z));
                } else {
                    if let Some(c) = cur {
                        rapid_to(&mut tp, c, Some(m.retract_z));
                    }
                    rapid_to(&mut tp, a, Some(m.retract_z));
                    if op.entry == Entry::Plunge {
                        cut_to(&mut tp, a, Some(z));
                    } else {
                        // ramp down along the row piece, then come back along it at depth
                        cut_to(&mut tp, a, Some(z_prev));
                        cut_to(&mut tp, b, Some(z));
                        cut_to(&mut tp, a, Some(z));
                    }
                }
                cut_to(&mut tp, b, Some(z));
                cur = Some(b);
            }
        }
        // walls: the region's outer rings run CCW and its island rings CW, which is climb (same rule as the ring pocket)
        for p in boundary {
            let mut ring = p.clone();
            if !op.climb {
                ring.reverse();
            }
            let mut pts = pts_of(&ring);
            pts.push(pts[0]);
            let down = cur.is_some_and(|c| (1..8).all(|t| inside_boundary(lerp(c, pts[0], t as f64 / 8.0))));
            if !down {
                if let Some(c) = cur {
                    rapid_to(&mut tp, c, Some(m.retract_z));
                }
                rapid_to(&mut tp, pts[0], Some(m.retract_z));
            }
            for &q in &pts {
                cut_to(&mut tp, q, Some(z));
            }
            cur = pts.last().copied();
        }
        if let Some(c) = cur {
            rapid_to(&mut tp, c, Some(m.retract_z));
        }
    }
    tp
}

/// Straight (peck) drilling at `ctr`: full retract between pecks. Shared by drill and the small-hole bore fallback.
fn peck_drill(tp: &mut Toolpath, ctr: Pt, op: &Op, m: &Material) {
    rapid_to(tp, ctr, Some(m.retract_z));
    let peck = if op.peck > 0.0 { op.peck } else { op.depth };
    let mut d = peck.min(op.depth);
    loop {
        cut_to(tp, ctr, Some(-d));
        rapid_to(tp, ctr, Some(m.retract_z));
        if d >= op.depth - 1e-9 {
            break;
        }
        d = (d + peck).min(op.depth);
    }
}

/// Drills at the centre of each shape's bounding box (circles -> their centre). Full retract between pecks.
/// darkness 0..1 through the op's brightness, contrast and gamma (defaults leave it as is)
fn photo_tone(op: &Op, t: f64) -> f64 {
    let c = if op.photo_contrast > 0.0 { op.photo_contrast } else { 1.0 };
    let g = if op.photo_gamma > 0.0 { op.photo_gamma } else { 1.0 };
    ((t - 0.5) * c + 0.5 - op.photo_brightness).clamp(0.0, 1.0).powf(g)
}

/// Moulding (VCarve "Moulding Toolpath"): the open `section` vector, laid across each rail (its width centred on the
/// rail, its top = the board surface, lower = deeper), is carved along every rail. Passes `stepover` × bit apart
/// across the width; each pass's height is where the bit (end mill, ball nose or V-bit) first touches the profile
/// within its own width (drop cutter, so it never cuts into the shape); depth passes `stepdown` apart when deeper.
/// With a clearing bit (a larger end mill, `op.clear_tool`) that roughs first, staying `op.allowance` (default 0.02 in)
/// above the profile in its own toolpath, and the op's bit then finishes in one pass at full depth.
pub fn generate_moulding(op: &Op, tool: &Tool, rails: &[Contour], section: &Contour, m: &Material, clear_tool: Option<&Tool>) -> CamResult {
    let mut res = CamResult::default();
    let sp = flatten(section, TOL);
    let b = bounds(section);
    if sp.len() < 2 || b.w() < 1e-6 {
        res.warnings.push(format!("{}: the cross-section must be an open vector with some width: draw its profile from left to right", op.name));
        return res;
    }
    let rough = clear_tool.filter(|c| c.kind == crate::document::ToolType::EndMill && c.diameter > tool.diameter + 1e-6);
    if let Some(big) = rough {
        let leave = if op.allowance > 0.0 { op.allowance } else { 0.02 };
        let rop = Op { stepover: 0.4, ..op.clone() };
        for mut tp in moulding_sweep(&rop, big, rails, &sp, b, m, leave, false) {
            tp.name = format!("{} [clear]", tp.name);
            tp.tool = op.clear_tool;
            res.paths.push(tp);
        }
    }
    res.paths.extend(moulding_sweep(op, tool, rails, &sp, b, m, 0.0, rough.is_some()));
    for (i, p) in res.paths.iter_mut().enumerate().skip(1) {
        if !p.name.ends_with("[clear]") {
            p.name = indexed_name(&op.name, i);
        }
    }
    res
}

/// The moulding passes for one bit: tips `leave` above the profile; `one_pass` = straight to full depth (finishing
/// after a clearing bit)
#[allow(clippy::too_many_arguments)]
fn moulding_sweep(op: &Op, tool: &Tool, rails: &[Contour], sp: &[Pt], b: Rect, m: &Material, leave: f64, one_pass: bool) -> Vec<Toolpath> {
    use crate::document::ToolType;
    let mut out = Vec::new();
    // depth below the top at a distance u across (0 = the rail): the deepest point of the profile there
    let width = b.w();
    let depth_at = |u: f64| -> f64 {
        let x = u + b.x0 + width / 2.0;
        let mut d: Option<f64> = None;
        for w in sp.windows(2) {
            let (a, c) = (w[0], w[1]);
            if (a.x - x) * (c.x - x) <= 0.0 && (a.x - c.x).abs() > 1e-12 {
                let y = a.y + (c.y - a.y) * (x - a.x) / (c.x - a.x);
                d = Some(d.map_or(b.y1 - y, |v: f64| v.max(b.y1 - y)));
            }
        }
        d.unwrap_or(0.0).min(m.t)
    };
    let r = tool.diameter / 2.0;
    let tan_half = (tool.angle / 2.0).to_radians().tan().max(1e-6);
    // the tip's lowest height at offset s without the bit's side cutting below the profile anywhere under it
    let tip_at = |s: f64| -> f64 {
        let n = 24;
        let mut z = f64::MIN;
        for k in 0..=n {
            let du = -r + 2.0 * r * k as f64 / n as f64;
            let rise = match tool.kind {
                _ if !tool.form.is_empty() => match tool.form_rise(du.abs()) {
                    Some(h) => h,
                    None => continue, // outside the drawn form
                },
                ToolType::BallNose | ToolType::TaperedBall => tool.ball_rise(du),
                ToolType::VBit => du.abs() / tan_half,
                _ => 0.0,
            };
            z = z.max(-depth_at(s + du) - rise);
        }
        (z + leave).min(0.0)
    };
    let step = (tool.diameter * if op.stepover > 0.0 { op.stepover } else { 0.15 }).max(0.002);
    let n = ((width / step).ceil() as usize).max(1);
    let offsets: Vec<f64> = (0..=n).map(|k| -width / 2.0 + width * k as f64 / n as f64).collect();
    let stepdown = step_down(op.stepdown, tool);
    let deepest = offsets.iter().map(|s| -tip_at(*s)).fold(0.0, f64::max);
    let levels = if one_pass { 1 } else { passes_for(deepest, stepdown) };
    for rail in rails {
        let p = flatten(rail, TOL);
        if p.len() < 2 {
            continue;
        }
        let mut tp = Toolpath { name: op.name.clone(), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
        for level in 1..=levels {
            let floor = -deepest * level as f64 / levels as f64;
            for (i, s) in offsets.iter().enumerate() {
                let z = tip_at(*s).max(floor);
                if z > -1e-4 {
                    continue; // nothing to cut on this line at this level
                }
                let mut line = offset_line(&p, *s, rail.closed);
                if !rail.closed && i % 2 == 1 {
                    line.reverse(); // zig-zag across the width
                }
                rapid_to(&mut tp, line[0], Some(m.retract_z));
                cut_to(&mut tp, line[0], Some(z));
                for q in line.iter().skip(1) {
                    cut_to(&mut tp, *q, None);
                }
                rapid_to(&mut tp, *line.last().unwrap(), Some(m.retract_z));
            }
        }
        if !tp.moves.is_empty() {
            out.push(tp);
        }
    }
    out
}

/// `p` moved sideways by `d` (left of its direction is +), corners mitred; closed lines wrap round
fn offset_line(p: &[Pt], d: f64, closed: bool) -> Vec<Pt> {
    let n = p.len();
    let norm = |a: Pt, b: Pt| { let l = dist(a, b).max(1e-12); pt(-(b.y - a.y) / l, (b.x - a.x) / l) };
    let mut out: Vec<Pt> = (0..n)
        .map(|i| {
            let prev = if i > 0 { Some(norm(p[i - 1], p[i])) } else if closed { Some(norm(p[n - 1], p[0])) } else { None };
            let next = if i + 1 < n { Some(norm(p[i], p[i + 1])) } else if closed { Some(norm(p[n - 1], p[0])) } else { None };
            let nn = match (prev, next) {
                (Some(a), Some(b)) => {
                    let m = pt(a.x + b.x, a.y + b.y);
                    let k = 1.0 + a.x * b.x + a.y * b.y; // miter: (a+b) / (1 + a·b)
                    if k > 0.2 { m * (1.0 / k) } else { a }
                }
                (Some(a), None) | (None, Some(a)) => a,
                _ => pt(0.0, 0.0),
            };
            p[i] + nn * d
        })
        .collect();
    if closed && n > 1 && dist(out[0], out[n - 1]) > 1e-9 {
        out.push(out[0]);
    }
    out
}

/// Drag knife (VCarve's gadget): the blade tip trails the holder's pivot by `op.drag_knife`, so the pivot runs that
/// far past each point of the line, and at a corner sharper than 10° it swings round the corner point at that radius
/// before going on (the blade turns in place). Passes by the pass depth, lifting between them; the spindle stays off
/// (RPM 0 on the bit).
pub fn generate_drag_knife(op: &Op, tool: &Tool, contours: &[Contour], m: &Material) -> CamResult {
    let mut res = CamResult::default();
    if !depth_checks(op, m, &mut res) {
        return res;
    }
    let o = op.drag_knife;
    if o > 0.06 {
        res.warnings.push(format!("{}: a blade offset of {} in is large: drag knife blades are usually 0.010–0.020 in (0.25–0.5 mm) off center. Check the units", op.name, (o * 1000.0).round() / 1000.0));
    }
    let tol = 10f64.to_radians();
    for c in contours {
        let mut pts = flatten(c, TOL);
        pts.dedup_by(|a, b| dist(*a, *b) < 1e-6);
        if c.closed && pts.len() > 2 && dist(pts[0], pts[pts.len() - 1]) < 1e-6 {
            pts.pop();
        }
        if pts.len() < 2 {
            continue;
        }
        if c.closed {
            pts.push(pts[0]);
            pts.push(pts[1]); // once more along the first segment, so its corner gets its swivel too
        }
        let dir = |a: Pt, b: Pt| { let l = dist(a, b).max(1e-12); pt((b.x - a.x) / l, (b.y - a.y) / l) };
        let mut tp = Toolpath { name: indexed_name(&op.name, res.paths.len()), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
        let start = pts[0] + dir(pts[0], pts[1]) * o;
        // where the pivot goes, once round
        let mut pivot = Vec::new();
        for i in 1..pts.len() {
            let din = dir(pts[i - 1], pts[i]);
            pivot.push(pts[i] + din * o);
            if let Some(&next) = pts.get(i + 1) {
                let dout = dir(pts[i], next);
                let (a0, mut turn) = (din.y.atan2(din.x), dout.y.atan2(dout.x) - din.y.atan2(din.x));
                turn = (turn + PI).rem_euclid(2.0 * PI) - PI; // the short way round
                if turn.abs() > tol {
                    let n = ((turn.abs() / 10f64.to_radians()).ceil() as usize).max(2);
                    for k in 1..=n {
                        let a = a0 + turn * k as f64 / n as f64;
                        pivot.push(pts[i] + pt(a.cos(), a.sin()) * o);
                    }
                }
            }
        }
        // thick vinyl, card or leather: the pass depth splits the cut (ticket #43: it always cut in one pass)
        let passes = passes_for(op.depth, step_down(op.stepdown, tool));
        for k in 1..=passes {
            rapid_to(&mut tp, start, Some(m.retract_z)); // lifted between passes: the blade sets itself on the first line again
            cut_to(&mut tp, start, Some(-op.depth * k as f64 / passes as f64));
            for &q in &pivot {
                cut_to(&mut tp, q, None);
            }
            let last = last_xy(&tp, start);
            rapid_to(&mut tp, last, Some(m.retract_z));
        }
        res.paths.push(tp);
    }
    if tool.rpm > 0 {
        res.warnings.push(format!("{}: a drag knife must not spin: set the bit's spindle speed (RPM) to 0, so the G-code never turns the spindle on", op.name));
    }
    res
}

/// Keyhole slots (Profile with `keyhole`): the cutter's wide head can only go down where the screw goes in, so each
/// vector is cut in one pass at full depth from its first point to its end and back again, lifting at the start.
/// A closed vector runs once round. Draw the slot as a line from the screw entry towards where the screw should hang.
pub fn generate_keyhole(op: &Op, tool: &Tool, contours: &[Contour], m: &Material) -> CamResult {
    let mut res = CamResult::default();
    if !depth_checks(op, m, &mut res) {
        return res;
    }
    for c in contours {
        let pts = flatten(c, TOL);
        if pts.len() < 2 {
            continue;
        }
        let mut tp = Toolpath { name: indexed_name(&op.name, res.paths.len()), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
        rapid_to(&mut tp, pts[0], Some(m.retract_z));
        cut_to(&mut tp, pts[0], Some(-op.depth));
        for p in pts.iter().skip(1) {
            cut_to(&mut tp, *p, None);
        }
        if !c.closed {
            for p in pts.iter().rev().skip(1) {
                cut_to(&mut tp, *p, None);
            }
        }
        rapid_to(&mut tp, pts[0], Some(m.retract_z));
        res.paths.push(tp);
    }
    res
}

/// VCarve "Rounding" (Pocket with `rounding` on a rotary job): a square blank of side `op.rounding` turned on the A
/// axis is cut round to the job's diameter. Z0 is the finished surface, so the square's corners stand
/// (side·√2 − diameter) / 2 above it. Each pass spirals the X length of the selected shapes, one bit stepover per
/// turn, then the next pass comes back a stepdown lower; the last is at Z0. On the unrolled board a turn runs from
/// Y 0 to Y = circumference and then a "seam" move back to Y 0 at the same X / Z, which `wrap_jobs` turns into
/// carrying on round (A keeps counting up) instead of turning back.
/// ponytail: no roughing / finishing split or climb choice; add when a user asks.
pub fn generate_rounding(op: &Op, tool: &Tool, contours: &[Contour], m: &Material) -> CamResult {
    let mut res = CamResult::default();
    let Some(dia) = m.rotary else {
        res.warnings.push(format!("{}: rounding needs a rotary job (Job Setup › Rotary)", op.name));
        return res;
    };
    let top = (op.rounding * std::f64::consts::SQRT_2 - dia) / 2.0;
    if top <= 1e-6 {
        res.warnings.push(format!("{}: a {} in square already fits inside the {} in diameter: nothing to round", op.name, op.rounding, dia));
        return res;
    }
    let mut span = Rect::default();
    for c in contours {
        span.add_rect(&bounds(c));
    }
    if span.is_empty() || span.w() <= 0.0 {
        res.warnings.push(format!("{}: select a shape across the length to round", op.name));
        return res;
    }
    if m.retract_z < top + 0.05 {
        res.warnings.push(format!("{}: the travel heights must clear the blank's corners, {:.3} in above the zero", op.name, top));
    }
    let circ = std::f64::consts::PI * dia;
    let step = (tool.diameter * if op.stepover > 0.0 { op.stepover.min(1.0) } else { 0.5 }).max(0.005);
    let down = step_down(op.stepdown, tool).max(0.01);
    let mut levels: Vec<f64> = Vec::new();
    let mut z = top;
    while z > 1e-9 {
        z = (z - down).max(0.0);
        levels.push(z);
    }
    let turns = (span.w() / step).ceil().max(1.0) as usize;
    let dx = span.w() / turns as f64;
    let mut tp = Toolpath { name: op.name.clone(), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
    rapid_to(&mut tp, pt(span.x0, 0.0), Some(m.retract_z));
    let mut x = span.x0;
    for (k, z) in levels.iter().enumerate() {
        let dir = if k % 2 == 0 { 1.0 } else { -1.0 };
        cut_to(&mut tp, pt(x, 0.0), Some(*z));
        for _ in 0..turns {
            x += dir * dx;
            cut_to(&mut tp, pt(x, circ), None);
            tp.moves.push(Move::linear(None, Some(0.0), None)); // the seam: the same place on the blank
        }
        // one more turn at the end so the far edge is cut all the way round
        cut_to(&mut tp, pt(x, circ), None);
        tp.moves.push(Move::linear(None, Some(0.0), None));
    }
    rapid_to(&mut tp, pt(x, 0.0), Some(m.retract_z));
    res.paths.push(tp);
    res
}

pub fn generate_drill(op: &Op, tool: &Tool, contours: &[Contour], m: &Material) -> CamResult {
    let mut res = CamResult::default();
    // countersink: the cone is `countersink` wide at the surface when its tip is that deep
    let sunk;
    let op = if op.countersink > 0.0 && tool.kind == ToolType::VBit {
        sunk = Op { depth: op.countersink / 2.0 / (tool.angle / 2.0).to_radians().tan().max(1e-6), peck: 0.0, ..op.clone() };
        &sunk
    } else {
        op
    };
    if !depth_checks(op, m, &mut res) {
        return res;
    }
    let fit = op.fit_holes && tool.kind == ToolType::VBit;
    let tan_half = (tool.angle / 2.0).to_radians().tan().max(1e-6);
    for c in contours {
        let b = bounds(c);
        if b.is_empty() {
            continue;
        }
        let sized;
        let op = if fit {
            sized = Op { depth: (b.w().min(b.h()) / 2.0 / tan_half).min(op.depth), peck: 0.0, ..op.clone() };
            &sized
        } else {
            op
        };
        if !fit && (b.w() > tool.diameter * 1.05 || b.h() > tool.diameter * 1.05) {
            res.warnings.push(format!("{}: a hole is bigger than the drill, only its center is drilled", op.name));
        }
        let ctr = pt((b.x0 + b.x1) / 2.0, (b.y0 + b.y1) / 2.0);
        let mut tp = Toolpath { name: indexed_name(&op.name, res.paths.len()), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
        peck_drill(&mut tp, ctr, op, m);
        res.paths.push(tp);
    }
    res
}

// ---- medial axis (Voronoi of the outline segments, inner edges only) ------------------------------------------------
// Each skeleton point carries r = distance to the nearest outline; a V-bit on the skeleton at depth r / tan(angle/2)
// carves exactly up to the outline, so following the skeleton carves the whole shape (VCarve-style, not offset rings).
#[derive(Clone, Copy, Debug)]
struct SkelPt {
    p: Pt,
    r: f64,
}

type Key = (i64, i64);
fn key(p: Pt) -> Key {
    ((p.x * 1e6).round() as i64, (p.y * 1e6).round() as i64)
}

fn region_boxes(region: &PathsD) -> Vec<Rect> {
    region
        .iter()
        .map(|p| {
            let mut b = Rect::default();
            for q in p {
                b.add(pt(q.x, q.y));
            }
            b
        })
        .collect()
}
fn in_box(b: &Rect, q: Pt, pad: f64) -> bool {
    q.x >= b.x0 - pad && q.x <= b.x1 + pad && q.y >= b.y0 - pad && q.y <= b.y1 + pad
}
fn inside_region(region: &PathsD, boxes: &[Rect], q: Pt) -> bool {
    region.iter().zip(boxes).filter(|(p, b)| in_box(b, q, 0.0) && inside(q, p)).count() % 2 == 1
}

fn medial_axis(region: &PathsD) -> Vec<Vec<SkelPt>> {
    const S: f64 = 1e5; // integer coordinates at 1e-5 in
    let mut segs: Vec<[i32; 4]> = Vec::new();
    for p in region {
        for i in 0..p.len() {
            let (a, b) = (p[i], p[(i + 1) % p.len()]);
            let sg = [(a.x * S).round() as i32, (a.y * S).round() as i32, (b.x * S).round() as i32, (b.y * S).round() as i32];
            if sg[0..2] != sg[2..4] {
                segs.push(sg);
            }
        }
    }
    let mut pieces: Vec<Vec<SkelPt>> = Vec::new();
    if segs.len() < 3 {
        return pieces;
    }
    let Ok(vd) = VBuilder::<i32>::default().with_segments(segs.iter()).and_then(|b| b.build()) else {
        return pieces; // ponytail: a Voronoi failure carves nothing (warned as "nothing to carve")
    };
    let seg_pt = |i: usize, high: bool| if high { pt(segs[i][2] as f64 / S, segs[i][3] as f64 / S) } else { pt(segs[i][0] as f64 / S, segs[i][1] as f64 / S) };
    let site_dist = |c: &boostvoronoi::prelude::Cell, q: Pt| {
        let i = c.source_index().usize();
        if c.contains_point() {
            dist(q, seg_pt(i, c.source_category() == SourceCategory::SegmentEnd))
        } else {
            dist_to_segment(q, seg_pt(i, false), seg_pt(i, true))
        }
    };
    let boxes = region_boxes(region);
    let vpt = |v| {
        let v = vd.vertex(v).unwrap();
        pt(v.x() / S, v.y() / S)
    };
    for e in vd.edges() {
        let eid = e.id();
        let Ok(twin) = e.twin() else { continue };
        if !e.is_primary() || !vd.edge_is_finite(eid).unwrap_or(false) || eid.usize() > twin.usize() {
            continue;
        }
        let tw = vd.edge(twin).unwrap();
        let (a, b) = (vpt(e.vertex0().unwrap()), vpt(tw.vertex0().unwrap()));
        // an edge never crosses the outline, so one with an end outside every ring's box is outside; nearly parallel
        // sites put such ends far away, and sampling that parabola every 0.01 in ran out of memory (web, 2026-11-06)
        if !boxes.iter().any(|bx| in_box(bx, a, 1e-3)) || !boxes.iter().any(|bx| in_box(bx, b, 1e-3)) {
            continue;
        }
        let cell = vd.cell(e.cell().unwrap()).unwrap();
        let tcell = vd.cell(tw.cell().unwrap()).unwrap();
        let mut pts: Vec<Pt> = Vec::new();
        if e.is_curved() {
            // parabola: focus = the point site, directrix = the segment site
            let (pc, sc) = if cell.contains_point() { (cell, tcell) } else { (tcell, cell) };
            let f = seg_pt(pc.source_index().usize(), pc.source_category() == SourceCategory::SegmentEnd);
            let (p0, p1) = (seg_pt(sc.source_index().usize(), false), seg_pt(sc.source_index().usize(), true));
            let mut u = p1 - p0;
            let l = u.x.hypot(u.y);
            u = pt(u.x / l, u.y / l);
            let n = pt(-u.y, u.x);
            let steps = ((dist(a, b) / 0.01).ceil() as i32).max(2);
            for k in 0..=steps {
                if k == 0 {
                    pts.push(a);
                    continue;
                }
                if k == steps {
                    pts.push(b);
                    continue;
                }
                let q = lerp(a, b, k as f64 / steps as f64);
                let t = (q.x - p0.x) * u.x + (q.y - p0.y) * u.y;
                let dd = pt(p0.x + u.x * t, p0.y + u.y * t);
                let d = pt(dd.x - f.x, dd.y - f.y);
                let nd = n.x * d.x + n.y * d.y;
                if nd.abs() < 1e-12 {
                    pts.push(q);
                    continue;
                }
                let h = -(d.x * d.x + d.y * d.y) / (2.0 * nd);
                pts.push(pt(dd.x + n.x * h, dd.y + n.y * h));
            }
        } else {
            pts = vec![a, b];
        }
        let half = pts.len() / 2;
        let mid = lerp(pts[half - if pts.len().is_multiple_of(2) { 1 } else { 0 }], pts[half], 0.5);
        if !inside_region(region, &boxes, mid) {
            continue;
        }
        pieces.push(pts.into_iter().map(|q| SkelPt { p: q, r: site_dist(cell, q) }).collect());
    }
    // join pieces into chains at shared endpoints; chains stop at junctions (degree != 2)
    let mut at: HashMap<Key, Vec<usize>> = HashMap::new();
    for (i, pc) in pieces.iter().enumerate() {
        at.entry(key(pc[0].p)).or_default().push(i);
        at.entry(key(pc[pc.len() - 1].p)).or_default().push(i);
    }
    let deg = |p: Pt| at.get(&key(p)).map_or(0, |v| v.len());
    let mut used = vec![false; pieces.len()];
    let mut chains: Vec<Vec<SkelPt>> = Vec::new();
    let mut walk = |start: usize, from_front: bool, used: &mut Vec<bool>| {
        let mut chain: Vec<SkelPt> = Vec::new();
        let (mut i, mut forward) = (start, from_front);
        loop {
            used[i] = true;
            let pc = &pieces[i];
            let k0 = if chain.is_empty() { 0 } else { 1 };
            for k in k0..pc.len() {
                chain.push(if forward { pc[k] } else { pc[pc.len() - 1 - k] });
            }
            let nb = &at[&key(chain[chain.len() - 1].p)];
            if nb.len() != 2 {
                break;
            }
            let j = if nb[0] == i { nb[1] } else { nb[0] };
            if used[j] {
                break;
            }
            forward = key(pieces[j][0].p) == key(chain[chain.len() - 1].p);
            i = j;
        }
        chains.push(chain);
    };
    for i in 0..pieces.len() {
        // start from endpoints / junctions
        if used[i] {
            continue;
        }
        let f = deg(pieces[i][0].p) != 2;
        let b = deg(pieces[i][pieces[i].len() - 1].p) != 2;
        if f {
            walk(i, true, &mut used);
        } else if b {
            walk(i, false, &mut used);
        }
    }
    for i in 0..pieces.len() {
        if !used[i] {
            walk(i, true, &mut used); // leftover loops
        }
    }
    chains
}

/// Depth-first walk over the skeleton graph (junctions where branches meet), retracing branches to get back to the
/// junction, so a whole shape is carved without lifting.
struct SkelWalk<'a> {
    skeleton: &'a [Vec<SkelPt>],
    adj: HashMap<Key, Vec<usize>>,
    done: Vec<bool>,
    max_depth: f64,
    start: f64,
    tan_half: f64,
    cur: Pt,
}
impl SkelWalk<'_> {
    fn z_at(&self, r: f64) -> f64 {
        -self.max_depth.min(self.start + r / self.tan_half)
    }
    fn emit_chain(&self, tp: &mut Toolpath, j: usize, reverse: bool) {
        let ch = &self.skeleton[j];
        if !reverse {
            for s in &ch[1..] {
                cut_to(tp, s.p, Some(self.z_at(s.r)));
            }
        } else {
            for s in ch[..ch.len() - 1].iter().rev() {
                cut_to(tp, s.p, Some(self.z_at(s.r)));
            }
        }
    }
    fn adj_of(&self, p: Pt) -> &[usize] {
        self.adj.get(&key(p)).map_or(&[], |v| v.as_slice())
    }
    /// Not recursive on purpose: a big traced drawing has skeletons thousands of junctions deep, and the browser's
    /// stack ran out ("Maximum call stack size exceeded", error log 2026-12-11). Same order of moves as the recursion.
    fn walk(&mut self, tp: &mut Toolpath, at: Pt, must_return: bool) {
        struct Frame {
            at: Pt,
            must_return: bool,
            branches: Vec<usize>,
            k: usize,
            /// the branch whose far end is being walked: (chain, entered at its front, far end, come back)
            open: Option<(usize, bool, Pt, bool)>,
        }
        let branches_at = |w: &Self, p: Pt| -> Vec<usize> { w.adj_of(p).iter().copied().filter(|&j| !w.done[j]).collect() };
        let mut stack = vec![Frame { at, must_return, branches: branches_at(self, at), k: 0, open: None }];
        while let Some(f) = stack.last_mut() {
            // a branch is finished (its far end walked, or nothing there): retrace, or stay at the far end and stop
            let mut close = f.open.take();
            let mut deeper = None;
            while close.is_none() && f.k < f.branches.len() {
                let (k, j) = (f.k, f.branches[f.k]);
                f.k += 1;
                if self.done[j] {
                    continue;
                }
                self.done[j] = true;
                let ch = &self.skeleton[j];
                let from_front = key(ch[0].p) == key(f.at);
                self.emit_chain(tp, j, !from_front);
                let far = if from_front { ch[ch.len() - 1].p } else { ch[0].p };
                let ret = f.must_return || k + 1 < f.branches.len();
                if self.adj_of(far).iter().any(|&q| !self.done[q]) {
                    f.open = Some((j, from_front, far, ret));
                    deeper = Some((far, ret));
                    break;
                }
                close = Some((j, from_front, far, ret));
            }
            if let Some((far, ret)) = deeper {
                let branches = branches_at(self, far);
                stack.push(Frame { at: far, must_return: ret, branches, k: 0, open: None });
                continue;
            }
            match close {
                Some((j, from_front, _, true)) => self.emit_chain(tp, j, from_front), // retrace back to the junction
                Some((_, _, far, false)) => {
                    self.cur = far;
                    stack.pop();
                }
                None => {
                    self.cur = f.at;
                    stack.pop();
                }
            }
        }
    }
}

/// Floor rings of one depth level: closed paths at `z`.
struct Level {
    paths: PathsD,
    z: f64,
}

fn region_contours(p: &PathsD) -> Vec<Contour> {
    p.iter().map(contour_of).collect()
}

pub fn generate_vcarve(op: &Op, tool: &Tool, contours: &[Contour], m: &Material, clear_tool: Option<&Tool>) -> CamResult {
    const V_STEP: f64 = 0.01; // ring spacing, inches
    let mut res = CamResult::default();
    if tool.kind != ToolType::VBit || tool.angle <= 0.0 || tool.angle >= 180.0 {
        res.warnings.push(format!("{}: needs a V-bit tool", op.name));
        return res;
    }
    let tan_half = (tool.angle / 2.0 * PI / 180.0).tan();
    let max_depth = if op.flat_depth > 0.0 { op.flat_depth.min(m.t) } else { m.t };
    if op.flat_depth > m.t {
        res.warnings.push(format!("{}: flat depth is deeper than the material", op.name));
    }
    let start = op.start_depth.max(0.0);
    if start >= max_depth {
        res.warnings.push(format!("{}: start depth must be above the flat depth", op.name));
        return res;
    }

    let mut polys = PathsD::new();
    for c in contours {
        if !c.closed {
            res.warnings.push(format!("{}: open shapes can't be v-carved, skipped", op.name));
            continue;
        }
        let p = to_path(c);
        if p.len() >= 3 {
            polys.push(p);
        }
    }
    if polys.is_empty() {
        return res;
    }
    let region = union_subjects_d(&polys, FillRule::EvenOdd, PREC);

    let mut levels: Vec<Level> = Vec::new(); // floor-clearing rings when the carve hits the flat depth
    // 0.001 in: well under the cut tolerance, far fewer sites
    let skeleton = medial_axis(&simplify_paths(&region, 0.001, true));
    if skeleton.is_empty() {
        res.warnings.push(format!("{}: nothing to carve", op.name));
        return res;
    }
    let mut capped = false;
    let mut deepest_v: f64 = 0.0;
    for sp in skeleton.iter().flatten() {
        if start + sp.r / tan_half > max_depth + 1e-9 {
            capped = true;
        }
        deepest_v = deepest_v.max(max_depth.min(start + sp.r / tan_half));
    }
    let cone_depth = tool.diameter / 2.0 / tan_half; // deepest V the bit itself can make
    if tool.diameter > 0.0 && deepest_v > cone_depth + 0.005 {
        res.warnings.push(format!(
            "{}: carves {:.3} in deep but the bit's V is only {:.3} in deep; the widest parts get stepped walls (use a wider bit or a flat depth)",
            op.name, deepest_v, cone_depth
        ));
    }
    let mut clearance = Toolpath::default(); // optional end-mill pass over the flat floor
    if capped {
        if op.flat_depth <= 0.0 {
            res.warnings.push(format!("{}: shape is too wide to carve to a point within the material; floor clamped to the thickness", op.name));
        }
        let s0 = (max_depth - start) * tan_half;
        let use_clear = clear_tool.filter(|c| c.kind == ToolType::EndMill && c.diameter > 0.0);
        if let Some(ct) = use_clear {
            // V-bit: one lap along the floor boundary so the wall meets the floor cleanly; end mill: offset pocket of the floor
            let edge = offset_region(&region, -s0);
            if !edge.is_empty() {
                levels.push(Level { paths: edge.clone(), z: -max_depth });
            }
            // ponytail: single depth pass at the flat depth; add stepdown passes if someone clears deep floors with a small end mill
            let flat = Op { kind: OpType::Pocket, depth: max_depth, stepdown: max_depth, entry: Entry::Plunge, ..op.clone() };
            let floor_region = region_contours(&edge);
            let pk = if floor_region.is_empty() { CamResult::default() } else { generate_pocket(&flat, ct, &floor_region, m) };
            match pk.paths.into_iter().next() {
                Some(p) if !p.moves.is_empty() => {
                    clearance = p;
                    clearance.name = format!("{} [clearance]", op.name);
                }
                _ => res.warnings.push(format!("{}: clearance tool is too big for the flat area, V-bit clears it", op.name)),
            }
        }
        if use_clear.is_none() || clearance.moves.is_empty() {
            // the V-bit clears the floor with its flat width at that depth
            let width = 2.0 * s0;
            let step = V_STEP.max(0.4 * width);
            // Small regions: every ring straight from the outline (C++ parity). Busy drawings: each ring from the
            // last, thinned when heavy (see generate_pocket); offsetting a big region by a growing distance every
            // time was seconds per ring.
            if region.iter().map(Vec::len).sum::<usize>() <= 1000 {
                let mut s = s0;
                loop {
                    let p = offset_region(&region, -s);
                    if p.is_empty() {
                        break;
                    }
                    levels.push(Level { paths: p, z: -max_depth });
                    s += step;
                }
            } else {
                let mut p = offset_region(&region, -s0);
                while !p.is_empty() {
                    levels.push(Level { paths: p.clone(), z: -max_depth });
                    if p.iter().map(Vec::len).sum::<usize>() > 2000 {
                        p = simplify_paths(&p, TOL / 10.0, true);
                    }
                    p = offset_region(&p, -step);
                }
            }
        }
    }

    let mut preclear = Toolpath::default(); // start depth > 0: remove the material above the carving first
    if start > 1e-9 {
        match clear_tool.filter(|c| c.kind == ToolType::EndMill) {
            Some(ct) => {
                let flat = Op { kind: OpType::Pocket, depth: start, stepdown: 0.0, entry: Entry::Plunge, allowance: 0.0, bind: BTreeMap::new(), ..op.clone() };
                let pk = generate_pocket(&flat, ct, &region_contours(&region), m);
                if let Some(p) = pk.paths.into_iter().next() {
                    preclear = p;
                    preclear.name = format!("{} [clear to start depth]", op.name);
                    preclear.tool = op.clear_tool;
                }
                res.warnings.extend(pk.warnings);
            }
            None => res.warnings.push(format!("{}: start depth needs a clearance end mill to remove the material above it", op.name)),
        }
    }

    let mut tp = Toolpath { name: op.name.clone(), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
    let mut first = true;
    let mut cur = Pt::default();
    {
        // deep carves in layers like VCarve: at each pass depth L above the deepest point, one lap of the outline
        // inset to where the carve is L deep, so the final skeleton pass doesn't take the whole V in one go
        let stepdown = step_down(op.stepdown, tool);
        let mut deepest: f64 = 0.0;
        for sp in skeleton.iter().flatten() {
            deepest = deepest.max(max_depth.min(start + sp.r / tan_half));
        }
        let mut l = start + stepdown;
        while stepdown > 0.0 && l < deepest - 1e-3 {
            for mut p in offset_region(&region, -(l - start) * tan_half) {
                if p.len() < 3 {
                    continue;
                }
                let hole = !is_positive(&p);
                if is_positive(&p) == hole {
                    p.reverse(); // outer CCW, holes CW (climb)
                }
                if !first {
                    rapid_to(&mut tp, cur, Some(m.retract_z));
                }
                let p0 = pt(p[0].x, p[0].y);
                rapid_to(&mut tp, p0, Some(m.retract_z));
                for q in &p {
                    cut_to(&mut tp, pt(q.x, q.y), Some(-l));
                }
                cut_to(&mut tp, p0, Some(-l));
                cur = p0;
                first = false;
            }
            l += stepdown;
        }
    }
    {
        // follow the medial axis: depth = distance to the outline / tan(half angle), capped at the flat depth
        let boxes = region_boxes(&region);
        let mut adj: HashMap<Key, Vec<usize>> = HashMap::new();
        for (i, ch) in skeleton.iter().enumerate() {
            adj.entry(key(ch[0].p)).or_default().push(i);
            adj.entry(key(ch[ch.len() - 1].p)).or_default().push(i);
        }
        let mut w = SkelWalk { skeleton: &skeleton, adj, done: vec![false; skeleton.len()], max_depth, start, tan_half, cur };
        // components: start each at a leaf (dead end) when there is one, so the walk needs the least retracing
        for _ in 0..skeleton.len() {
            if !first {
                w.cur = last_xy(&tp, w.cur);
            }
            let cur = w.cur;
            let (mut best, mut leaf, mut bd): (Option<usize>, bool, f64) = (None, false, 1e300);
            for (i, ch) in skeleton.iter().enumerate() {
                if w.done[i] {
                    continue;
                }
                for p in [ch[0].p, ch[ch.len() - 1].p] {
                    let is_leaf = w.adj_of(p).len() == 1;
                    let d = if first { 0.0 } else { dist(cur, p) };
                    if best.is_none() || (is_leaf && !leaf) || (is_leaf == leaf && d < bd) {
                        best = Some(i);
                        leaf = is_leaf;
                        bd = d;
                    }
                }
            }
            let Some(best) = best else { break };
            let ch = &skeleton[best];
            let (front, back) = (ch[0], ch[ch.len() - 1]);
            let mut st = if w.adj_of(front.p).len() == 1 || !leaf { front.p } else { back.p };
            if !leaf {
                st = if dist(cur, front.p) <= dist(cur, back.p) { front.p } else { back.p };
            }
            let r0 = if key(st) == key(front.p) { front.r } else { back.r };
            // link from where we are: stay down when a straight link at the shallower depth keeps the bit inside the shape
            let z_start = w.z_at(r0);
            let z_link = z_start.max(if tp.moves.is_empty() { -1e9 } else { last_z(&tp).unwrap_or(-1e9) });
            let need = -z_link * tan_half + 1e-4;
            let mut down = !first && dist(cur, st) < 2.0;
            let mut t = 1;
            while t < 8 && down {
                let q = lerp(cur, st, t as f64 / 8.0);
                t += 1;
                if !inside_region(&region, &boxes, q) {
                    down = false;
                    break;
                }
                let mut dmin: f64 = 1e300;
                for (pp, b) in region.iter().zip(&boxes) {
                    if dmin <= need {
                        break;
                    }
                    if !in_box(b, q, need) {
                        continue; // a far-away outline can't be closer than `need`
                    }
                    for i in 0..pp.len() {
                        if dmin <= need {
                            break;
                        }
                        let (pa, pb) = (pp[i], pp[(i + 1) % pp.len()]);
                        dmin = dmin.min(dist_to_segment(q, pt(pa.x, pa.y), pt(pb.x, pb.y)));
                    }
                }
                if dmin < need {
                    down = false;
                }
            }
            if down {
                if z_link > last_z(&tp).unwrap_or(0.0) {
                    cut_to(&mut tp, cur, Some(z_link));
                }
                cut_to(&mut tp, st, Some(z_link));
                cut_to(&mut tp, st, Some(z_start));
            } else {
                if !first {
                    rapid_to(&mut tp, cur, Some(m.retract_z));
                }
                rapid_to(&mut tp, st, Some(m.retract_z));
                cut_to(&mut tp, st, Some(z_start));
            }
            first = false;
            w.cur = st;
            w.walk(&mut tp, st, false);
        }
        cur = w.cur;
    }
    // floor rings all sit at the flat depth inside this area, so links that stay inside it can stay down
    let floor_area = if capped { offset_region(&region, -(max_depth - start) * tan_half) } else { PathsD::new() };
    let level_paths: Vec<PathsD> = levels.iter().map(|l| l.paths.clone()).collect();
    let mut prev_level: Option<usize> = None;
    for (mut p, lvi) in order_rings(&level_paths) {
        let lv = &levels[lvi];
        // the region we are leaving: the previous ring's level (its floor is at least that deep everywhere inside)
        let prev_region = match prev_level {
            Some(pl) => Some(&levels[pl].paths),
            None if !floor_area.is_empty() => Some(&floor_area),
            None => None,
        };
        prev_level = Some(lvi);
        let hole = !is_positive(&p);
        if is_positive(&p) == hole {
            p.reverse(); // outer CCW, holes CW (climb)
        }
        // start at the point nearest to where we are, to keep links short
        if !tp.moves.is_empty() {
            cur = last_xy(&tp, cur);
        }
        let mut bi = 0;
        if !first {
            let mut bd = 1e300;
            for (j, q) in p.iter().enumerate() {
                let d = dist(cur, pt(q.x, q.y));
                if d < bd {
                    bd = d;
                    bi = j;
                }
            }
        }
        p.rotate_left(bi);
        let s = pt(p[0].x, p[0].y);
        if first {
            rapid_to(&mut tp, s, Some(m.retract_z));
        } else {
            // stay down if the link stays inside the region we're leaving (its final floor is at least this deep)
            let mut safe = prev_region.is_some();
            let mut t = 1;
            while t < 8 && safe {
                let q = lerp(cur, s, t as f64 / 8.0);
                safe = prev_region.unwrap().iter().filter(|pp| inside(q, pp)).count() % 2 == 1;
                t += 1;
            }
            if safe {
                let lz = last_z(&tp).unwrap_or(0.0);
                let link_z = lz.max(lv.z); // shallower of the two depths
                if link_z > lz {
                    cut_to(&mut tp, cur, Some(link_z)); // come up first
                }
                cut_to(&mut tp, s, Some(link_z));
            } else {
                rapid_to(&mut tp, cur, Some(m.retract_z));
                rapid_to(&mut tp, s, Some(m.retract_z));
            }
        }
        cut_to(&mut tp, s, Some(lv.z));
        for q in &p[1..] {
            cut_to(&mut tp, pt(q.x, q.y), Some(lv.z));
        }
        cut_to(&mut tp, s, Some(lv.z));
        cur = s;
        first = false;
    }
    cur = last_xy(&tp, cur);
    rapid_to(&mut tp, cur, Some(m.retract_z));
    if !preclear.moves.is_empty() {
        res.paths.insert(0, preclear);
    }
    res.paths.push(tp);
    if !clearance.moves.is_empty() {
        clearance.tool = op.clear_tool;
        res.paths.push(clearance);
    }
    res
}

/// Flute: cut along each vector's centreline to `depth` in passes, ramping in/out over ramp_in/ramp_out.
pub fn generate_flute(op: &Op, tool: &Tool, contours: &[Contour], m: &Material) -> CamResult {
    let mut res = CamResult::default();
    if !depth_checks(op, m, &mut res) {
        return res;
    }
    let stepdown = step_down(op.stepdown, tool);
    let passes = passes_for(op.depth, stepdown);
    for c in contours {
        let pts = flatten(c, TOL);
        if pts.len() < 2 {
            continue;
        }
        let pts = subdivide(&pts, RAMP_SEG);
        let s = lengths(&pts);
        let l = *s.last().unwrap();
        if l < 1e-9 {
            continue;
        }
        let (mut a, mut b) = (clampf(op.ramp_in, 0.0, l), clampf(op.ramp_out, 0.0, l));
        if a + b > l {
            let k = l / (a + b);
            a *= k;
            b *= k;
        }
        let mut tp = Toolpath { name: indexed_name(&op.name, res.paths.len()), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
        rapid_to(&mut tp, pts[0], Some(m.retract_z));
        for p in 0..passes {
            let d = op.depth * (p as f64 + 1.0) / passes as f64;
            let back = p % 2 == 1; // alternate direction on open vectors to avoid a retract
            for k in 0..pts.len() {
                let idx = if back { pts.len() - 1 - k } else { k };
                let mut f: f64 = 1.0;
                if a > 1e-9 {
                    f = f.min(s[idx] / a);
                }
                if b > 1e-9 {
                    f = f.min((l - s[idx]) / b);
                }
                cut_to(&mut tp, pts[idx], Some(-d * clampf(f, 0.0, 1.0)));
            }
        }
        let last = *tp.moves.last().unwrap();
        rapid_to(&mut tp, pt(last.x.unwrap(), last.y.unwrap()), Some(m.retract_z));
        res.paths.push(tp);
    }
    res
}

fn vbit_ok(op: &Op, tool: &Tool, res: &mut CamResult) -> bool {
    if tool.kind == ToolType::VBit && tool.angle > 0.0 && tool.angle < 180.0 {
        return true;
    }
    res.warnings.push(format!("{}: needs a V-bit tool", op.name));
    false
}

/// Chamfer: a V-bit's tip rides each vector (sharp corners stay sharp) at the depth that gives the bevel: side Inside /
/// Outside = the bevel face of width w lies inside / outside the vector (holes flip, as in profile), V depth = w / tan(half
/// angle); On = a centred V-groove of total width w (depth = w/2 / tan). Passes by pass depth below the start depth.
pub fn generate_chamfer(op: &Op, tool: &Tool, contours: &[Contour], m: &Material) -> CamResult {
    let mut res = CamResult::default();
    if !vbit_ok(op, tool, &mut res) {
        return res;
    }
    let tan_half = (tool.angle / 2.0 * PI / 180.0).tan();
    let d = if op.chamfer_width > 0.0 { (if op.side == Side::On { op.chamfer_width / 2.0 } else { op.chamfer_width }) / tan_half } else { op.depth };
    if d <= 0.0 {
        res.warnings.push(format!("{}: chamfer size must be > 0", op.name));
        return res;
    }
    let start = op.start_depth.max(0.0);
    if start + d > m.t + 1e-9 {
        res.warnings.push(format!("{}: depth is deeper than the material", op.name));
    }
    if tool.diameter > 0.0 && d * tan_half > tool.diameter / 2.0 + 1e-9 {
        res.warnings.push(format!("{}: chamfer is wider than the bit's V (use a wider bit)", op.name));
    }
    let stepdown = step_down(op.stepdown, tool);
    let passes = passes_for(d, stepdown);

    let polys: Vec<PathD> = contours.iter().map(to_path).collect();
    for (i, c) in contours.iter().enumerate() {
        let mut poly = polys[i].clone();
        if poly.len() < 2 {
            continue;
        }
        let closed = c.closed && poly.len() > 2;
        if closed {
            // hole = inside an odd number of the op's other closed shapes: its bevel side flips
            let p0 = pt(poly[0].x, poly[0].y);
            let depth = (0..contours.len()).filter(|&j| j != i && contours[j].closed && polys[j].len() > 2 && inside(p0, &polys[j])).count();
            let hole = depth % 2 == 1;
            // climb (CW spindle): the bevel face on the cutter's right. Face inside -> CW, face outside -> CCW.
            let mut ccw = if op.side == Side::On { hole } else { (op.side == Side::Outside) != hole };
            if !op.climb {
                ccw = !ccw;
            }
            if is_positive(&poly) != ccw {
                poly.reverse();
            }
            let mut it = 0;
            for k in 1..poly.len() {
                let (a, b) = (poly[k], poly[it]);
                if a.y < b.y - 1e-9 || ((a.y - b.y).abs() <= 1e-9 && a.x < b.x) {
                    it = k;
                }
            }
            poly.rotate_left(it);
        }
        let mut pts = pts_of(&poly);
        if closed {
            pts.push(pts[0]);
        }
        let mut tp = Toolpath { name: op.name.clone(), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
        rapid_to(&mut tp, pts[0], Some(m.retract_z));
        for k in 0..passes {
            let z = -(start + d * (k as f64 + 1.0) / passes as f64);
            let back = !closed && k % 2 == 1; // open vectors zig-zag instead of retracting
            for j in 0..pts.len() {
                cut_to(&mut tp, if back { pts[pts.len() - 1 - j] } else { pts[j] }, Some(z));
            }
        }
        let end = last_xy(&tp, pts[0]);
        rapid_to(&mut tp, end, Some(m.retract_z));
        res.paths.push(tp);
    }
    for (i, p) in res.paths.iter_mut().enumerate().skip(1) {
        p.name = indexed_name(&op.name, i);
    }
    res
}

/// Prism (VCarve "Prism carving", raised): the V-bit's tip rides each outline at depth R/tan(half angle), R = radius of
/// the largest disc that fits inside the shape touching that outline point (the medial-axis radius), also limited by the
/// room outside (neighbouring shapes) and capped at `depth` (max depth). The bit's flank cuts a facet from the outline up
/// to the shape's centre line, which stays at the surface: a bevelled, raised-looking shape with an equal V groove
/// outside; where the cap limits the depth the top stays flat. V-carve is the inverse (a recess, deepest on the centre
/// line); no V-carve setting gives a prism. Pass depth layers.
pub fn generate_prism(op: &Op, tool: &Tool, contours: &[Contour], m: &Material) -> CamResult {
    const SEG: f64 = 0.02; // outline sample spacing: depth follows the local width smoothly
    let mut res = CamResult::default();
    if !vbit_ok(op, tool, &mut res) {
        return res;
    }
    let tan_half = (tool.angle / 2.0 * PI / 180.0).tan();
    if op.depth <= 0.0 {
        res.warnings.push(format!("{}: max depth must be > 0", op.name));
        return res;
    }
    if op.depth > m.t + 1e-9 {
        res.warnings.push(format!("{}: depth is deeper than the material", op.name));
    }
    let reach_max = op.depth.min(m.t) * tan_half;

    let mut polys = PathsD::new();
    for c in contours {
        if !c.closed {
            res.warnings.push(format!("{}: open shapes can't be prism carved, skipped", op.name));
            continue;
        }
        let p = to_path(c);
        if p.len() >= 3 {
            polys.push(p);
        }
    }
    if polys.is_empty() {
        return res;
    }
    let region = union_subjects_d(&polys, FillRule::EvenOdd, PREC); // outers CCW, holes CW: region on the left

    // (a, b, box x0, y0, x1, y1)
    let mut segs: Vec<(Pt, Pt, [f64; 4])> = Vec::new();
    for p in &region {
        for i in 0..p.len() {
            let (a, b) = (pt(p[i].x, p[i].y), pt(p[(i + 1) % p.len()].x, p[(i + 1) % p.len()].y));
            segs.push((a, b, [a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y)]));
        }
    }
    // Largest t such that a disc of radius t touching q, centred along dir, fits between the outlines (bisection: the
    // distance to the outline minus t never grows with t). The small relative slack keeps flattened curves smooth.
    // ponytail: the disc is checked along the normal only; a cone this deep could still nick an odd neighbour sideways.
    let reach = |near: &[usize], q: Pt, dir: Pt| -> f64 {
        let fits = |t: f64| {
            let c = q + dir * t;
            let mut dm = 1e300f64;
            for &s in near {
                dm = dm.min(dist_to_segment(c, segs[s].0, segs[s].1));
            }
            dm >= t * (1.0 - 1e-3) - 1e-9
        };
        if fits(reach_max) {
            return reach_max;
        }
        let (mut lo, mut hi) = (0.0, reach_max);
        for _ in 0..30 {
            let mid = (lo + hi) / 2.0;
            if fits(mid) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    };
    let left_n = |a: Pt, b: Pt| {
        let l = dist(a, b);
        if l > 0.0 {
            pt(-(b.y - a.y) / l, (b.x - a.x) / l)
        } else {
            Pt::default()
        }
    };
    let stepdown = step_down(op.stepdown, tool);
    let mut deepest: f64 = 0.0;
    let mut near: Vec<usize> = Vec::new();
    for ring in &region {
        let mut lp = pts_of(ring);
        lp.push(lp[0]);
        let mut lp = subdivide(&lp, SEG);
        lp.pop(); // closed: last == first
        let n = lp.len();
        if n < 3 {
            continue;
        }
        let mut zs = vec![0.0; n];
        let mut ring_deep: f64 = 0.0;
        for i in 0..n {
            let q = lp[i];
            let mut nn = left_n(lp[(i + n - 1) % n], q) + left_n(q, lp[(i + 1) % n]); // inward: bisector at corners
            let l = nn.x.hypot(nn.y);
            nn = if l > 1e-9 { nn * (1.0 / l) } else { left_n(q, lp[(i + 1) % n]) };
            near.clear();
            let pad = 2.0 * reach_max;
            for (k, s) in segs.iter().enumerate() {
                let b = s.2;
                if q.x >= b[0] - pad && q.x <= b[2] + pad && q.y >= b[1] - pad && q.y <= b[3] + pad {
                    near.push(k);
                }
            }
            let r = reach(&near, q, nn).min(reach(&near, q, nn * -1.0));
            zs[i] = if r < 1e-6 { 0.0 } else { -r / tan_half }; // convex corners: exactly at the surface
            ring_deep = ring_deep.max(-zs[i]);
        }
        deepest = deepest.max(ring_deep);
        if ring_deep < 1e-6 {
            continue;
        }
        // start at the deepest point (a convex corner sits at Z0)
        let mut s0 = 0;
        for i in 1..n {
            if zs[i] < zs[s0] {
                s0 = i;
            }
        }
        lp.rotate_left(s0);
        zs.rotate_left(s0);
        let passes = passes_for(ring_deep, stepdown);
        let mut tp = Toolpath { name: op.name.clone(), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
        rapid_to(&mut tp, lp[0], Some(m.retract_z));
        for k in 0..passes {
            let floor_z = if k + 1 == passes { -1e300 } else { -stepdown * (k as f64 + 1.0) };
            for i in 0..=n {
                cut_to(&mut tp, lp[i % n], Some(zs[i % n].max(floor_z)));
            }
        }
        rapid_to(&mut tp, lp[0], Some(m.retract_z));
        res.paths.push(tp);
    }
    if res.paths.is_empty() {
        res.warnings.push(format!("{}: nothing to carve", op.name));
        return res;
    }
    let cone_depth = tool.diameter / 2.0 / tan_half;
    if tool.diameter > 0.0 && deepest > cone_depth + 0.005 {
        res.warnings.push(format!(
            "{}: bevel is {:.3} in deep but the bit's V is only {:.3} in deep; the facets stop short of the center (use a wider bit or a smaller max depth)",
            op.name, deepest, cone_depth
        ));
    }
    for (i, p) in res.paths.iter_mut().enumerate().skip(1) {
        p.name = indexed_name(&op.name, i);
    }
    res
}

/// Inlay: female = v-carve of the design (flat depth), male = v-carve of the inverted design (a margin rectangle minus
/// the shapes) starting at the glue gap depth, mirrored so it fits when flipped. Paths named "... [female]" / "... [male]".
pub fn generate_inlay(op: &Op, tool: &Tool, contours: &[Contour], m: &Material, clear_tool: Option<&Tool>) -> CamResult {
    let mut res = CamResult::default();
    if op.flat_depth <= 0.0 {
        res.warnings.push(format!("{}: inlay needs a flat depth (pocket depth of the female)", op.name));
        return res;
    }
    if op.glue_gap <= 0.0 || op.glue_gap >= op.flat_depth {
        res.warnings.push(format!("{}: glue gap must be between 0 and the flat depth", op.name));
        return res;
    }
    // female: the design itself
    let f = Op { kind: OpType::VCarve, start_depth: 0.0, name: format!("{} [female]", op.name), ..op.clone() };
    let female = generate_vcarve(&f, tool, contours, m, clear_tool);
    res.warnings.extend(female.warnings);
    res.paths.extend(female.paths);
    // male: margin rectangle around the design minus the design, mirrored left-right (it is flipped over to fit)
    let mut b = Rect::default();
    for c in contours {
        b.add_rect(&bounds(c));
    }
    if b.is_empty() {
        return res;
    }
    let mg = op.inlay_margin.max(0.0);
    let mut inv = vec![make_rect(b.x0 - mg, b.y0 - mg, b.x1 + mg, b.y1 + mg)];
    inv.extend(contours.iter().filter(|c| c.closed).cloned());
    let cx = (b.x0 + b.x1) / 2.0;
    let mirror = Affine::translate(cx, 0.0) * Affine::scale(-1.0, 1.0) * Affine::translate(-cx, 0.0);
    let inv: Vec<Contour> = inv.iter().map(|c| transformed(c, &mirror)).collect();
    // the male's floor sits at the same depth: plug height = flat_depth - glue_gap
    let mo = Op { kind: OpType::VCarve, name: format!("{} [male]", op.name), start_depth: op.glue_gap, flat_depth: op.flat_depth, ..op.clone() };
    let male = generate_vcarve(&mo, tool, &inv, m, clear_tool);
    res.warnings.extend(male.warnings);
    res.paths.extend(male.paths);
    if clear_tool.is_none() {
        res.warnings.push(format!("{}: pick a clearance end mill so the male blank is cleared to the glue gap", op.name));
    }
    res
}

/// Thread mill: the bit circles the hole once per `pitch`, rising from the bottom to the top (climb, CCW), entering
/// and leaving on a half-circle so the thread flank has no dwell mark. Hole size = the thread's major diameter
/// (from the shape's bounds); `op.allowance` leaves material for a second, finishing pass.
fn thread_mill(tp: &mut Toolpath, ctr: Pt, r: f64, op: &Op, m: &Material) {
    const SEGS: i32 = 36;
    let pitch = op.thread_pitch.max(0.005); // a 1e-8 pitch overflowed turns × SEGS
    let turns = ((op.depth / pitch).ceil().max(1.0) as i32).min(5_000);
    let z_bot = -op.depth;
    let z_top = z_bot + turns as f64 * pitch;
    let on = |a: f64| pt(ctr.x + r * a.cos(), ctr.y + r * a.sin());
    // half circle of diameter r from the centre to the helix start (angle 0), arriving along +y like the helix
    let half = |tp: &mut Toolpath, a0: f64, z: f64| {
        let c = pt(ctr.x + r / 2.0, ctr.y);
        for k in 1..=18 {
            let a = a0 + PI * k as f64 / 18.0;
            cut_to(tp, pt(c.x + r / 2.0 * a.cos(), c.y + r / 2.0 * a.sin()), Some(z));
        }
    };
    rapid_to(tp, ctr, Some(m.retract_z));
    cut_to(tp, ctr, Some(z_bot));
    half(tp, PI, z_bot); // centre -> (r, 0) via below
    for k in 1..=turns * SEGS {
        let a = 2.0 * PI * k as f64 / SEGS as f64;
        cut_to(tp, on(a), Some(z_bot + pitch * k as f64 / SEGS as f64));
    }
    half(tp, 0.0, z_top); // (r, 0) -> centre via above
    rapid_to(tp, ctr, Some(m.retract_z));
}

/// Bore: helical descent around the hole (diameter from the shape's bounds), then a flat finishing circle.
/// With `op.thread_pitch` > 0 it is a thread mill instead (see `thread_mill`).
pub fn generate_bore(op: &Op, tool: &Tool, contours: &[Contour], m: &Material) -> CamResult {
    let mut res = CamResult::default();
    if !depth_checks(op, m, &mut res) {
        return res;
    }
    let pitch = step_down(op.stepdown, tool); // depth per revolution
    for c in contours {
        let b = bounds(c);
        if b.is_empty() {
            continue;
        }
        let ctr = pt((b.x0 + b.x1) / 2.0, (b.y0 + b.y1) / 2.0);
        let hole = b.w().min(b.h());
        let r = hole / 2.0 - tool.diameter / 2.0 - op.allowance;
        let mut tp = Toolpath { name: indexed_name(&op.name, res.paths.len()), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
        if r <= 1e-6 {
            // hole no bigger than the bit: straight (peck) drill instead
            res.warnings.push(format!("{}: hole is not larger than the bit, drilled straight", op.name));
            peck_drill(&mut tp, ctr, op, m);
            res.paths.push(tp);
            continue;
        }
        if op.thread_pitch > 0.0 {
            thread_mill(&mut tp, ctr, r, op, m);
            res.paths.push(tp);
            continue;
        }
        // helix: segments every 10 degrees, climb (CCW) for an inside cut with a CW spindle
        const SEGS: i32 = 36;
        let turns = op.depth / pitch;
        let total = ((turns * SEGS as f64).ceil() as i32).max(1);
        let at = |a: f64| pt(ctr.x + r * a.cos(), ctr.y + r * a.sin());
        let st = at(-PI / 2.0); // start at the bottom of the circle like the profile cut
        rapid_to(&mut tp, st, Some(m.retract_z));
        cut_to(&mut tp, st, Some(0.0));
        for k in 1..=total {
            let a = -PI / 2.0 + 2.0 * PI * k as f64 / SEGS as f64;
            let z = -op.depth.min(op.depth * k as f64 / total as f64);
            cut_to(&mut tp, at(a), Some(z));
        }
        // flat finishing circle at full depth
        let a0 = -PI / 2.0 + 2.0 * PI * total as f64 / SEGS as f64;
        for k in 1..=SEGS {
            cut_to(&mut tp, at(a0 + 2.0 * PI * k as f64 / SEGS as f64), Some(-op.depth));
        }
        rapid_to(&mut tp, at(a0), Some(m.retract_z));
        res.paths.push(tp);
    }
    res
}

/// VCarve "Texture": rows of short strokes that scoop down to the depth and back up, staggered and randomised
/// (length and depth by `vary`, fixed seed so the G-code is repeatable), clipped to the closed shapes.
pub fn generate_texture(op: &Op, tool: &Tool, contours: &[Contour], m: &Material) -> CamResult {
    const HOP: f64 = 0.04; // above the surface between strokes of a row
    const STEP: f64 = 0.02; // stroke sample spacing
    let mut res = CamResult::default();
    if op.depth <= 0.0 {
        res.warnings.push(format!("{}: depth must be > 0", op.name));
        return res;
    }
    let polys: PathsD = contours.iter().filter(|c| c.closed).map(to_path).filter(|p| p.len() >= 3).collect();
    if polys.len() < contours.len() {
        res.warnings.push(format!("{}: open shapes can't hold a texture, skipped", op.name));
    }
    if polys.is_empty() {
        return res;
    }
    let region = union_subjects_d(&polys, FillRule::EvenOdd, PREC);
    let boxes = region_boxes(&region);
    let spacing = (tool.diameter * op.stepover).max(0.01);
    let len = op.ramp_length.max(0.05);
    let vary = op.vary.clamp(0.0, 1.0);
    let (sa, ca) = (op.raster_angle as f64).to_radians().sin_cos();
    let to_xy = |u: f64, v: f64| pt(u * ca - v * sa, u * sa + v * ca);
    let (mut u0, mut u1, mut v0, mut v1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
    for p in region.iter().flatten() {
        let (u, v) = (p.x * ca + p.y * sa, -p.x * sa + p.y * ca);
        (u0, u1, v0, v1) = (u0.min(u), u1.max(u), v0.min(v), v1.max(v));
    }
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut tp = Toolpath { name: op.name.clone(), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
    let mut row = 0;
    let mut v = v0 + spacing / 2.0;
    while v < v1 {
        // the strokes of this row as point runs (inside the shapes only), then cut, every other row backwards
        let mut strokes: Vec<Vec<(Pt, f64)>> = Vec::new();
        let mut u = u0 - rnd() * len;
        while u < u1 {
            let l = len * (1.0 - vary * 0.5 * rnd());
            let d = (op.depth * (1.0 - vary * 0.6 * rnd())).min(m.t);
            let n = ((l / STEP).ceil() as usize).max(4);
            let mut run: Vec<(Pt, f64)> = Vec::new();
            for k in 0..=n {
                let t = k as f64 / n as f64;
                let q = to_xy(u + t * l, v);
                if inside_region(&region, &boxes, q) {
                    run.push((q, -d * (t * PI).sin()));
                } else if !run.is_empty() {
                    strokes.push(std::mem::take(&mut run));
                }
            }
            if run.len() > 1 {
                strokes.push(run);
            }
            u += l + len * (0.1 + 0.2 * rnd()) * (1.0 + vary);
        }
        if row % 2 == 1 {
            strokes.reverse();
            strokes.iter_mut().for_each(|s| s.reverse());
        }
        for (i, s) in strokes.iter().enumerate() {
            rapid_to(&mut tp, s[0].0, Some(if i == 0 { m.retract_z } else { HOP }));
            for &(q, z) in s {
                cut_to(&mut tp, q, Some(z));
            }
            rapid_to(&mut tp, s[s.len() - 1].0, Some(HOP));
        }
        if let Some(s) = strokes.last() {
            rapid_to(&mut tp, s[s.len() - 1].0, Some(m.retract_z));
        }
        v += spacing;
        row += 1;
    }
    if tp.moves.is_empty() {
        res.warnings.push(format!("{}: the shapes are too small for this texture", op.name));
    } else {
        res.paths.push(tp);
    }
    res
}

/// VCarve "Photo V-Carve": rows of V-grooves across the closed shapes, each point as deep as the picture is dark
/// there (light parts stay uncut, the bit lifts over them). Rows sit 2·depth·tan(half angle) apart, so full black
/// grooves just meet. The picture is fitted, centred, into the shapes' bounds.
pub fn generate_photo(op: &Op, tool: &Tool, contours: &[Contour], m: &Material) -> CamResult {
    const HOP: f64 = 0.04;
    const MIN_DEPTH: f64 = 0.004; // lighter than this: no groove
    let mut res = CamResult::default();
    if !vbit_ok(op, tool, &mut res) {
        return res;
    }
    if op.depth <= 0.0 {
        res.warnings.push(format!("{}: depth must be > 0", op.name));
        return res;
    }
    let Some(img) = crate::photo::Gray::from_op(op.photo_w, op.photo_h, &op.photo) else {
        res.warnings.push(format!("{}: pick a picture for the photo carving", op.name));
        return res;
    };
    let polys: PathsD = contours.iter().filter(|c| c.closed).map(to_path).filter(|p| p.len() >= 3).collect();
    if polys.is_empty() {
        res.warnings.push(format!("{}: select a closed shape (a rectangle) to hold the picture", op.name));
        return res;
    }
    let region = union_subjects_d(&polys, FillRule::EvenOdd, PREC);
    let boxes = region_boxes(&region);
    let mut b = Rect::default();
    boxes.iter().for_each(|r| {
        b.add(pt(r.x0, r.y0));
        b.add(pt(r.x1, r.y1));
    });
    // picture fitted into the bounds, centred
    let aspect = img.w as f64 / img.h as f64;
    let (iw, ih) = if b.w() / b.h() > aspect { (b.h() * aspect, b.h()) } else { (b.w(), b.w() / aspect) };
    let (ix, iy) = (b.x0 + (b.w() - iw) / 2.0, b.y0 + (b.h() - ih) / 2.0);
    let depth = op.depth.min(m.t);
    let (lo, hi) = img.levels();
    let tan_half = (tool.angle / 2.0).to_radians().tan();
    let spacing = (2.0 * depth * tan_half).max(0.01);
    let step = (spacing / 2.0).min(0.02);
    // photo: one set of rows, depth from the tone. Sketch (VCarve "Sketch Carving"): cross-hatching at one shallow
    // depth, lines three widths apart; each darker tone adds a layer at another angle (light = bare wood)
    let base = op.raster_angle as f64;
    let layers: Vec<(f64, Option<f64>)> = if op.sketch { vec![(base + 45.0, Some(0.2)), (base - 45.0, Some(0.42)), (base, Some(0.64)), (base + 90.0, Some(0.84))] } else { vec![(base, None)] };
    let spacing = if op.sketch { spacing * 3.0 } else { spacing };
    let mut tp = Toolpath { name: op.name.clone(), tool: -1, feed_xy: tool.feed_xy, feed_z: tool.feed_z, moves: Vec::new(), comp: 0 };
    for (angle, level) in layers {
        let (sa, ca) = angle.to_radians().sin_cos();
        let to_xy = |u: f64, v: f64| pt(u * ca - v * sa, u * sa + v * ca);
        let (mut u0, mut u1, mut v0, mut v1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
        for p in region.iter().flatten() {
            let (u, v) = (p.x * ca + p.y * sa, -p.x * sa + p.y * ca);
            (u0, u1, v0, v1) = (u0.min(u), u1.max(u), v0.min(v), v1.max(v));
        }
        let mut row = 0;
        let mut v = v0 + spacing / 2.0;
        while v < v1 {
            let mut runs: Vec<Vec<(Pt, f64)>> = Vec::new();
            let mut run: Vec<(Pt, f64)> = Vec::new();
            let n = ((u1 - u0) / step).ceil() as usize;
            for k in 0..=n {
                let q = to_xy(u0 + k as f64 * step, v);
                let (fu, fv) = ((q.x - ix) / iw, (q.y - iy) / ih);
                let mut d = 0.0;
                if (0.0..=1.0).contains(&fu) && (0.0..=1.0).contains(&fv) && inside_region(&region, &boxes, q) {
                    let dark = ((img.dark(fu, fv) - lo) / (hi - lo)).clamp(0.0, 1.0);
                    let tone = photo_tone(op, if op.photo_invert { 1.0 - dark } else { dark });
                    d = match level {
                        None => depth * tone,
                        Some(l) if tone > l => depth,
                        _ => 0.0,
                    };
                }
                if d >= MIN_DEPTH {
                    run.push((q, -d));
                } else if !run.is_empty() {
                    runs.push(std::mem::take(&mut run));
                }
            }
            if !run.is_empty() {
                runs.push(run);
            }
            if row % 2 == 1 {
                runs.reverse();
                runs.iter_mut().for_each(|r| r.reverse());
            }
            for (i, r) in runs.iter().enumerate() {
                rapid_to(&mut tp, r[0].0, Some(if i == 0 { m.retract_z } else { HOP }));
                for &(q, z) in r {
                    cut_to(&mut tp, q, Some(z));
                }
                rapid_to(&mut tp, r[r.len() - 1].0, Some(HOP));
            }
            if let Some(r) = runs.last() {
                rapid_to(&mut tp, r[r.len() - 1].0, Some(m.retract_z));
            }
            v += spacing;
            row += 1;
        }
    }
    if tp.moves.is_empty() {
        res.warnings.push(format!("{}: the picture is too light to carve at this depth", op.name));
    } else {
        res.paths.push(tp);
    }
    res
}

/// Dispatch on op.kind (not Relief: see relief.rs), then shortest travel order, the safe-rapid net and naming.
/// Automatic corner relief (`Op::corner_relief`): the shapes of a profile / pocket with a dogbone or T-bone, sized to
/// the bit, at every corner the bit runs into. A shape inside an odd number of the others is cut from the other side
/// (a hole in a part, an island in a pocket), as the toolpaths themselves decide it.
fn relieved(op: &Op, tool: &Tool, contours: &[Contour]) -> Vec<Contour> {
    let polys: Vec<PathD> = contours.iter().map(to_path).collect();
    let cut_inside = op.kind == OpType::Pocket || op.side == Side::Inside;
    let r = tool.diameter / 2.0 + 0.0005; // a hair over the bit radius, so the bit fits the lobe
    contours
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if !c.closed || polys[i].is_empty() {
                return c.clone();
            }
            let p0 = pt(polys[i][0].x, polys[i][0].y);
            let depth = (0..contours.len()).filter(|&j| j != i && contours[j].closed && polys[j].len() > 2 && inside(p0, &polys[j])).count();
            crate::vecops::dogbone(c, r, cut_inside != (depth % 2 == 1), op.corner_relief == 2)
        })
        .collect()
}

pub fn generate(op: &Op, tool: &Tool, contours: &[Contour], m: &Material, clear_tool: Option<&Tool>) -> CamResult {
    let eased;
    let flat_bit = !matches!(tool.kind, ToolType::VBit);
    let relief = op.corner_relief > 0 && flat_bit && match op.kind {
        OpType::Pocket => op.rounding <= 0.0 && !op.turn,
        OpType::Profile => op.side != Side::On && !op.keyhole && op.drag_knife <= 0.0,
        _ => false,
    };
    let contours = if relief {
        eased = relieved(op, tool, contours);
        &eased[..]
    } else {
        contours
    };
    let mut r = match op.kind {
        OpType::Profile if tool.kind == ToolType::Plasma => crate::plasma::generate_cut(op, tool, contours, m),
        _ if tool.kind == ToolType::Plasma => CamResult { paths: Vec::new(), warnings: vec![format!("{}: a plasma torch only cuts Profile toolpaths", op.name)] },
        OpType::Pocket if op.turn => crate::turning::generate_turning(op, tool, contours, m),
        OpType::Pocket if op.rounding > 0.0 => generate_rounding(op, tool, contours, m),
        OpType::Pocket => generate_pocket_two(op, tool, contours, m, clear_tool),
        OpType::Drill => generate_drill(op, tool, contours, m),
        OpType::VCarve => generate_vcarve(op, tool, contours, m, clear_tool),
        OpType::Bore => generate_bore(op, tool, contours, m),
        OpType::Inlay => generate_inlay(op, tool, contours, m, clear_tool),
        OpType::Flute if op.section > 0 => match contours.split_last() {
            Some((section, rails)) => generate_moulding(op, tool, rails, section, m, clear_tool),
            None => CamResult::default(),
        },
        OpType::Flute => generate_flute(op, tool, contours, m),
        OpType::Chamfer => generate_chamfer(op, tool, contours, m),
        OpType::Prism => generate_prism(op, tool, contours, m),
        OpType::Texture => generate_texture(op, tool, contours, m),
        OpType::Photo => generate_photo(op, tool, contours, m),
        OpType::Profile if op.keyhole => generate_keyhole(op, tool, contours, m),
        OpType::Profile if op.drag_knife > 0.0 => generate_drag_knife(op, tool, contours, m),
        _ => generate_profile(op, tool, contours, m),
    };
    for tp in &mut r.paths {
        if !op.keep_order {
            optimize_order(tp, Pt::default()); // shortest rapid travel between shapes; depth passes keep their order
        }
        enforce_safe_rapids(tp, m.retract_z);
    }
    // the onion skin lap frees the parts: it stays after everything else of this toolpath
    let skin = r.paths.last().is_some_and(|p| p.name == format!("{} (skin)", op.name)).then(|| r.paths.pop()).flatten();
    if !op.keep_order {
        order_toolpaths(&mut r.paths, Pt::default(), op.kind == OpType::Profile); // one path per shape (profiles): visit them in a short tour too
    }
    r.paths.extend(skin);
    // ponytail: like the C++ engine, "[clearance]" / "[female]" suffixes count as indexed names and get renumbered
    let prefix = format!("{} [", op.name);
    let mut n = 0;
    for tp in &mut r.paths {
        if tp.name == op.name || tp.name.starts_with(&prefix) {
            tp.name = indexed_name(&op.name, n);
            n += 1;
        }
    }
    if op.stepdown > 0.0 && op.stepdown < MIN_PASS {
        r.warnings.push(format!("{}: a pass depth this thin can't be cut, {MIN_PASS} in is used. {REPORT}", op.name));
    }
    r
}

/// Array copies (`Op::array_*`): the op's toolpaths again for every other cell of the rows × columns grid, row by
/// row going back and forth so the bit never crosses the whole grid between copies. Modal X / Y are written out on
/// the copies (a copy must not inherit the last copy's position).
pub fn array_copies(op: &Op, paths: &mut Vec<Toolpath>) {
    let (rows, cols) = (op.array_rows.clamp(1, 500), op.array_cols.clamp(1, 500));
    if rows * cols <= 1 || paths.is_empty() {
        return;
    }
    let one: Vec<Toolpath> = paths.iter().map(|tp| {
        let mut tp = tp.clone();
        let (mut x, mut y) = (None, None);
        for m in &mut tp.moves {
            x = m.x.or(x);
            y = m.y.or(y);
            if m.x.is_some() || m.y.is_some() {
                (m.x, m.y) = (x, y);
            }
        }
        tp
    }).collect();
    for r in 0..rows {
        for k in 0..cols {
            let c = if r % 2 == 0 { k } else { cols - 1 - k };
            if r == 0 && c == 0 {
                continue;
            }
            let (dx, dy) = (c as f64 * op.array_dx, r as f64 * op.array_dy);
            for tp in &one {
                let mut tp = tp.clone();
                for m in &mut tp.moves {
                    m.x = m.x.map(|v| v + dx);
                    m.y = m.y.map(|v| v + dy);
                }
                paths.push(tp);
            }
        }
    }
}

/// Document → file coordinates: add to every move so the file is relative to the board's origin corner and Z zero.
pub fn origin_shift(m: &Material) -> (f64, f64, f64) {
    const OX: [f64; 5] = [0.0, 1.0, 0.0, 1.0, 0.5];
    const OY: [f64; 5] = [0.0, 0.0, 1.0, 1.0, 0.5];
    let org = m.origin.clamp(0, 4) as usize;
    (-m.w * OX[org], -m.h * OY[org], if m.z_bottom { m.t } else { 0.0 })
}

/// One Job per tool (single-tool post: one file per tool), in order of first use. Names: "01_<tool>".
pub fn build_jobs(ops: &[Op], tools: &[Tool], generated: &[Vec<Toolpath>], m: &Material, timestamp: &str) -> Vec<Job> {
    let mut jobs: Vec<Job> = Vec::new();
    let mut job_tool: Vec<i32> = Vec::new();
    let mut job_last_op: Vec<Option<usize>> = Vec::new();
    let mat = format!("{:.3}\" x {:.3}\" x {:.3}\"", m.w, m.h, m.t);
    let (dx, dy, dz) = origin_shift(m);
    for (i, op) in ops.iter().enumerate() {
        let Some(gen) = generated.get(i) else { continue };
        for tp in gen {
            let tool_idx = if tp.tool >= 0 { tp.tool } else { op.tool };
            if tool_idx < 0 || tool_idx as usize >= tools.len() {
                continue;
            }
            let ji = match job_tool.iter().position(|&t| t == tool_idx) {
                Some(ji) => ji,
                None => {
                    let t = &tools[tool_idx as usize];
                    let mut safe = String::new();
                    for ch in t.name.chars() {
                        let c = if ch.is_ascii_alphanumeric() { ch } else { '_' };
                        if c != '_' || (!safe.is_empty() && !safe.ends_with('_')) {
                            safe.push(c);
                        }
                    }
                    while safe.ends_with('_') {
                        safe.pop();
                    }
                    jobs.push(Job {
                        filename: format!("{:02}_{}", jobs.len() + 1, safe),
                        timestamp: timestamp.into(),
                        material: mat.clone(),
                        tool: t.name.clone(),
                        rpm: t.rpm,
                        slot: t.slot,
                        plasma: (t.kind == ToolType::Plasma).then_some([t.pierce_height, t.pierce_delay, t.cut_height]),
                        kerf: t.diameter,
                        ..Default::default()
                    });
                    job_tool.push(tool_idx);
                    job_last_op.push(None);
                    jobs.len() - 1
                }
            };
            // XY origin and Z zero: shift every move so the file is relative to the chosen corner and touch-off
            let mut shifted = tp.clone();
            for mv in &mut shifted.moves {
                mv.x = mv.x.map(|v| v + dx);
                mv.y = mv.y.map(|v| v + dy);
                mv.z = mv.z.map(|v| v + dz);
            }
            // one toolpath block per op and bit, like VCarve: the per-shape paths of an op ("Drill [1]"...) join the block before
            let job = &mut jobs[ji];
            let fit = fit_arcs(&shifted, DEFAULT_TOL, DEFAULT_MAX_SWEEP);
            let joins = job_last_op[ji] == Some(i) && job.toolpaths.last().is_some_and(|b| b.feed_xy == tp.feed_xy && b.feed_z == tp.feed_z);
            if joins {
                job.toolpaths.last_mut().unwrap().moves.extend(fit.moves);
            } else {
                job.toolpaths.push(fit);
                let nm = &mut job.toolpaths.last_mut().unwrap().name; // "Drill [2]" -> "Drill" (keeps "[clearance]" and the like)
                let pre = format!("{} [", op.name);
                if nm.starts_with(&pre) && nm.len() > pre.len() + 1 && nm.as_bytes()[pre.len()..nm.len() - 1].iter().all(u8::is_ascii_digit) {
                    *nm = op.name.clone();
                }
            }
            job_last_op[ji] = Some(i);
        }
    }
    for j in &mut jobs {
        j.z_zero = if m.z_bottom { "Table" } else { "Material Surface" }.into();
        j.safe_z = m.safe_z + if m.z_bottom { m.t } else { 0.0 };
        j.board = [m.w, m.h, m.t];
        j.home = m.home;
        j.fixture = m.fixture;
        if m.z_bottom {
            // heights count up from the spoilboard: a thicker board than entered puts rapids into it
            j.notes.push(format!("Z zero = TABLE (spoilboard). This file assumes the board is {:.3} in thick: measure it.", m.t));
        }
        // first approach of each file comes down from safe Z (reference: "G0 X Y" then "G0 Z0.800")
        if let Some(mv) = j.toolpaths.first_mut().map(|t| &mut t.moves).filter(|mv| !mv.is_empty()) {
            let mut xy = mv[0];
            xy.z = None;
            mv[0] = Move::rapid(None, None, Some(m.safe_z + if m.z_bottom { m.t } else { 0.0 }));
            mv.insert(0, xy);
        }
    }
    jobs
}

/// Safety check before export, in board coordinates (Z0 = top, XY0 = bottom-left, before the origin shift): sideways
/// rapids below the surface, cuts into the spoilboard, cutting off the board, zero feeds/RPM, safe Z not above the board.
/// One line per problem; empty = fine. Shown to the user before writing files (export can still go ahead).
pub fn safety_issues(ops: &[Op], tools: &[Tool], generated: &[Vec<Toolpath>], m: &Material) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    if m.safe_z <= 0.0 {
        add("Safe Z is not above the material: rapids would drag the bit across the board.".into());
    }
    if m.retract_z <= 0.0 {
        add("Retract Z is not above the material.".into());
    }
    if m.retract_z > m.safe_z {
        add("Retract Z is above safe Z.".into());
    }
    for (op, gen) in ops.iter().zip(generated) {
        for tp in gen {
            let ti = if tp.tool >= 0 { tp.tool } else { op.tool };
            if ti < 0 || ti as usize >= tools.len() || tp.moves.is_empty() {
                continue;
            }
            let t = &tools[ti as usize];
            let who = format!("{} ({})", tp.name, t.name);
            if tp.feed_xy <= 0.0 || tp.feed_z <= 0.0 {
                add(format!("{who}: feed rate is zero."));
            }
            if t.rpm <= 0 && op.drag_knife <= 0.0 && t.kind != ToolType::Plasma {
                add(format!("{who}: spindle speed is zero."));
            }
            let margin = t.diameter / 2.0 + 0.01;
            let (mut x, mut y, mut z, mut zmin) = (0.0, 0.0, m.safe_z, 0.0_f64);
            let (mut rapid_in, mut off) = (false, false);
            for mv in &tp.moves {
                let (nx, ny, nz) = (mv.x.unwrap_or(x), mv.y.unwrap_or(y), mv.z.unwrap_or(z));
                let sideways = (nx - x).abs() > 1e-9 || (ny - y).abs() > 1e-9;
                if mv.kind == MoveType::Rapid && sideways && z.min(nz) < -1e-6 {
                    rapid_in = true;
                }
                if nz < -1e-6 && (nx < -margin || ny < -margin || nx > m.w + margin || ny > m.h + margin) {
                    off = true;
                }
                zmin = zmin.min(nz);
                (x, y, z) = (nx, ny, nz);
            }
            if rapid_in {
                add(format!("{who}: rapid sideways move inside the material."));
            }
            if off {
                add(format!("{who}: cuts outside the board."));
            }
            // cutting a little into the spoilboard is normal for through cuts; how much is Job Setup's
            if zmin < -(m.t + m.spoil) - 1e-9 {
                add(format!("{who}: cuts {:.3} in into the spoilboard (deepest Z {:.3}, board {:.3} thick).", -zmin - m.t, zmin, m.t));
            }
            // a V-bit's depth is the cone's business; every other bit cuts only as deep as its flutes reach
            if t.kind != ToolType::VBit && t.cut_length > 0.0 && -zmin > t.cut_length + 1e-3 {
                add(format!("{who}: cuts {:.3} in deep but the bit's flutes are only {:.3} in long: the shank would rub (burning, a broken bit). Use a longer bit or a shallower cut.", -zmin, t.cut_length));
            }
            // the holder is wider than the bit: past the stick-out it sits on the board (V-bits too)
            if t.stick_out > 0.0 && -zmin > t.stick_out + 1e-3 {
                add(format!("{who}: cuts {:.3} in deep but the bit sticks out only {:.3} in: the collet / holder would hit the board. Pull the bit out further or cut shallower.", -zmin, t.stick_out));
            }
        }
    }
    out
}

/// Default air-cut raise: deepest possible cut + 1/4 in clearance, at least 1 in.
pub fn air_cut_raise(m: &Material) -> f64 {
    1.0_f64.max(m.t + 0.0625 + 0.25)
}

/// Ghost run (owner 2026-10-22): the air cut with the spindle kept off, so the machine traces every move of the
/// job in the air and anyone can watch what the real file will do. `_GHOST` names; the posts write no spindle-on
/// for a job at 0 RPM.
pub fn make_ghost(jobs: &mut [Job], dz: f64) {
    make_air_cut(jobs, dz);
    for j in jobs {
        j.rpm = 0;
        j.filename = j.filename.replace("_AIRCUT", "_GHOST");
        j.notes.retain(|n| !n.starts_with("AIR CUT TEST"));
        j.notes.insert(0, "GHOST RUN - NOT FOR CUTTING: the spindle stays off, every move runs above the board".into());
    }
}

/// Air-cut test: every Z raised by dz so the whole program runs above the board with the normal Z zero.
/// Files get an _AIRCUT suffix and a header warning.
/// Merged toolpaths: each job's (one bit's) toolpaths, whatever operation made them, go in one shortest tour; the
/// ones that cut down to the board's bottom (cut-outs: parts come loose) follow all the others, in their own tour.
/// Each toolpath keeps its feeds. `t` = board thickness; Z zero on the table puts the bottom at 0, else at -t.
/// ponytail: one thickness for all jobs (the active sheet's): sheets of other thicknesses only decide "cut-out" by it
pub fn merge_jobs(jobs: &mut [Job], t: f64) {
    for j in jobs {
        let bottom = if j.z_zero == "Table" { 0.0 } else { -t };
        let through = |tp: &Toolpath| tp.moves.iter().filter_map(|m| m.z).fold(f64::MAX, f64::min) <= bottom + 0.002;
        let (cutouts, inner): (Vec<Toolpath>, Vec<Toolpath>) = std::mem::take(&mut j.toolpaths).into_iter().partition(|tp| through(tp));
        let mut at = Pt::default();
        for group in [inner, cutouts] {
            let ends = |tp: &Toolpath, first: bool| {
                let ms: Vec<_> = tp.moves.iter().filter(|m| m.x.is_some() && m.y.is_some()).collect();
                ms.get(if first { 0 } else { ms.len().saturating_sub(1) }).map_or(at, |m| pt(m.x.unwrap(), m.y.unwrap()))
            };
            let (starts, stops): (Vec<Pt>, Vec<Pt>) = group.iter().map(|tp| (ends(tp, true), ends(tp, false))).unzip();
            let order = crate::order::order_blocks(&starts, &stops, at);
            let mut group: Vec<Option<Toolpath>> = group.into_iter().map(Some).collect();
            for k in order {
                at = stops[k];
                j.toolpaths.push(group[k].take().unwrap());
            }
        }
    }
}

/// Rotary jobs: the moves are on the unrolled surface (Y = distance round the blank, `diameter` across); here every
/// arc becomes short lines and Y turns into the A axis in degrees (one turn = π·diameter), so the posts write A.
pub fn wrap_jobs(jobs: &mut [Job], diameter: f64) {
    let circ = std::f64::consts::PI * diameter.max(1e-6);
    for j in jobs {
        j.a_axis = true;
        j.notes.push(format!("ROTARY: A axis along X, blank {diameter:.3} in across; A = degrees round it, Y is not used"));
        for tp in &mut j.toolpaths {
            let (mut x, mut y) = (0.0, 0.0);
            let mut turned = 0.0; // whole turns carried over seam moves (rounding), in inches round
            let mut out = Vec::with_capacity(tp.moves.len());
            for m in &tp.moves {
                let parts = if matches!(m.kind, crate::job::MoveType::ArcCw | crate::job::MoveType::ArcCcw) { crate::postdef::linearize(m, pt(x, y), 90.0, false) } else { vec![*m] };
                for p in parts {
                    // a seam move: only Y, straight back once round = the same place on the blank, so A carries on
                    // counting instead of turning back a whole turn
                    if p.kind == crate::job::MoveType::Linear && p.x.is_none() && p.z.is_none() && p.y.is_some_and(|v| (y - v - circ).abs() < 1e-6) {
                        turned += circ;
                        y = p.y.unwrap();
                        continue;
                    }
                    x = p.x.unwrap_or(x);
                    y = p.y.unwrap_or(y);
                    out.push(Move { y: p.y.map(|v| (v + turned) / circ * 360.0), ..p });
                }
            }
            tp.moves = out;
        }
    }
}

/// Home position: each job ends with the bit at its highest Z of the job (the travel height) over `home`, which is
/// measured from the XY zero like every move of the job.
pub fn go_home(jobs: &mut [Job], home: [f64; 2]) {
    for j in jobs {
        let top = j.toolpaths.iter().flat_map(|tp| tp.moves.iter().filter_map(|m| m.z)).fold(f64::MIN, f64::max);
        if let Some(tp) = j.toolpaths.last_mut().filter(|_| top > f64::MIN) {
            tp.moves.push(crate::job::Move::rapid(None, None, Some(top)));
            tp.moves.push(crate::job::Move::rapid(Some(home[0]), Some(home[1]), None));
        }
    }
}

pub fn make_air_cut(jobs: &mut [Job], dz: f64) {
    for j in jobs {
        for tp in &mut j.toolpaths {
            for mv in &mut tp.moves {
                mv.z = mv.z.map(|z| z + dz);
            }
        }
        j.filename += "_AIRCUT";
        j.torch_off = true; // a plasma torch has no "above the board": its test run is with the torch off (plasma::post)
        j.notes.push("AIR CUT TEST - NOT FOR CUTTING".into());
        let zero = if j.z_zero == "Table" { "table (spoilboard)" } else { "material" };
        j.notes.push(format!("Every Z is raised {dz:.3} in. Zero Z on the {zero} as usual: the bit stays above the board."));
    }
}

/// Toolpath tiling (VCarve "Toolpath Tiling"): a board longer than the machine is cut in sections. Tile k covers
/// `tile_len` along X (or Y) starting at k·(tile_len − overlap); each tile becomes its own set of jobs with only the
/// cutting inside it, shifted so the tile starts at zero: slide the board by (tile_len − overlap) between tiles.
/// Where a cut crosses a tile edge the bit lifts there and comes back down at the same spot in the next tile (the
/// overlap makes the two cuts meet). XY zero must be the bottom-left corner. Tiles with no cutting are left out.
/// A toolpath's moves with every arc as short straight moves (the export fits arcs; cutting a move at a tile edge is
/// only right for a straight one, and a piece of an arc has another centre offset).
fn straight(tp: &Toolpath) -> Vec<Move> {
    let (mut x, mut y) = (0.0, 0.0);
    let mut out = Vec::with_capacity(tp.moves.len());
    for m in &tp.moves {
        if matches!(m.kind, MoveType::ArcCw | MoveType::ArcCcw) {
            // pieces that stay within 0.0005 in of the arc, whatever its size
            let step = (2.0 * (1.0 - 0.0005 / m.i.hypot(m.j).max(0.001)).clamp(-1.0, 1.0).acos()).to_degrees();
            out.extend(crate::postdef::linearize_step(m, pt(x, y), 90.0, false, step));
        } else {
            out.push(*m);
        }
        (x, y) = (m.x.unwrap_or(x), m.y.unwrap_or(y));
    }
    out
}

pub fn tile_jobs(jobs: &[Job], along_x: bool, tile_len: f64, overlap: f64, board_len: f64) -> Vec<Job> {
    let stride = tile_len - overlap;
    if stride <= 0.0 || tile_len <= 0.0 || board_len <= tile_len {
        return jobs.to_vec();
    }
    let n = ((board_len - overlap) / stride).ceil().clamp(1.0, 1000.0) as usize; // an overlap just under the tile made millions
    let mut out = Vec::new();
    for k in 0..n {
        let (a, b) = (k as f64 * stride, k as f64 * stride + tile_len);
        for j in jobs {
            // the height this job travels at: its highest Z (works for Z zero on the surface or on the table)
            let lift = j.toolpaths.iter().flat_map(|t| &t.moves).filter_map(|m| m.z).fold(f64::MIN, f64::max);
            let mut tj = Job { toolpaths: Vec::new(), ..j.clone() };
            for tp in &j.toolpaths {
                let mut t = Toolpath { moves: Vec::new(), ..tp.clone() };
                let (mut cur, mut have) = ((0.0, 0.0, lift), false); // where the bit is in the full program
                let mut at: Option<(f64, f64, f64)> = None; // where it is in this tile's program (None: lifted outside)
                for m in &straight(tp) {
                    let to = (m.x.unwrap_or(cur.0), m.y.unwrap_or(cur.1), m.z.unwrap_or(cur.2));
                    let from = if have { cur } else { (to.0, to.1, lift) };
                    (cur, have) = (to, true);
                    let (u0, u1) = if along_x { (from.0, to.0) } else { (from.1, to.1) };
                    // the part of this move inside the tile, as t in 0..1
                    let (t0, t1) = if (u1 - u0).abs() < 1e-12 {
                        if u0 < a - 1e-9 || u0 > b + 1e-9 { continue } else { (0.0, 1.0) }
                    } else {
                        let (ta, tb) = ((a - u0) / (u1 - u0), (b - u0) / (u1 - u0));
                        (ta.min(tb).max(0.0), ta.max(tb).min(1.0))
                    };
                    if t1 - t0 < 1e-12 && !(t0 == 0.0 && t1 == 1.0) {
                        continue;
                    }
                    let lerp3 = |t: f64| (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t, from.2 + (to.2 - from.2) * t);
                    let (e, x) = (lerp3(t0), lerp3(t1));
                    let near = |p: (f64, f64, f64), q: (f64, f64, f64)| (p.0 - q.0).abs() < 1e-9 && (p.1 - q.1).abs() < 1e-9 && (p.2 - q.2).abs() < 1e-9;
                    if !at.is_some_and(|p| near(p, e)) {
                        // come in from above: over the entry point at travel height, then straight down to it
                        if let Some(p) = at {
                            t.moves.push(Move::rapid(Some(p.0), Some(p.1), Some(lift)));
                        }
                        t.moves.push(Move::rapid(Some(e.0), Some(e.1), Some(lift)));
                        if e.2 < lift - 1e-9 {
                            t.moves.push(if m.kind == MoveType::Rapid { Move::rapid(Some(e.0), Some(e.1), Some(e.2)) } else { Move::linear(Some(e.0), Some(e.1), Some(e.2)) });
                        }
                    }
                    if !near(e, x) {
                        t.moves.push(Move { kind: m.kind, x: Some(x.0), y: Some(x.1), z: Some(x.2), ..Default::default() });
                    }
                    at = Some(x);
                    if t1 < 1.0 - 1e-12 {
                        t.moves.push(Move::rapid(Some(x.0), Some(x.1), Some(lift))); // leaving the tile: lift here
                        at = None;
                    }
                }
                if t.moves.iter().any(|m| m.kind != MoveType::Rapid) {
                    if let Some(p) = at.filter(|p| p.2 < lift - 1e-9) {
                        t.moves.push(Move::rapid(Some(p.0), Some(p.1), Some(lift)));
                    }
                    for m in &mut t.moves {
                        if along_x { m.x = m.x.map(|v| v - a) } else { m.y = m.y.map(|v| v - a) }
                    }
                    tj.toolpaths.push(t);
                }
            }
            if !tj.toolpaths.is_empty() {
                tj.filename = format!("{}_Tile{}of{n}", j.filename, k + 1);
                tj.notes.push(format!("TILE {} of {n}: {} {:.3} to {:.3} in of the board, shifted to start at zero", k + 1, if along_x { "X" } else { "Y" }, a, b.min(board_len)));
                out.push(tj);
            }
        }
    }
    out
}

#[cfg(test)]
mod last_pass_tests {
    use super::*;
    use crate::geom::make_polyline;

    /// inbox #279: a line cut on the line gets the passes its pass depth asks for, at full depth from end to end
    #[test]
    fn a_line_is_cut_to_full_depth_from_end_to_end_in_the_passes_asked_for() {
        let line = [make_polyline(&[pt(0.0, 0.0), pt(4.0, 0.0)], false)];
        let bit = Tool { kind: ToolType::VBit, diameter: 0.5, angle: 90.0, stepdown: 0.12, feed_xy: 60.0, feed_z: 20.0, ..Default::default() };
        let m = Material::default();
        // deepest Z reached at each end and in the middle
        let floor = |tp: &Toolpath, x: f64| tp.moves.windows(2).filter(|w| w[1].kind == MoveType::Linear).filter(|w| { let (a, b) = (w[0].x.unwrap(), w[1].x.unwrap()); a.min(b) - 1e-9 <= x && x <= a.max(b) + 1e-9 }).map(|w| { let (a, b) = (w[0].x.unwrap(), w[1].x.unwrap()); let t = if (b - a).abs() < 1e-12 { 1.0 } else { (x - a) / (b - a) }; w[0].z.unwrap() + (w[1].z.unwrap() - w[0].z.unwrap()) * t }).fold(f64::MAX, f64::min);
        for entry in [Entry::Plunge, Entry::Ramp, Entry::Spiral] {
            for (stepdown, passes) in [(0.0, 1), (0.08, 1), (0.04, 2), (0.02, 4), (0.03, 3)] {
                let op = Op { kind: OpType::Profile, name: "L".into(), side: Side::On, depth: 0.08, stepdown, entry, ramp_length: 1.0, tabs: true, tab_height: 0.125, ..Default::default() };
                let res = generate_profile(&op, &bit, &line, &m);
                // tabs taller than the cut can't be made: none, and it says so
                assert!(res.warnings.len() == 1 && res.warnings[0].contains("tabs are taller than the cut") && res.paths.len() == 1, "{:?}", res.warnings);
                let tp = &res.paths[0];
                for x in [0.0, 0.3, 2.0, 3.7, 4.0] {
                    assert!((floor(tp, x) + 0.08).abs() < 1e-9, "{entry:?} pass depth {stepdown}: only {:.4} deep at x = {x}", floor(tp, x));
                }
                assert!(tp.moves.iter().all(|q| q.z.unwrap() > -0.08 - 1e-9), "never deeper than the cut depth");
                if entry != Entry::Ramp {
                    let mut levels: Vec<f64> = tp.moves.iter().filter(|q| q.kind == MoveType::Linear).map(|q| (q.z.unwrap() * 1e6).round() / 1e6).collect();
                    levels.dedup();
                    assert_eq!(levels.len(), passes, "{entry:?} pass depth {stepdown}: {levels:?}");
                    assert!(levels.windows(2).all(|w| (w[0] - w[1] - 0.08 / passes as f64).abs() < 1e-6), "even passes: {levels:?}");
                }
            }
        }
        // an onion skin holds parts: a line has none and is cut right through (it stopped a skin short)
        let op = Op { kind: OpType::Profile, name: "L".into(), side: Side::On, depth: 0.08, stepdown: 0.04, skin: 0.02, ..Default::default() };
        let res = generate_profile(&op, &bit, &line, &m);
        assert!((floor(&res.paths[0], 2.0) + 0.08).abs() < 1e-9, "{}", floor(&res.paths[0], 2.0));
        // a pass depth is cut as typed down to MIN_PASS; thinner is raised to it and says so
        let thin = Op { kind: OpType::Profile, name: "L".into(), side: Side::On, depth: 0.01, stepdown: 0.002, ..Default::default() };
        let res = generate(&thin, &bit, &line, &m, None);
        let levels = res.paths[0].moves.iter().filter(|q| q.kind == MoveType::Linear).map(|q| (q.z.unwrap() * 1e6).round() as i64).collect::<std::collections::BTreeSet<_>>();
        assert!(levels.len() == 5 && res.warnings.is_empty(), "0.002 in passes were raised to 0.005: {levels:?} {:?}", res.warnings);
        let res = generate(&Op { stepdown: 0.0001, ..thin }, &bit, &line, &m, None);
        assert!(res.warnings.iter().any(|w| w.contains("pass depth this thin")), "{:?}", res.warnings);
        // a separate last pass is a sideways allowance: on the line it is left out, and the cut says so once
        let two = [line[0].clone(), make_polyline(&[pt(0.0, 1.0), pt(4.0, 1.0)], false)];
        let op = Op { kind: OpType::Profile, name: "L".into(), side: Side::On, depth: 0.08, stepdown: 0.04, allowance: 0.012, ..Default::default() };
        let res = generate_profile(&op, &bit, &two, &m);
        assert_eq!(res.warnings.iter().filter(|w| w.contains("separate last pass is left out")).count(), 1, "{:?}", res.warnings);
        assert_eq!(res.paths.len(), 2);
    }

    #[test]
    fn a_v_bit_pocket_is_an_engraving_fill_sized_by_the_cut_width() {
        // 90 degree V-bit 0.02 in deep cuts 0.04 in wide: walls 0.02 in, lines 40 % of 0.04 apart
        let sq = [make_polyline(&[pt(0.0, 0.0), pt(1.0, 0.0), pt(1.0, 1.0), pt(0.0, 1.0)], true)];
        let vbit = Tool { kind: ToolType::VBit, diameter: 0.5, angle: 90.0, stepdown: 0.25, feed_xy: 60.0, feed_z: 20.0, ..Default::default() };
        let m = Material::default();
        for raster in [false, true] {
            let op = Op { kind: OpType::Pocket, name: "E".into(), depth: 0.02, stepover: 0.4, climb: true, raster, ..Default::default() };
            let res = generate_pocket(&op, &vbit, &sq, &m);
            assert!(res.warnings.is_empty() && res.paths.len() == 1, "{:?}", res.warnings);
            let cuts: Vec<_> = res.paths[0].moves.iter().filter(|q| q.kind == MoveType::Linear && q.z.unwrap() < 0.0).collect();
            let (lo, hi) = cuts.iter().fold((1e9_f64, -1e9_f64), |(a, b), q| (a.min(q.x.unwrap()), b.max(q.x.unwrap())));
            assert!((lo - 0.02).abs() < 0.002 && (hi - 0.98).abs() < 0.002, "raster {raster}: cuts span x {lo:.3}..{hi:.3}");
            assert!(cuts.iter().all(|q| (q.z.unwrap() + 0.02).abs() < 1e-9));
            // dense enough to fill: far more cutting than the perimeter alone
            let len: f64 = res.paths[0].moves.windows(2).filter(|w| w[1].kind == MoveType::Linear && w[1].z.unwrap() < 0.0 && w[0].z.unwrap() < 0.0).map(|w| (w[1].x.unwrap() - w[0].x.unwrap()).hypot(w[1].y.unwrap() - w[0].y.unwrap())).sum();
            assert!(len > 40.0, "raster {raster}: {len:.1} in of lines");
        }
    }

    #[test]
    fn two_bit_pocket_clears_everything_and_the_small_bit_only_does_the_rest() {
        // 4 x 3 pocket, 1/2 in bit to clear, 1/8 in bit for the corners
        let shapes = [make_polyline(&[pt(0.0, 0.0), pt(4.0, 0.0), pt(4.0, 3.0), pt(0.0, 3.0)], true)];
        let small = Tool { diameter: 0.125, stepdown: 0.25, feed_xy: 60.0, feed_z: 20.0, ..Default::default() };
        let big = Tool { diameter: 0.5, stepdown: 0.25, feed_xy: 120.0, feed_z: 40.0, ..Default::default() };
        let m = Material::default();
        let op = Op { kind: OpType::Pocket, name: "P".into(), depth: 0.25, stepover: 0.4, climb: true, clear_tool: 1, ..Default::default() };
        let res = generate_pocket_two(&op, &small, &shapes, &m, Some(&big));
        assert!(res.warnings.is_empty(), "{:?}", res.warnings);
        assert_eq!(res.paths.len(), 2);
        assert_eq!((res.paths[0].tool, res.paths[0].feed_xy, res.paths[1].tool, res.paths[1].feed_xy), (1, 120.0, -1, 60.0));
        // floor coverage on a 0.02 in grid by both bits together; the small bit's cutting length is a fraction of a full pocket's
        let mut covered = vec![false; 200 * 150];
        let mut cut_len = [0.0, 0.0];
        for (k, (tp, r)) in res.paths.iter().zip([0.25, 0.0625]).enumerate() {
            for w in tp.moves.windows(2) {
                let (a, b) = (&w[0], &w[1]);
                if b.kind != MoveType::Linear || b.z.unwrap() > -0.25 + 1e-9 || a.z.unwrap() > -0.25 + 1e-9 {
                    continue;
                }
                let (ax, ay, bx, by) = (a.x.unwrap(), a.y.unwrap(), b.x.unwrap(), b.y.unwrap());
                cut_len[k] += (bx - ax).hypot(by - ay);
                let steps = ((bx - ax).hypot(by - ay) / 0.01).ceil().max(1.0) as usize;
                for i in 0..=steps {
                    let (x, y) = (ax + (bx - ax) * i as f64 / steps as f64, ay + (by - ay) * i as f64 / steps as f64);
                    assert!(x >= r - 0.002 && x <= 4.0 - r + 0.002 && y >= r - 0.002 && y <= 3.0 - r + 0.002, "bit {k} leaves the pocket at {x:.3},{y:.3}");
                    let (c0, c1, r0, r1) = (((x - r) / 0.02).floor().max(0.0) as usize, (((x + r) / 0.02).ceil() as usize).min(199), ((y - r) / 0.02).floor().max(0.0) as usize, (((y + r) / 0.02).ceil() as usize).min(149));
                    for cy in r0..=r1 {
                        for cx in c0..=c1 {
                            if (cx as f64 * 0.02 + 0.01 - x).hypot(cy as f64 * 0.02 + 0.01 - y) <= r {
                                covered[cy * 200 + cx] = true;
                            }
                        }
                    }
                }
            }
        }
        // every cell the small bit could reach is cut (corners keep its own radius)
        let missed = (0..200 * 150).filter(|&i| { let (x, y) = ((i % 200) as f64 * 0.02 + 0.01, (i / 200) as f64 * 0.02 + 0.01); let d = |v: f64, hi: f64| (0.0625 - v).max(v - (hi - 0.0625)).max(0.0); let inside_reach = d(x, 4.0) == 0.0 || d(y, 3.0) == 0.0 || d(x, 4.0).hypot(d(y, 3.0)) <= 0.0625 - 0.02; inside_reach && !covered[i] }).count();
        assert_eq!(missed, 0, "floor cells neither bit reached");
        let full_small = generate_pocket(&op, &small, &shapes, &m).paths[0].moves.windows(2).filter(|w| w[1].kind == MoveType::Linear && w[1].z.unwrap() < -0.25 + 1e-9 && w[0].z.unwrap() < -0.25 + 1e-9).map(|w| (w[1].x.unwrap() - w[0].x.unwrap()).hypot(w[1].y.unwrap() - w[0].y.unwrap())).sum::<f64>();
        assert!(cut_len[1] < full_small * 0.2, "small bit cuts {:.1} in vs {:.1} for the whole pocket", cut_len[1], full_small);
        // no larger bit chosen: the plain pocket
        assert_eq!(generate_pocket_two(&op, &big, &shapes, &m, Some(&small)).paths.len(), 1);
    }

    #[test]
    fn a_tile_edge_cuts_an_arc_along_the_arc_not_along_its_chord() {
        // a half circle of radius 2 round (5, 0) from (3, 0) over the top to (7, 0), tiles 4 long: the piece in the
        // first tile must end on the circle at x = 4, not on the chord (y = 0)
        let mut tp = Toolpath { name: "arc".into(), tool: -1, feed_xy: 50.0, feed_z: 20.0, moves: Vec::new(), comp: 0 };
        rapid_to(&mut tp, pt(3.0, 0.0), Some(0.5));
        cut_to(&mut tp, pt(3.0, 0.0), Some(-0.1));
        tp.moves.push(Move { kind: MoveType::ArcCw, x: Some(7.0), y: Some(0.0), z: None, i: 2.0, j: 0.0 });
        rapid_to(&mut tp, pt(7.0, 0.0), Some(0.5));
        let job = Job { toolpaths: vec![tp], ..Default::default() };
        let tiles = tile_jobs(&[job], true, 4.0, 0.0, 8.0);
        let cuts: Vec<&Move> = tiles[0].toolpaths[0].moves.iter().filter(|m| m.kind != MoveType::Rapid && m.x.is_some()).collect();
        assert!(cuts.iter().all(|m| m.kind == MoveType::Linear), "no arc keeps a lost centre");
        let last = cuts.last().unwrap();
        assert!((last.x.unwrap() - 4.0).abs() < 1e-6 && (last.y.unwrap() - 3f64.sqrt()).abs() < 0.02, "{last:?}");
        assert!(cuts.len() > 5 && cuts.iter().all(|m| ((m.x.unwrap() - 5.0).hypot(m.y.unwrap()) - 2.0).abs() < 0.02 || m.y.unwrap().abs() < 1e-9));
    }

    #[test]
    fn tiles_cover_every_cut_once_shifted_to_zero() {
        // an outside profile round a 10 x 2 part on a 12 in board, cut in 5 in tiles with 1 in overlap
        let part = [make_polyline(&[pt(1.0, 1.0), pt(11.0, 1.0), pt(11.0, 3.0), pt(1.0, 3.0)], true)];
        let tool = Tool { diameter: 0.25, stepdown: 0.25, feed_xy: 100.0, feed_z: 30.0, ..Default::default() };
        let m = Material { w: 12.0, h: 4.0, ..Default::default() };
        let op = Op { kind: OpType::Profile, name: "P".into(), side: Side::Outside, depth: 0.5, climb: true, entry: Entry::Plunge, ..Default::default() };
        let tp = generate_profile(&op, &tool, &part, &m).paths.remove(0);
        let cut_len = |moves: &[Move], shift: f64, lo: f64, hi: f64| -> f64 {
            // length of cutting below the surface within lo..hi (x on the full board)
            let mut cur = (0.0, 0.0, 1.0);
            let mut sum = 0.0;
            for mv in moves {
                let to = (mv.x.unwrap_or(cur.0), mv.y.unwrap_or(cur.1), mv.z.unwrap_or(cur.2));
                if mv.kind == MoveType::Linear && to.2 < 0.0 && cur.2 < 0.0 {
                    // the share of the segment whose board x lies in lo..hi
                    let (x0, x1) = (cur.0.min(to.0) + shift, cur.0.max(to.0) + shift);
                    let share = if x1 - x0 < 1e-12 { f64::from(u8::from(x0 >= lo && x0 < hi)) } else { ((x1.min(hi) - x0.max(lo)) / (x1 - x0)).max(0.0) };
                    sum += (to.0 - cur.0).hypot(to.1 - cur.1) * share;
                }
                cur = to;
            }
            sum
        };
        let whole = cut_len(&tp.moves, 0.0, -1e9, 1e9);
        let job = Job { filename: "J".into(), toolpaths: vec![tp], ..Default::default() };
        let tiles = tile_jobs(std::slice::from_ref(&job), true, 5.0, 1.0, 12.0);
        assert_eq!(tiles.len(), 3, "tiles start at 0, 4 and 8");
        assert_eq!(tiles[1].filename, "J_Tile2of3");
        let lift = m.retract_z;
        let mut covered = 0.0;
        for (k, t) in tiles.iter().enumerate() {
            let mv = &t.toolpaths[0].moves;
            let mut cur = (0.0, 0.0, lift);
            for q in mv {
                let to = (q.x.unwrap(), q.y.unwrap(), q.z.unwrap());
                assert!(to.0 >= -1e-9 && to.0 <= 5.0 + 1e-9, "tile {k}: x {} outside the tile", to.0);
                if q.kind == MoveType::Rapid && ((to.0 - cur.0).abs() > 1e-9 || (to.1 - cur.1).abs() > 1e-9) {
                    assert!(cur.2 >= lift - 1e-9 && to.2 >= lift - 1e-9, "tile {k}: sideways rapid below travel height");
                }
                cur = to;
            }
            assert!((cur.2 - lift).abs() < 1e-9, "tile {k} ends lifted");
            // each tile's own 4 in (its stride) of the board, so the overlaps aren't counted twice
            covered += cut_len(mv, k as f64 * 4.0, k as f64 * 4.0, if k == 2 { 1e9 } else { k as f64 * 4.0 + 4.0 });
        }
        assert!((covered - whole).abs() < 0.01, "cut length {covered} vs {whole}");
        // a board that fits is left alone
        assert_eq!(tile_jobs(std::slice::from_ref(&job), true, 20.0, 1.0, 12.0).len(), 1);
    }

    #[test]
    fn raster_pocket_clears_the_whole_floor_and_stays_inside() {
        // 4 x 3 pocket with a 1 x 1 island in the middle, 1/4 in bit, rows at 30 degrees
        let shapes = [make_polyline(&[pt(0.0, 0.0), pt(4.0, 0.0), pt(4.0, 3.0), pt(0.0, 3.0)], true), make_polyline(&[pt(1.5, 1.0), pt(2.5, 1.0), pt(2.5, 2.0), pt(1.5, 2.0)], true)];
        let tool = Tool { diameter: 0.25, stepdown: 0.25, feed_xy: 100.0, feed_z: 30.0, ..Default::default() };
        let m = Material::default();
        for (angle, entry) in [(0, Entry::Plunge), (30, Entry::Ramp), (90, Entry::Plunge)] {
            let op = Op { kind: OpType::Pocket, name: "P".into(), depth: 0.5, stepover: 0.4, raster: true, raster_angle: angle, climb: true, entry, ..Default::default() };
            let res = generate_pocket(&op, &tool, &shapes, &m);
            assert!(res.warnings.is_empty() && res.paths.len() == 1);
            let mv = &res.paths[0].moves;
            let in_pocket = |x: f64, y: f64| { let e = 0.125 - 0.002; x >= e && x <= 4.0 - e && y >= e && y <= 3.0 - e && (1.5 - x).max(x - 2.5).max(0.0).hypot((1.0 - y).max(y - 2.0).max(0.0)) >= e };
            // the bit centre never leaves the pocket while down: check every cut and every point along it
            let mut covered = vec![false; 80 * 60]; // 0.05 in cells: is the floor reached by the bit at full depth?
            for w in mv.windows(2) {
                let (a, b) = (&w[0], &w[1]);
                if b.kind != MoveType::Linear {
                    continue;
                }
                let (ax, ay, bx, by) = (a.x.unwrap(), a.y.unwrap(), b.x.unwrap(), b.y.unwrap());
                let steps = ((bx - ax).hypot(by - ay) / 0.02).ceil().max(1.0) as usize;
                for i in 0..=steps {
                    let t = i as f64 / steps as f64;
                    let (x, y) = (ax + (bx - ax) * t, ay + (by - ay) * t);
                    assert!(in_pocket(x, y), "angle {angle}: cut at {x:.3},{y:.3} is outside the pocket");
                    if b.z.unwrap() < -0.5 + 1e-9 && a.z.unwrap() < -0.5 + 1e-9 {
                        for cy in 0..60 {
                            for cx in 0..80 {
                                let (px, py) = (cx as f64 * 0.05 + 0.025, cy as f64 * 0.05 + 0.025);
                                if (px - x).hypot(py - y) <= 0.125 {
                                    covered[cy * 80 + cx] = true;
                                }
                            }
                        }
                    }
                }
            }
            let missed = (0..80 * 60).filter(|&i| { let (px, py) = ((i % 80) as f64 * 0.05 + 0.025, (i / 80) as f64 * 0.05 + 0.025); in_pocket(px, py) && !covered[i] }).count();
            assert_eq!(missed, 0, "angle {angle}: floor cells the bit never reached");
            // no sideways rapid below the surface
            for w in mv.windows(2) {
                if w[1].kind == MoveType::Rapid && (w[1].x != w[0].x || w[1].y != w[0].y) {
                    assert!(w[0].z.unwrap() > 0.0 && w[1].z.unwrap() > 0.0, "angle {angle}: sideways rapid in the material");
                }
            }
        }
    }

    /// Inbox #264: a two-shape pocket (a maze and a box) cut a long stretch at the full depth first and the first
    /// pass over it afterwards: the short tour moved passes of one area past each other. No move may cut more than
    /// one pass depth below what is already cut under it, for any toolpath kind that cuts in passes.
    #[test]
    fn no_pass_is_cut_before_the_pass_above_it() {
        let poly = |p: &[(f64, f64)]| make_polyline(&p.iter().map(|&(x, y)| pt(x, y)).collect::<Vec<_>>(), true);
        // a maze: a zig-zag channel 0.6 wide, and a separate box
        let maze = poly(&[(0.0, 0.0), (4.0, 0.0), (4.0, 2.6), (0.6, 2.6), (0.6, 3.2), (4.0, 3.2), (4.0, 3.8), (0.0, 3.8), (0.0, 2.0), (3.4, 2.0), (3.4, 0.6), (0.0, 0.6)]);
        let boxy = poly(&[(6.0, 0.0), (8.0, 0.0), (8.0, 1.5), (6.0, 1.5)]);
        let tool = Tool { diameter: 0.125, stepdown: 2.0 / 25.4, feed_xy: 60.0, feed_z: 16.0, ..Default::default() };
        let m = Material::default();
        for (kind, name) in [(OpType::Pocket, "pocket"), (OpType::Profile, "profile")] {
            for raster in [false, true] {
                let op = Op { kind, name: name.into(), depth: 4.0 / 25.4, stepdown: 2.0 / 25.4, stepover: 0.4, raster, side: Side::Inside, ..Default::default() };
                let res = generate(&op, &tool, &[maze.clone(), boxy.clone()], &m, None);
                let cell = 0.02;
                let mut cut: std::collections::HashMap<(i64, i64), f64> = Default::default();
                let (mut x, mut y, mut z) = (0.0, 0.0, 1.0);
                for tp in &res.paths {
                    for mv in &tp.moves {
                        let (nx, ny, nz) = (mv.x.unwrap_or(x), mv.y.unwrap_or(y), mv.z.unwrap_or(z));
                        if mv.kind != MoveType::Rapid && nz < -1e-6 {
                            let steps = ((nx - x).hypot(ny - y) / (cell / 2.0)).ceil().max(1.0) as usize;
                            for k in 0..=steps {
                                let t = k as f64 / steps as f64;
                                let (px, py, pz) = (x + (nx - x) * t, y + (ny - y) * t, z + (nz - z) * t);
                                let key = ((px / cell).round() as i64, (py / cell).round() as i64);
                                let here = cut.get(&key).copied().unwrap_or(0.0);
                                assert!(pz >= here - op.stepdown - 1e-6, "{name} raster {raster}: cut at z {pz:.4} over material still at {here:.4} at ({px:.2}, {py:.2})");
                                cut.insert(key, here.min(pz));
                            }
                        }
                        (x, y, z) = (nx, ny, nz);
                    }
                }
            }
        }
    }

    /// Inbox #241: the short tour took an outline before the holes in it, so the part was cut free with work left
    /// inside. Every cut inside another now comes first, part by part, also for a part nested in a cutout.
    #[test]
    fn holes_and_cutouts_are_cut_before_the_outline_round_them() {
        let sq = |x: f64, y: f64, s: f64| make_polyline(&[pt(x, y), pt(x + s, y), pt(x + s, y + s), pt(x, y + s)], true);
        // part A with a hole far from its start corner, a small part nested inside a big cutout of part B
        let shapes = [sq(1.0, 1.0, 5.0), sq(4.5, 4.5, 1.0), sq(8.0, 1.0, 8.0), sq(10.0, 3.0, 5.0), sq(11.0, 4.0, 2.0)];
        let tool = Tool { diameter: 0.25, stepdown: 0.25, feed_xy: 100.0, feed_z: 30.0, ..Default::default() };
        let op = Op { kind: OpType::Profile, name: "Cut".into(), side: Side::Outside, depth: 0.5, ..Default::default() };
        let res = generate(&op, &tool, &shapes, &Material::default(), None);
        assert_eq!(res.paths.len(), 5, "{:?}", res.warnings);
        let span = |tp: &Toolpath| {
            let xs: Vec<f64> = tp.moves.iter().filter(|q| q.kind != MoveType::Rapid).filter_map(|q| q.x).collect();
            (xs.iter().cloned().fold(f64::MAX, f64::min), xs.iter().cloned().fold(f64::MIN, f64::max))
        };
        let spans: Vec<(f64, f64)> = res.paths.iter().map(span).collect();
        for (i, a) in spans.iter().enumerate() {
            for b in &spans[i + 1..] {
                assert!(!(a.0 < b.0 && a.1 > b.1), "the cut spanning {a:?} came before the cut inside it {b:?}: {spans:?}");
            }
        }
    }

    #[test]
    fn leads_plunge_in_the_waste_and_never_cut_the_part() {
        let sq = [make_polyline(&[pt(1.0, 1.0), pt(3.0, 1.0), pt(3.0, 3.0), pt(1.0, 3.0)], true)];
        let tool = Tool { diameter: 0.25, stepdown: 0.25, feed_xy: 100.0, feed_z: 30.0, ..Default::default() };
        let m = Material::default();
        for (side, climb) in [(Side::Outside, true), (Side::Outside, false), (Side::Inside, true), (Side::Inside, false)] {
            let op = Op { kind: OpType::Profile, name: "P".into(), side, depth: 0.5, ramp_in: 0.25, climb, entry: Entry::Plunge, ..Default::default() };
            let res = generate_profile(&op, &tool, &sq, &m);
            assert!(res.warnings.is_empty(), "{side:?} {climb}: {:?}", res.warnings);
            let mv = &res.paths[0].moves;
            // bit centre never closer to the part than its radius: outside cuts stay ≥ r outside the square, inside ≥ r inside
            let margin = |x: f64, y: f64| if side == Side::Inside { (x - 1.0).min(3.0 - x).min(y - 1.0).min(3.0 - y) } else { (1.0 - x).max(x - 3.0).max(0.0).hypot((1.0 - y).max(y - 3.0).max(0.0)) };
            for q in mv.iter().filter(|q| q.kind == MoveType::Linear) {
                assert!(margin(q.x.unwrap(), q.y.unwrap()) >= 0.125 - 0.002, "{side:?} climb {climb}: cut at {:?},{:?} is in the part", q.x, q.y);
            }
            // every plunge (a Z-only move going down) happens off the line, in the waste
            let mut plunges = 0;
            for w in mv.windows(2) {
                if w[1].kind == MoveType::Linear && w[1].x == w[0].x && w[1].y == w[0].y && w[1].z < w[0].z {
                    plunges += 1;
                    assert!(margin(w[1].x.unwrap(), w[1].y.unwrap()) > 0.125 + 0.05, "{side:?}: plunge on the line");
                }
            }
            assert_eq!(plunges, 2, "one plunge per pass");
        }
        // a hole too small for the lead: warned, cut without it
        let small = [make_polyline(&[pt(0.0, 0.0), pt(0.5, 0.0), pt(0.5, 0.5), pt(0.0, 0.5)], true)];
        let op = Op { kind: OpType::Profile, name: "P".into(), side: Side::Inside, depth: 0.25, ramp_in: 0.25, climb: true, ..Default::default() };
        assert_eq!(generate_profile(&op, &tool, &small, &m).warnings.len(), 1);
    }

    #[test]
    fn a_profile_offset_moves_the_cut_off_the_line_either_way() {
        let sq = [make_polyline(&[pt(1.0, 1.0), pt(3.0, 1.0), pt(3.0, 3.0), pt(1.0, 3.0)], true)];
        let tool = Tool { diameter: 0.25, stepdown: 0.25, feed_xy: 100.0, feed_z: 30.0, ..Default::default() };
        let m = Material::default();
        // how far a cut point is outside the square (+) or inside it (-)
        let off = |mv: &Move| {
            let (x, y) = (mv.x.unwrap(), mv.y.unwrap());
            let (dx, dy) = ((1.0 - x).max(x - 3.0), (1.0 - y).max(y - 3.0));
            if dx > 0.0 && dy > 0.0 { dx.hypot(dy) } else { dx.max(dy) }
        };
        let at = |side: Side, offset: f64, allowance: f64| -> Vec<f64> {
            let op = Op { kind: OpType::Profile, name: "P".into(), side, depth: 0.5, offset, allowance, climb: true, ..Default::default() };
            let res = generate_profile(&op, &tool, &sq, &m);
            assert!(res.warnings.is_empty(), "{:?}", res.warnings);
            res.paths.iter().flat_map(|p| p.moves.iter().filter(|mv| mv.kind == MoveType::Linear && mv.x.is_some()).map(off)).collect()
        };
        let all = |v: &[f64], want: f64| !v.is_empty() && v.iter().all(|d| (d - want).abs() < 0.002);
        assert!(all(&at(Side::Outside, 0.0, 0.0), 0.125), "no offset: the bit's edge is on the line");
        assert!(all(&at(Side::Outside, 0.01, 0.0), 0.135), "positive leaves stock on the part");
        assert!(all(&at(Side::Outside, -0.01, 0.0), 0.115), "negative cuts into the part");
        assert!(all(&at(Side::Inside, 0.01, 0.0), -0.135), "inside cuts leave stock too");
        assert!(all(&at(Side::Inside, -0.01, 0.0), -0.115));
        assert!(all(&at(Side::On, 0.05, 0.0), 0.05), "on the line: positive is outside the shape");
        assert!(all(&at(Side::On, -0.05, 0.0), -0.05));
        // with a separate last pass the rough rings stay the allowance off the moved line
        let both = at(Side::Outside, 0.01, 0.02);
        assert!(both.iter().all(|d| (d - 0.135).abs() < 0.002 || (d - 0.155).abs() < 0.002) && both.iter().any(|d| *d > 0.15));
        // and it survives a save
        let mut doc = crate::document::Document::default();
        doc.ops.push(Op { kind: OpType::Profile, offset: -0.01, ..Default::default() });
        let back = crate::project::load_project(&crate::project::save_project(&doc)).unwrap();
        assert_eq!(back.ops[0].offset, -0.01);
    }

    #[test]
    fn separate_last_pass_roughs_off_the_line_then_finishes_on_it() {
        let sq = [make_polyline(&[pt(1.0, 1.0), pt(3.0, 1.0), pt(3.0, 3.0), pt(1.0, 3.0)], true)];
        let tool = Tool { diameter: 0.25, stepdown: 0.25, feed_xy: 100.0, feed_z: 30.0, ..Default::default() };
        let m = Material::default();
        let op = Op { kind: OpType::Profile, name: "P".into(), side: Side::Outside, depth: 0.75, allowance: 0.02, climb: true, ..Default::default() };
        let res = generate_profile(&op, &tool, &sq, &m);
        assert_eq!(res.paths.len(), 1, "one toolpath: rough then finish");
        let cuts: Vec<_> = res.paths[0].moves.iter().filter(|mv| mv.kind == MoveType::Linear).collect();
        // distance of a cut point from the square's outline (outside it)
        let off = |mv: &&Move| { let (x, y) = (mv.x.unwrap(), mv.y.unwrap()); let dx = (1.0 - x).max(x - 3.0).max(0.0); let dy = (1.0 - y).max(y - 3.0).max(0.0); dx.hypot(dy).max(dx.max(dy)) };
        let (rough, finish): (Vec<_>, Vec<_>) = cuts.iter().partition(|mv| off(mv) > 0.135);
        assert!(!rough.is_empty() && !finish.is_empty());
        assert!(rough.iter().all(|mv| (off(mv) - 0.145).abs() < 0.002), "rough passes sit r + allowance off the line");
        assert!(finish.iter().all(|mv| (off(mv) - 0.125).abs() < 0.002), "the last pass is on the line");
        // every rough cut comes before the first finishing cut, and the finish reaches full depth
        let first_finish = cuts.iter().position(|mv| off(mv) < 0.135).unwrap();
        assert!(cuts[first_finish..].iter().all(|mv| off(mv) < 0.135));
        assert!(finish.iter().any(|mv| (mv.z.unwrap() + 0.75).abs() < 1e-9) && rough.iter().any(|mv| (mv.z.unwrap() + 0.75).abs() < 1e-9));
        // off: the same op without an allowance is unchanged (one ring on the line)
        let plain = generate_profile(&Op { allowance: 0.0, ..op.clone() }, &tool, &sq, &m);
        assert!(plain.paths[0].moves.iter().filter(|mv| mv.kind == MoveType::Linear).all(|mv| (off(&mv) - 0.125).abs() < 0.002));
    }

    #[test]
    fn an_onion_skin_holds_every_part_until_one_last_lap_cuts_them_all_free() {
        let sq = |x: f64| make_polyline(&[pt(x, 1.0), pt(x + 2.0, 1.0), pt(x + 2.0, 3.0), pt(x, 3.0)], true);
        let parts = [sq(1.0), sq(5.0), sq(9.0)];
        let tool = Tool { diameter: 0.25, stepdown: 0.25, feed_xy: 100.0, feed_z: 30.0, ..Default::default() };
        let m = Material { w: 14.0, h: 4.0, t: 0.75, ..Default::default() };
        let op = Op { kind: OpType::Profile, name: "Cut out".into(), side: Side::Outside, depth: 0.75, skin: 0.02, tabs: true, tab_count: 2, tab_height: 0.1, tab_width: 0.25, climb: true, ..Default::default() };
        let res = generate(&op, &tool, &parts, &m, None);
        assert!(res.warnings.iter().any(|w| w.contains("tabs are left out")));
        let low = |tp: &Toolpath| tp.moves.iter().filter_map(|mv| mv.z).fold(0.0, f64::min);
        let (skin, rest) = res.paths.split_last().unwrap();
        assert_eq!(skin.name, "Cut out (skin)", "the skin lap comes last");
        assert_eq!(rest.len(), 3);
        assert!(rest.iter().all(|tp| (low(tp) + 0.73).abs() < 1e-9), "the parts stay held by the skin");
        assert!((low(skin) + 0.75).abs() < 1e-9);
        // one full-depth lap per part, nothing in between, no tabs left on it
        let deep = skin.moves.iter().filter(|mv| mv.kind == MoveType::Linear && mv.z.is_some_and(|z| z < -0.74)).count();
        assert!(deep >= 3 * 4, "{deep}");
        assert!(skin.moves.iter().filter(|mv| mv.kind == MoveType::Linear).all(|mv| mv.z.is_none_or(|z| z < -0.74 || z > -0.73)), "no tab steps");
        // through `project` and back
        let mut doc = crate::document::Document::default();
        doc.ops.push(op);
        let back = crate::project::load_project(&crate::project::save_project(&doc)).unwrap();
        assert_eq!(back.ops[0].skin, 0.02);
    }

    #[test]
    fn fitted_v_bit_holes_go_as_deep_as_each_hole_is_wide() {
        let op = Op { kind: OpType::Drill, name: "D".into(), depth: 0.3, fit_holes: true, ..Default::default() };
        let tool = Tool { kind: ToolType::VBit, angle: 90.0, diameter: 0.5, ..Default::default() };
        let m = Material { w: 4.0, h: 4.0, t: 0.75, ..Default::default() };
        let holes = [crate::geom::make_ellipse(1.0, 1.0, 0.05, 0.05), crate::geom::make_ellipse(2.0, 1.0, 0.2, 0.2), crate::geom::make_ellipse(3.0, 1.0, 0.5, 0.5)];
        let r = generate_drill(&op, &tool, &holes, &m);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let low: Vec<f64> = r.paths.iter().map(|p| p.moves.iter().filter_map(|mv| mv.z).fold(0.0, f64::min)).collect();
        assert!((low[0] + 0.05).abs() < 1e-3 && (low[1] + 0.2).abs() < 1e-3, "{low:?}");
        assert!((low[2] + 0.3).abs() < 1e-9, "never past the depth");
    }

    #[test]
    fn a_countersink_goes_as_deep_as_the_cone_is_wide_at_the_surface() {
        let op = Op { kind: OpType::Drill, name: "C".into(), depth: 0.7, countersink: 0.5, ..Default::default() };
        let tool = Tool { kind: ToolType::VBit, angle: 90.0, diameter: 0.75, ..Default::default() };
        let m = Material { w: 4.0, h: 4.0, t: 0.75, ..Default::default() };
        let r = generate_drill(&op, &tool, &[crate::geom::make_ellipse(2.0, 2.0, 0.1, 0.1)], &m);
        let low = r.paths[0].moves.iter().filter_map(|mv| mv.z).fold(0.0, f64::min);
        assert!((low + 0.25).abs() < 1e-9, "{low}"); // 90 degrees: depth = width / 2
    }

    #[test]
    fn thread_mill_rises_one_pitch_per_turn_from_the_bottom() {
        let op = Op { kind: OpType::Bore, name: "T".into(), depth: 0.4, thread_pitch: 0.1, ..Default::default() };
        let tool = Tool { diameter: 0.25, ..Default::default() };
        let m = Material { w: 4.0, h: 4.0, t: 0.75, ..Default::default() };
        let r = generate_bore(&op, &tool, &[crate::geom::make_ellipse(2.0, 2.0, 0.5, 0.5)], &m);
        assert_eq!(r.paths.len(), 1, "{:?}", r.warnings);
        let zs: Vec<f64> = r.paths[0].moves.iter().filter(|mv| mv.kind != MoveType::Rapid).filter_map(|mv| mv.z).collect();
        assert!((zs[0] + 0.4).abs() < 1e-9, "starts at the bottom");
        // 4 turns of 0.1: the helix ends at the surface and rises monotonically
        assert!(zs.windows(2).all(|w| w[1] >= w[0] - 1e-9) && zs.last().unwrap().abs() < 1e-9, "{zs:?}");
        // hole 1.0 across, bit 0.25: the helix radius is 0.375
        let far = r.paths[0].moves.iter().filter_map(|mv| Some((mv.x? - 2.0).hypot(mv.y? - 2.0))).fold(0.0, f64::max);
        assert!((far - 0.375).abs() < 1e-6, "{far}");
    }

    #[test]
    fn a_profile_can_start_at_the_vectors_first_node() {
        // square 0..4: default start = lowest then leftmost corner (0,0); first node set to the top-right corner
        let mut sq = crate::geom::make_rect(0.0, 0.0, 4.0, 4.0);
        sq.nodes.rotate_left(2); // the node order now starts at (4,4)
        let m = Material { w: 10.0, h: 10.0, t: 0.75, ..Default::default() };
        let tool = Tool { diameter: 0.25, ..Default::default() };
        let start = |first: bool| {
            let op = Op { kind: OpType::Profile, name: "P".into(), depth: 0.25, side: Side::On, start_first: first, ..Default::default() };
            let r = generate_profile(&op, &tool, &[sq.clone()], &m);
            let mv = r.paths[0].moves.iter().find(|mv| mv.x.is_some() && mv.y.is_some()).unwrap();
            (mv.x.unwrap(), mv.y.unwrap())
        };
        let (x0, y0) = start(false);
        assert!(x0.abs() < 1e-6 && y0.abs() < 1e-6, "{x0} {y0}");
        let (x1, y1) = start(true);
        assert!((x1 - 4.0).abs() < 1e-6 && (y1 - 4.0).abs() < 1e-6, "{x1} {y1}");
        // with a lead-in the picked start point holds too (it used to move to the longest side's middle)
        let lead = |first: bool| {
            let op = Op { kind: OpType::Profile, name: "P".into(), depth: 0.25, side: Side::Outside, ramp_in: 0.25, start_first: first, ..Default::default() };
            let r = generate_profile(&op, &tool, &[sq.clone()], &m);
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            let mv = r.paths[0].moves.iter().find(|mv| mv.x.is_some() && mv.y.is_some()).unwrap();
            crate::geom::dist(pt(mv.x.unwrap(), mv.y.unwrap()), pt(4.0, 4.0))
        };
        assert!(lead(true) < 0.6, "{}", lead(true));
        assert!(lead(false) > 1.0, "{}", lead(false));
    }

    #[test]
    fn cutter_compensation_wraps_each_pass_and_only_where_the_post_knows_it() {
        use crate::postdef::{find_post, post_jobs};
        let sq = crate::geom::make_rect(1.0, 1.0, 5.0, 5.0);
        let tool = Tool { diameter: 0.25, ..Default::default() };
        let op = Op { kind: OpType::Profile, name: "P".into(), depth: 0.5, stepdown: 0.25, side: Side::Outside, cutter_comp: true, climb: true, ..Default::default() };
        let gcode = |post: &str| {
            let m = Material { w: 10.0, h: 10.0, t: 0.75, post: post.into(), ..Default::default() };
            let r = generate_profile(&op, &tool, std::slice::from_ref(&sq), &m);
            let job = Job { filename: "t".into(), slot: 3, toolpaths: r.paths, ..Default::default() };
            (post_jobs(&[job], find_post(post).unwrap()).remove(0).text, r.warnings)
        };
        let (mach, w) = gcode("mach3-in");
        assert!(w.is_empty(), "{w:?}");
        let lines: Vec<&str> = mach.lines().collect();
        let on: Vec<usize> = (0..lines.len()).filter(|&i| lines[i] == "G41 D3").collect();
        let off: Vec<usize> = (0..lines.len()).filter(|&i| lines[i] == "G40").collect();
        assert!(!on.is_empty(), "{mach}");
        // every G41 follows the plunge (the line before moves only Z) and is cancelled before the next rapid
        for &i in &on {
            assert!(!lines[i - 1].contains('X') && lines[i - 1].contains('Z'), "{}", lines[i - 1]);
            let next_off = off.iter().find(|&&k| k > i).expect("cancelled");
            assert!(!lines[i + 1..*next_off].iter().any(|l| l.starts_with("G0 ")), "rapid with comp on");
        }
        // conventional = G42; a post without G40 in its header (GRBL) writes none and says so
        let (grbl, w) = gcode("grbl-in");
        assert!(!grbl.contains("G41") && !grbl.contains("G40") && w.iter().any(|w| w.contains("cutter compensation")));
    }
}

#[cfg(test)]
mod tab_tests {
    #[test]
    fn a_small_part_gets_fewer_tabs_and_a_tiny_hole_none_without_a_warning() {
        use crate::document::{Material, Op, OpType, Side, Tool};
        use crate::geom::make_rect;
        let m = Material { w: 24.0, h: 12.0, t: 0.75, ..Default::default() };
        let tool = Tool { diameter: 0.25, stepdown: 0.25, feed_xy: 100.0, feed_z: 30.0, ..Default::default() };
        // the cut round a 1.5 × 1 part is ≈ 6 in: six tabs 1 in wide (with the bit) don't fit, three do
        let op = Op { kind: OpType::Profile, name: "P".into(), depth: 0.75, side: Side::Outside, tabs: true, tab_count: 6, tab_width: 0.75, tab_height: 0.125, ..Default::default() };
        let r = generate(&op, &tool, &[make_rect(1.0, 1.0, 2.5, 2.0)], &m, None);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let tab_top = |r: &CamResult| r.paths.iter().flat_map(|p| &p.moves).filter(|mv| mv.z.is_some_and(|z| (z + 0.625).abs() < 1e-9)).count();
        assert!(tab_top(&r) >= 3, "tabs kept on the small part");
        // a 0.4 in hole in a bigger part: no room for a tab in its scrap, and nothing to warn about
        let r = generate(&op, &tool, &[make_rect(1.0, 1.0, 5.0, 4.0), make_rect(2.0, 2.0, 2.4, 2.4)], &m, None);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        // a cut shallower than the tabs are tall (engraving the line): no tabs, so the bit never lifts out of the cut
        // (tab height 0.125 on a 0.05 cut used to send it to +0.075)
        let op = Op { depth: 0.05, side: Side::On, tab_count: 4, ..op };
        let r = generate(&op, &tool, &[make_rect(1.0, 1.0, 9.0, 7.0)], &m, None);
        let cutting = r.paths.iter().flat_map(|p| &p.moves).filter(|mv| mv.kind != crate::job::MoveType::Rapid && mv.x.is_some());
        assert!(cutting.clone().count() > 3 && cutting.clone().all(|mv| mv.z.is_none_or(|z| z <= 1e-9)), "a shallow cut never lifts above the surface for a tab");
    }

    #[test]
    fn a_rotary_job_turns_y_into_a_axis_degrees() {
        use crate::job::{Job, Move, Toolpath};
        // a 2 in blank: once round is 2π in, so a quarter of that is A90; an arc becomes lines
        let quarter = std::f64::consts::PI / 2.0;
        let tp = Toolpath { name: "W".into(), feed_xy: 100.0, feed_z: 30.0, moves: vec![Move::rapid(Some(1.0), Some(0.0), Some(0.2)), Move::linear(None, None, Some(-0.1)), Move::linear(Some(1.0), Some(quarter), None), Move { kind: crate::job::MoveType::ArcCcw, x: Some(1.0), y: Some(quarter + 1.0), i: 0.0, j: 0.5, ..Default::default() }, Move::rapid(None, None, Some(0.2))], ..Default::default() };
        let mut jobs = vec![Job { filename: "w".into(), tool: "E".into(), rpm: 18000, toolpaths: vec![tp], z_zero: "Material Surface".into(), ..Default::default() }];
        wrap_jobs(&mut jobs, 2.0);
        let ys: Vec<f64> = jobs[0].toolpaths[0].moves.iter().filter_map(|m| m.y).collect();
        assert!(ys.iter().any(|y| (y - 90.0).abs() < 1e-9), "{ys:?}");
        assert!(jobs[0].toolpaths[0].moves.iter().all(|m| !matches!(m.kind, crate::job::MoveType::ArcCw | crate::job::MoveType::ArcCcw)));
        for def in crate::postdef::post_library().iter().filter(|d| d.linear.contains("{Y}") && d.plasma.is_empty()) {
            for o in crate::postdef::post_jobs(&jobs, def) {
                let moves: Vec<&str> = o.text.lines().filter(|l| l.contains('X') && !l.contains('(') && !l.contains('[') && !l.contains(';')).collect();
                assert!(moves.iter().all(|l| !l.split_whitespace().any(|w| w.starts_with('Y') && w[1..].starts_with(|c: char| c.is_ascii_digit() || c == '-'))), "{}: a Y word left", def.id);
                assert!(o.text.contains("A90") || o.text.contains("A 90") || o.text.contains("A90.0"), "{}: no A90 in the file", def.id);
            }
        }
        // the axis along Y: X1 becomes Y1, Y (degrees) still A, no X left
        jobs[0].a_along_y = true;
        let mach3 = crate::postdef::find_post("mach3-in").unwrap();
        let text = &crate::postdef::post_jobs(&jobs, mach3)[0].text;
        let moves: Vec<&str> = text.lines().filter(|l| l.starts_with("G0") || l.starts_with("G1")).collect();
        assert!(moves.iter().any(|l| l.contains("Y1.0") || l.contains("Y1 ")) && moves.iter().any(|l| l.contains("A90")), "{text}");
        assert!(moves.iter().all(|l| !l.split_whitespace().any(|w| w.starts_with('X'))), "{text}");
    }

    #[test]
    fn rounding_spirals_a_square_blank_down_to_the_diameter_and_a_keeps_counting() {
        use crate::geom::make_rect;
        // a 2 in square to a 2 in round: the corners stand (2√2 − 2) / 2 ≈ 0.414 in proud
        let m = Material { rotary: Some(2.0), w: 10.0, h: std::f64::consts::PI * 2.0, safe_z: 0.8, retract_z: 0.6, ..Default::default() };
        let tool = Tool { name: "E".into(), diameter: 0.5, stepdown: 0.25, feed_xy: 100.0, feed_z: 30.0, ..Default::default() };
        let op = Op { kind: OpType::Pocket, name: "Round".into(), depth: 0.1, rounding: 2.0, stepover: 0.5, ..Default::default() };
        let r = generate(&op, &tool, &[make_rect(1.0, 0.0, 6.0, m.h)], &m, None);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let zs: Vec<f64> = r.paths[0].moves.iter().filter(|mv| mv.kind == crate::job::MoveType::Linear).filter_map(|mv| mv.z).collect();
        assert!((zs[0] - (0.414_213_562 - 0.25)).abs() < 1e-6 && zs.last().unwrap().abs() < 1e-12, "{zs:?}");
        let xs: Vec<f64> = r.paths[0].moves.iter().filter_map(|mv| mv.x).collect();
        assert!(xs.iter().all(|x| (1.0 - 1e-9..=6.0 + 1e-9).contains(x)), "stays on the length");
        let mut jobs = vec![crate::job::Job { filename: "r".into(), tool: "E".into(), rpm: 18000, toolpaths: r.paths.clone(), z_zero: "Material Surface".into(), ..Default::default() }];
        wrap_jobs(&mut jobs, 2.0);
        let a: Vec<f64> = jobs[0].toolpaths[0].moves.iter().filter_map(|mv| mv.y).collect();
        assert!(a.windows(2).all(|w| w[1] >= w[0] - 1e-9), "A only ever turns forward");
        assert!((a.last().unwrap() - 360.0 * (2.0 * 21.0)).abs() < 1e-6, "2 passes of 20 turns + 1: {}", a.last().unwrap());
    }

    #[test]
    fn keep_order_cuts_shapes_in_drawing_order() {
        use crate::document::{Material, Op, OpType, Side, Tool};
        use crate::geom::make_rect;
        let m = Material { w: 48.0, h: 24.0, t: 0.75, ..Default::default() };
        let shapes = [make_rect(40.0, 1.0, 41.0, 2.0), make_rect(1.0, 1.0, 2.0, 2.0), make_rect(20.0, 1.0, 21.0, 2.0)];
        let tool = Tool { diameter: 0.25, stepdown: 0.5, ..Default::default() };
        let firsts = |keep| {
            let op = Op { kind: OpType::Profile, name: "P".into(), depth: 0.1, side: Side::On, keep_order: keep, ..Default::default() };
            generate(&op, &tool, &shapes, &m, None).paths.iter().map(|p| p.moves.iter().find_map(|mv| mv.x).unwrap().round() as i32).collect::<Vec<_>>()
        };
        assert_eq!(firsts(false).first(), Some(&1), "nearest first by default");
        let kept = firsts(true);
        assert!(kept[0] >= 39 && kept[1] <= 2 && (19..=21).contains(&kept[2]), "{kept:?}");
    }

    #[test]
    fn a_moulding_carves_the_cross_section_along_the_rail() {
        use crate::document::{Material, Op, OpType, Tool, ToolType};
        use crate::geom::{make_polyline, pt};
        let m = Material { w: 24.0, h: 12.0, t: 0.75, ..Default::default() };
        // a half-round cove 1 in wide, 0.5 deep, swept along a straight 10 in rail
        let cove: Vec<_> = (0..=32).map(|k| { let a = std::f64::consts::PI * k as f64 / 32.0; pt(-0.5 * a.cos(), -0.5 * a.sin()) }).collect();
        let rail = make_polyline(&[pt(2.0, 6.0), pt(12.0, 6.0)], false);
        let op = Op { kind: OpType::Flute, name: "M".into(), section: 99, stepover: 0.2, ..Default::default() };
        let ball = Tool { kind: ToolType::BallNose, diameter: 0.25, stepdown: 0.25, ..Default::default() };
        let r = generate(&op, &ball, &[rail, make_polyline(&cove, false)], &m, None);
        let zs: Vec<(f64, f64)> = r.paths[0].moves.iter().filter_map(|mv| Some((mv.y?, mv.z?))).filter(|(_, z)| *z < 0.0).collect();
        // deepest in the middle (≈ 0.5), shallow at the sides, never below the cove's surface (ball tip at y)
        let deepest = zs.iter().map(|(_, z)| *z).fold(0.0, f64::min);
        assert!(deepest < -0.45 && deepest > -0.5 - 1e-6, "{deepest}");
        for (y, z) in &zs {
            let u = (y - 6.0).abs();
            let surface = -(0.25f64 - u * u).max(0.0).sqrt();
            assert!(*z >= surface - 1e-6, "gouges at offset {u}: {z} < {surface}");
        }
        assert!(zs.iter().any(|(y, _)| (y - 6.0).abs() > 0.3), "passes cover the width");
        // a 1/2 in end mill clears first, never closer than the allowance; then the ball nose finishes in one pass
        let em = Tool { kind: ToolType::EndMill, diameter: 0.5, stepdown: 0.25, ..Default::default() };
        let op2 = Op { tool: 1, clear_tool: 0, allowance: 0.03, ..op.clone() };
        let r2 = generate(&op2, &ball, &[make_polyline(&[pt(2.0, 6.0), pt(12.0, 6.0)], false), make_polyline(&cove, false)], &m, Some(&em));
        let clear = r2.paths.iter().find(|p| p.tool == 0).expect("a clearing toolpath");
        let finish = r2.paths.iter().find(|p| p.tool == -1).expect("the finish");
        for mv in &clear.moves {
            if let (Some(y), Some(z)) = (mv.y, mv.z) {
                for k in 0..=20 {
                    let u = (y - 6.0) + 0.25 * (k as f64 / 10.0 - 1.0); // under the flat end mill (radius 0.25)
                    let surface = if u.abs() < 0.5 { -(0.25f64 - u * u).max(0.0).sqrt() } else { 0.0 };
                    assert!(z >= surface + 0.03 - 1e-6 || z >= 0.0, "clearing bit too close at {u}: {z}");
                }
            }
        }
        let finish_depths: std::collections::BTreeSet<i64> = finish.moves.iter().filter_map(|mv| mv.z).filter(|z| *z < 0.0).map(|z| (z * 1e4).round() as i64).collect();
        let plain_depths = zs.iter().map(|(_, z)| (z * 1e4).round() as i64).collect::<std::collections::BTreeSet<_>>();
        assert!(finish_depths.len() <= plain_depths.len(), "finish has no extra depth passes");
        assert!(r2.paths.iter().position(|p| p.tool == 0) < r2.paths.iter().position(|p| p.tool == -1), "clear before finish");
    }

    #[test]
    fn a_drag_knife_swings_round_corners_and_never_spins() {
        use crate::document::{Material, Op, OpType, Side, Tool};
        use crate::geom::{dist, make_rect, pt};
        let m = Material { w: 12.0, h: 12.0, t: 0.75, ..Default::default() };
        let op = Op { kind: OpType::Profile, name: "K".into(), depth: 0.05, side: Side::On, drag_knife: 0.02, ..Default::default() };
        let knife = Tool { name: "Knife".into(), diameter: 0.0625, rpm: 0, stepdown: 1.0, ..Default::default() };
        let r = generate(&op, &knife, &[make_rect(2.0, 2.0, 6.0, 6.0)], &m, None);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let mv = &r.paths[0].moves;
        // one depth (the knife's pass depth covers it), and at each of the 4 corners the pivot circles the corner at the blade offset
        assert!(mv.iter().filter_map(|m| m.z).filter(|z| *z < 0.0).all(|z| (z + 0.05).abs() < 1e-9));
        // a shallower pass depth gives that many passes, each the whole way round (ticket #43)
        let two = generate(&Op { stepdown: 0.025, ..op.clone() }, &knife, &[make_rect(2.0, 2.0, 6.0, 6.0)], &m, None);
        let zs: Vec<f64> = two.paths[0].moves.iter().filter_map(|m| m.z).filter(|z| *z < 0.0).collect();
        assert_eq!(zs.len(), 2, "{zs:?}");
        assert!((zs[0] + 0.025).abs() < 1e-9 && (zs[1] + 0.05).abs() < 1e-9);
        assert_eq!(two.paths[0].moves.len(), 2 * mv.len());
        for c in [pt(2.0, 2.0), pt(6.0, 2.0), pt(6.0, 6.0), pt(2.0, 6.0)] {
            let on_circle = mv.iter().filter(|m| m.x.is_some() && m.y.is_some() && (dist(pt(m.x.unwrap(), m.y.unwrap()), c) - 0.02).abs() < 1e-6).count();
            assert!(on_circle >= 3, "corner {c:?}: {on_circle}");
        }
        // the safety check takes RPM 0 for a knife; a spinning one gets a warning
        assert!(safety_issues(std::slice::from_ref(&op), std::slice::from_ref(&knife), std::slice::from_ref(&r.paths), &m).iter().all(|s| !s.contains("spindle speed")));
        assert!(!generate(&op, &Tool { rpm: 18000, ..knife.clone() }, &[make_rect(2.0, 2.0, 6.0, 6.0)], &m, None).warnings.is_empty());
        // 1/4 in typed where 0.25 mm was meant: say so
        let big = Op { drag_knife: 0.25, ..op.clone() };
        assert!(generate(&big, &knife, &[make_rect(2.0, 2.0, 6.0, 6.0)], &m, None).warnings.iter().any(|w| w.contains("Check the units")));
    }

    #[test]
    fn merged_toolpaths_take_the_short_way_and_cut_parts_out_last() {
        use crate::job::{Job, Move, Toolpath};
        let cut = |name: &str, x: f64, z: f64| Toolpath { name: name.into(), moves: vec![Move::rapid(Some(x), Some(1.0), Some(0.5)), Move::linear(None, None, Some(z)), Move::linear(Some(x + 1.0), None, None), Move::rapid(None, None, Some(0.5))], ..Default::default() };
        let mut jobs = vec![Job { toolpaths: vec![cut("cut-out", 0.0, -0.75), cut("far pocket", 40.0, -0.2), cut("near pocket", 2.0, -0.2)], ..Default::default() }];
        merge_jobs(&mut jobs, 0.75);
        let names: Vec<&str> = jobs[0].toolpaths.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["near pocket", "far pocket", "cut-out"]);
    }

    #[test]
    fn photo_tone_brightness_contrast_gamma() {
        let op = |b: f64, c: f64, g: f64| Op { photo_brightness: b, photo_contrast: c, photo_gamma: g, ..Default::default() };
        let id = op(0.0, 1.0, 1.0);
        assert!([0.0, 0.3, 1.0].iter().all(|t| (photo_tone(&id, *t) - t).abs() < 1e-12));
        assert!(photo_tone(&op(0.2, 1.0, 1.0), 0.5) < 0.5 && photo_tone(&op(0.0, 2.0, 1.0), 0.7) > 0.7 && photo_tone(&op(0.0, 1.0, 2.0), 0.5) < 0.3);
    }

    #[test]
    fn each_file_ends_at_the_home_position_at_travel_height() {
        use crate::job::{Job, Move, Toolpath};
        let tp = Toolpath { moves: vec![Move::rapid(Some(1.0), Some(1.0), Some(0.8)), Move::linear(None, None, Some(-0.2)), Move::rapid(None, None, Some(0.8))], ..Default::default() };
        let mut jobs = vec![Job { toolpaths: vec![tp], ..Default::default() }];
        go_home(&mut jobs, [0.0, 20.0]);
        let mv = &jobs[0].toolpaths[0].moves;
        let n = mv.len();
        assert_eq!((mv[n - 2].z, mv[n - 1].x, mv[n - 1].y, mv[n - 1].z), (Some(0.8), Some(0.0), Some(20.0), None));
    }

    #[test]
    fn a_keyhole_plunges_once_runs_the_slot_and_comes_back() {
        use crate::document::{Material, Op, OpType, Side, Tool};
        use crate::geom::{make_polyline, pt};
        let m = Material { w: 12.0, h: 8.0, t: 0.75, ..Default::default() };
        let op = Op { kind: OpType::Profile, name: "K".into(), depth: 0.4, side: Side::On, keyhole: true, ..Default::default() };
        let tool = Tool { name: "Keyhole".into(), diameter: 0.375, stepdown: 0.1, ..Default::default() };
        let slot = make_polyline(&[pt(6.0, 4.0), pt(6.0, 4.5)], false);
        let r = generate(&op, &tool, &[slot], &m, None);
        let mv = &r.paths[0].moves;
        let zs: Vec<f64> = mv.iter().filter_map(|m| m.z).collect();
        // one depth only (no stepdown passes), cut down at the start, back at the start before lifting
        assert!(zs.iter().filter(|z| **z < 0.0).all(|z| (*z + 0.4).abs() < 1e-9), "{zs:?}");
        let downs: Vec<_> = mv.iter().filter(|m| m.z.is_some_and(|z| z < 0.0)).collect();
        assert_eq!((downs[0].x, downs[0].y), (Some(6.0), Some(4.0)));
        let last_cut = mv.iter().rev().find(|m| m.kind == crate::job::MoveType::Linear).unwrap();
        assert_eq!((last_cut.x, last_cut.y), (Some(6.0), Some(4.0)));
        assert!(mv.iter().any(|m| m.y == Some(4.5)));
    }

    use super::*;

    #[test]
    fn spread_tabs_slide_off_corners() {
        // the cutter path round a 4 × 1 rectangle: corners rounded over a 0.125 radius, as an outside cut makes them
        let mut path = Vec::new();
        let r = 0.125;
        for (cx, cy, a0) in [(4.0, 0.0, -90.0f64), (4.0, 1.0, 0.0), (0.0, 1.0, 90.0), (0.0, 0.0, 180.0)] {
            for k in 0..=8 {
                let a = (a0 + 90.0 * k as f64 / 8.0).to_radians();
                path.push(pt(cx + r * a.cos(), cy + r * a.sin()));
            }
        }
        path.push(path[0]);
        let lens = lengths(&path);
        let l = *lens.last().unwrap();
        let corners = corner_stations(&path, &lens, 0.25);
        assert_eq!(corners.len(), 4, "{corners:?}");
        // a tab centred on a corner moves until its span (± 0.3) is clear of it; one on a straight run stays
        let c = off_corners(corners[1], &corners, 0.3, 1.0, l, true);
        assert!(corners.iter().all(|&k| (c - k).abs().min(l - (c - k).abs()) >= 0.3 - 1e-9), "{c} {corners:?}");
        let mid = (corners[0] + corners[1]) / 2.0;
        if (corners[1] - corners[0]) > 1.0 {
            assert_eq!(off_corners(mid, &corners, 0.3, 1.0, l, true), mid);
        }
    }
}

#[cfg(test)]
mod stepdown_guard {
    use super::*;
    use crate::document::{Material, Op, OpType, Side, Tool};

    /// A bit whose stepdown was edited to 0 (or a project file saying so) froze the app: every toolpath type now
    /// falls back to half the bit's width.
    #[test]
    fn a_stepdown_of_zero_cuts_in_a_few_passes() {
        let tool = Tool { diameter: 0.25, stepdown: 0.0, feed_xy: 100.0, feed_z: 30.0, ..Default::default() };
        let m = Material::default();
        let sq = [crate::geom::make_rect(1.0, 1.0, 3.0, 3.0)];
        for kind in [OpType::Profile, OpType::Pocket, OpType::Bore] {
            let op = Op { kind, name: "Z".into(), depth: 0.5, side: Side::Outside, ..Default::default() };
            let moves: usize = generate(&op, &tool, &sq, &m, None).paths.iter().map(|p| p.moves.len()).sum();
            assert!(moves > 0 && moves < 50_000, "{kind:?}: {moves} moves");
        }
        assert_eq!(step_down(0.0, &tool), 0.125);
        assert_eq!(passes_for(0.5, 0.0), 1);
        assert_eq!(passes_for(f64::INFINITY, 0.1), 1);
    }
}


#[cfg(test)]
mod chip_thinning_tests {
    use super::*;
    use crate::document::MachineLimits;
    #[test]
    fn thin_cuts_feed_faster_but_never_past_the_cap_or_the_machine() {
        let m = Material::default();
        assert!((chip_thinning(0.5, 0.5, 100.0, &m) - 100.0).abs() < 1e-9); // half width: no thinning
        let f = chip_thinning(0.06, 0.5, 100.0, &m); // 12 %
        assert!(f > 140.0 && f <= 150.0, "{f}");
        let lim = Material { machine: Some(MachineLimits { feed_xy: 120.0, ..Default::default() }), ..Default::default() };
        assert_eq!(chip_thinning(0.06, 0.5, 100.0, &lim), 120.0);
    }
}

#[cfg(test)]
mod skel_walk_tests {
    use super::*;

    /// Error log 2026-12-11: a V-carve of a big drawing stopped the web app with "Maximum call stack size exceeded";
    /// the walk went one call deeper per junction. 300,000 junctions in a row must be walked, each piece once.
    #[test]
    fn a_skeleton_hundreds_of_thousands_of_junctions_deep_is_walked_without_running_out_of_stack() {
        let n = 300_000;
        let at = |i: usize| SkelPt { p: pt(i as f64 * 0.01, 0.0), r: 0.05 };
        let skeleton: Vec<Vec<SkelPt>> = (0..n).map(|i| vec![at(i), at(i + 1)]).collect();
        let mut adj: HashMap<Key, Vec<usize>> = HashMap::new();
        for (i, ch) in skeleton.iter().enumerate() {
            adj.entry(key(ch[0].p)).or_default().push(i);
            adj.entry(key(ch[1].p)).or_default().push(i);
        }
        let start = skeleton[0][0].p;
        let mut w = SkelWalk { skeleton: &skeleton, adj, done: vec![false; n], max_depth: 0.25, start: 0.0, tan_half: 1.0, cur: start };
        let mut tp = Toolpath::default();
        w.walk(&mut tp, start, false);
        assert!(w.done.iter().all(|&d| d));
        assert!(!tp.moves.is_empty());
        assert_eq!(key(last_xy(&tp, start)), key(skeleton[n - 1][1].p), "the cut ends at the far end");
    }
}
