// "Seest thou a man diligent in his business? he shall stand before kings." Proverbs 22:29 (KJV)
//! Template-driven post-processors (C++ `post/postdef.*`). A [`PostDef`] describes a controller's dialect;
//! [`post_jobs`] renders Jobs with it. Checked byte for byte against the C++ output in tests/golden_cpp.rs.
//!
//! Placeholders in templates: {FILENAME} {DATE} {TIME} {TOOLNAME} {TOOLNUM} {TOOLNUM3} (three digits) {RPM} {FEEDXY} {FEEDZ} {SAFEZ} {ZZERO}
//! {XH} {YH} {ZH} (home) {XLENGTH} {YLENGTH} {ZLENGTH} (board)
//! {MATERIAL} {UNITS} {PATHNAME} {XMIN} {XMAX} {YMIN} {YMAX} {ZMIN} {ZMAX} {N} (line number) and in move templates
//! {X} {Y} {Z} {I} {J} {F} (axis letter + number; omitted when absent) or {x} {y} {z} {i} {j} {f} (bare numbers,
//! always emitted; ShopBot style).
//!
//! SAFETY (user rule): every file ends with the spindle off and every tool change stops it first, for every post.
//! [`post_jobs`] enforces it via [`spindle_safe_footer`] / [`spindle_safe_tool_change`]; never bypass them.

use std::collections::{BTreeMap, HashMap};
use std::f64::consts::PI;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::geom::{dist, pt, Pt, Rect};
use crate::job::{Job, Move, MoveType};
use crate::wincnc::{num, post_wincnc};

/// Same fields and JSON keys as the C++ struct (user posts are saved as this JSON).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PostDef {
    pub id: String,
    pub name: String,
    /// for searching: e.g. "GRBL"
    pub controller: String,
    /// for searching: e.g. "Shapeoko, X-Carve, Longmill"
    pub machines: String,
    pub extension: String,
    /// output units (jobs are always inches internally; mm posts convert)
    pub inches: bool,
    /// a plasma table's style: firecontrol | qtplasmac | mach | grblhal (written by `plasma::post`, where the torch
    /// rule lives); empty = a router post. JSON "plasma" only on plasma posts
    #[serde(skip_serializing_if = "String::is_empty")]
    pub plasma: String,
    pub decimals: i32,
    /// false: arcs are written as short lines
    pub arcs: bool,
    /// split arcs beyond this
    pub max_arc_sweep_deg: f64,
    /// {} = text; "" = no comments
    pub comment: String,
    /// once per file
    pub header: String,
    /// between tools in a combined file; empty = one file per tool
    pub tool_change: String,
    /// before each toolpath
    pub path_start: String,
    /// after each toolpath
    pub path_end: String,
    pub footer: String,
    pub rapid: String,
    pub linear: String,
    #[serde(rename = "arcCW")]
    pub arc_cw: String,
    #[serde(rename = "arcCCW")]
    pub arc_ccw: String,
    /// emitted on its own when the feed changes (WinCNC "F{f} XY"); then {F} in moves is dropped
    pub feed_change: String,
    /// Z-only feed move (Vectric PLUNGE_MOVE); empty = linear
    pub plunge: String,
    /// Z-only rapid up (Vectric RETRACT_MOVE); empty = rapid
    pub retract: String,
    /// first feed move after a rapid (Vectric FIRST_FEED_MOVE); empty = linear
    pub first_linear: String,
    /// char pairs applied to names in the output, Vectric SUBSTITUTE ("({)}" = ( -> {, ) -> })
    pub substitute: String,
    /// digits after the point for {F}/{f}/{FEEDXY}/{FEEDZ}
    pub feed_decimals: i32,
    /// what a feed in the post's units per MINUTE is multiplied by before it is written: 1/60 for controls that
    /// take units per second (ShopBot MS, Vectric posts with a 0.0166 rate multiplier)
    #[serde(skip_serializing_if = "is_one")]
    pub feed_scale: f64,
    /// what X, Y, Z (and I / J, the bounds, home and lift heights) are multiplied by after the unit: machine steps
    /// (Roland RML: 100 = hundredths of a mm, HPGL: 40, isel: 1000 = micrometres) or a flipped axis (-1)
    #[serde(skip_serializing_if = "all_one")]
    pub axis_scale: [f64; 3],
    /// {N} in templates = running line number
    pub line_number_start: i32,
    pub line_number_step: i32,
    /// omit unchanged axes in {X}{Y}{Z}
    pub modal_axes: bool,
    pub crlf: bool,
    /// {SAFEZ} in the post's units when set; unset = the job's lift height (Job Setup)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safe_z: Option<f64>,
    /// home position {XH} {YH} {ZH} in the post's units; unset = 0, 0 and {SAFEZ}
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_z: Option<f64>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's signature
fn is_one(v: &f64) -> bool {
    (*v - 1.0).abs() < 1e-12
}
#[allow(clippy::trivially_copy_pass_by_ref)] // serde's signature
fn all_one(v: &[f64; 3]) -> bool {
    v.iter().all(is_one)
}

impl Default for PostDef {
    fn default() -> Self {
        PostDef {
            id: String::new(),
            name: String::new(),
            controller: String::new(),
            machines: String::new(),
            extension: "nc".into(),
            inches: true,
            plasma: String::new(),
            decimals: 4,
            arcs: true,
            max_arc_sweep_deg: 180.0,
            comment: "({})".into(),
            header: String::new(),
            tool_change: String::new(),
            path_start: String::new(),
            path_end: String::new(),
            footer: String::new(),
            rapid: "G0 {X} {Y} {Z}".into(),
            linear: "G1 {X} {Y} {Z} {F}".into(),
            arc_cw: "G2 {X} {Y} {Z} {I} {J} {F}".into(),
            arc_ccw: "G3 {X} {Y} {Z} {I} {J} {F}".into(),
            feed_change: String::new(),
            plunge: String::new(),
            retract: String::new(),
            first_linear: String::new(),
            substitute: String::new(),
            feed_decimals: 0,
            feed_scale: 1.0,
            axis_scale: [1.0; 3],
            line_number_start: 10,
            line_number_step: 10,
            modal_axes: true,
            crlf: false,
            safe_z: None,
            home_x: None,
            home_y: None,
            home_z: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostOutput {
    pub filename: String,
    pub text: String,
}

fn fmt(v: f64, dec: i32) -> String {
    num(v, dec.max(0) as usize)
}

/// std::getline semantics: split on '\n', no empty piece after a trailing newline, '\r' kept.
fn getlines(s: &str) -> impl Iterator<Item = &str> {
    s.strip_suffix('\n').map_or((!s.is_empty()).then_some(s), Some).into_iter().flat_map(|t| t.split('\n'))
}

/// collapse runs of spaces left by omitted placeholders
fn trim_spaces(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut sp = false;
    for c in s.chars() {
        if c == ' ' {
            if !sp && !o.is_empty() {
                o.push(' ');
            }
            sp = true;
        } else {
            o.push(c);
            sp = false;
        }
    }
    while o.ends_with(' ') {
        o.pop();
    }
    o
}

/// Vectric SUBSTITUTE pairs, e.g. "({)}" so names can't close a comment (byte pairs, like C++)
fn substituted(d: &PostDef, s: &str) -> String {
    let sub = d.substitute.as_bytes();
    let mut b = s.as_bytes().to_vec();
    for p in sub.as_chunks::<2>().0 {
        for c in b.iter_mut() {
            if *c == p[0] {
                *c = p[1];
            }
        }
    }
    String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// {N} -> running line number, in output order
pub fn number_lines(out: &str, d: &PostDef) -> String {
    let mut n = i64::from(d.line_number_start);
    let mut parts = out.split("{N}");
    let mut o = parts.next().unwrap_or("").to_string();
    for p in parts {
        o += &n.to_string();
        o += p;
        n += i64::from(d.line_number_step);
    }
    o
}

struct Ctx<'a> {
    def: &'a PostDef,
    scale: f64, // inches -> output units
    vars: BTreeMap<String, String>, // sorted like the C++ std::map: expansion order matters when values hold braces
    x: Option<f64>, // last emitted
    y: Option<f64>,
    z: Option<f64>,
    f: Option<f64>,
    after_rapid: bool,
    /// rotary job: Y carries A-axis degrees, never scaled to mm
    a_axis: bool,
}

impl Ctx<'_> {
    fn expand(&self, tpl: &str) -> String {
        let mut s = tpl.to_string();
        for (k, v) in &self.vars {
            s = s.replace(&format!("{{{k}}}"), v);
        }
        s
    }
    fn set(&mut self, k: &str, v: String) {
        self.vars.insert(k.into(), v);
    }
    fn nl(&self) -> &'static str {
        if self.def.crlf { "\r\n" } else { "\n" }
    }
    fn emit_lines(&self, out: &mut String, tpl: &str) {
        if tpl.is_empty() {
            return;
        }
        let s = self.expand(tpl);
        for l in getlines(&s) {
            out.push_str(l);
            out.push_str(self.nl());
        }
    }
    fn axis_tok(&self, letter: &str, v: Option<f64>, last: Option<f64>, force: bool) -> String {
        let Some(v) = v else { return String::new() };
        if self.def.modal_axes && !force && last.is_some_and(|l| (l - v).abs() < 1e-12) {
            return String::new();
        }
        let a = self.def.axis_scale;
        let k = match letter {
            "Y" if self.a_axis => 1.0,
            "X" => self.scale * a[0],
            "Y" => self.scale * a[1],
            _ => self.scale * a[2],
        };
        format!("{letter}{}", fmt(v * k, self.def.decimals))
    }
}

/// arcs -> lines when the post can't take them, or arcs split when the sweep is too large
pub(crate) fn linearize(m: &Move, from: Pt, max_sweep_deg: f64, allow_arcs: bool) -> Vec<Move> {
    linearize_step(m, from, max_sweep_deg, allow_arcs, 5.0)
}

/// `linearize` with the angle of each straight piece given (5° for posts without arcs; finer for big arcs that must
/// stay true, as when a tiled export cuts them at a tile edge)
pub(crate) fn linearize_step(m: &Move, from: Pt, max_sweep_deg: f64, allow_arcs: bool, step_deg: f64) -> Vec<Move> {
    let ctr = from + pt(m.i, m.j);
    let to = pt(m.x.unwrap_or(from.x), m.y.unwrap_or(from.y));
    let r = dist(ctr, from);
    let a0 = (from.y - ctr.y).atan2(from.x - ctr.x);
    let a1 = (to.y - ctr.y).atan2(to.x - ctr.x);
    let mut sweep = a1 - a0;
    let ccw = m.kind == MoveType::ArcCcw;
    if ccw && sweep <= 1e-12 {
        sweep += 2.0 * PI;
    }
    if !ccw && sweep >= -1e-12 {
        sweep -= 2.0 * PI;
    }
    let mut out = Vec::new();
    if allow_arcs {
        let parts = ((sweep.abs() * 180.0 / PI / max_sweep_deg - 1e-9).ceil() as i32).max(1);
        for k in 1..=parts {
            let a = a0 + sweep * f64::from(k) / f64::from(parts);
            let ap = a0 + sweep * f64::from(k - 1) / f64::from(parts);
            let p = pt(ctr.x + r * a.cos(), ctr.y + r * a.sin());
            let pp = pt(ctr.x + r * ap.cos(), ctr.y + r * ap.sin());
            let mut mm = *m;
            mm.x = Some(p.x);
            mm.y = Some(p.y);
            mm.i = ctr.x - pp.x;
            mm.j = ctr.y - pp.y;
            if k == parts {
                mm.x = Some(to.x);
                mm.y = Some(to.y);
            }
            out.push(mm);
        }
        return out;
    }
    let n = ((sweep.abs() / (step_deg.clamp(0.05, 5.0) * PI / 180.0)).ceil() as i32).max(2);
    for k in 1..=n {
        let a = a0 + sweep * f64::from(k) / f64::from(n);
        let mut mm = Move { kind: MoveType::Linear, x: Some(ctr.x + r * a.cos()), y: Some(ctr.y + r * a.sin()), z: m.z, ..Default::default() };
        if k == n {
            mm.x = Some(to.x);
            mm.y = Some(to.y);
        }
        out.push(mm);
    }
    out
}

fn emit_move(out: &mut String, c: &mut Ctx, m: &Move, feed_xy: f64, feed_z: f64) {
    let d = c.def;
    let arc = matches!(m.kind, MoveType::ArcCw | MoveType::ArcCcw);
    let same = |a: Option<f64>, b: Option<f64>| a.is_none_or(|a| b.is_some_and(|b| (a - b).abs() < 1e-9));
    // plunge / retract: only Z moves
    let z_only = m.z.is_some() && same(m.x, c.x) && same(m.y, c.y) && !c.z.zip(m.z).is_some_and(|(cz, mz)| (mz - cz).abs() < 1e-9);
    let feed = if z_only { feed_z } else { feed_xy };
    let mut tpl = match m.kind {
        MoveType::Rapid => &d.rapid,
        MoveType::Linear => &d.linear,
        MoveType::ArcCw => &d.arc_cw,
        MoveType::ArcCcw => &d.arc_ccw,
    };
    if z_only && m.kind == MoveType::Linear && !d.plunge.is_empty() {
        tpl = &d.plunge;
    }
    if z_only && m.kind == MoveType::Rapid && !d.retract.is_empty() && c.z.zip(m.z).is_some_and(|(cz, mz)| mz > cz) {
        tpl = &d.retract;
    }
    if m.kind == MoveType::Linear && c.after_rapid && !d.first_linear.is_empty() {
        tpl = &d.first_linear;
    }
    let feed_changed = m.kind != MoveType::Rapid && c.f.is_none_or(|f| (f - feed).abs() > 1e-9);
    if feed_changed && !d.feed_change.is_empty() {
        c.set("f", fmt(feed * c.scale * d.feed_scale, d.feed_decimals));
        c.set("F", format!("F{}", fmt(feed * c.scale * d.feed_scale, d.feed_decimals)));
        c.emit_lines(out, &d.feed_change);
    }
    let sc = c.scale;
    let mut s = c.expand(tpl);
    s = s.replace("{X}", &c.axis_tok("X", m.x, c.x, arc));
    s = s.replace("{Y}", &c.axis_tok("Y", m.y, c.y, arc));
    s = s.replace("{Z}", &c.axis_tok("Z", m.z, c.z, false));
    let [ax, ay, az] = d.axis_scale;
    s = s.replace("{I}", &if arc { format!("I{}", fmt(m.i * sc * ax, d.decimals)) } else { String::new() });
    s = s.replace("{J}", &if arc { format!("J{}", fmt(m.j * sc * ay, d.decimals)) } else { String::new() });
    let fword = if m.kind != MoveType::Rapid && feed_changed && d.feed_change.is_empty() { format!("F{}", fmt(feed * sc * d.feed_scale, d.feed_decimals)) } else { String::new() };
    s = s.replace("{F}", &fword);
    s = s.replace("{x}", &fmt(m.x.or(c.x).unwrap_or(0.0) * sc * ax, d.decimals));
    s = s.replace("{y}", &fmt(m.y.or(c.y).unwrap_or(0.0) * if c.a_axis { 1.0 } else { sc * ay }, d.decimals));
    s = s.replace("{z}", &fmt(m.z.or(c.z).unwrap_or(0.0) * sc * az, d.decimals));
    s = s.replace("{i}", &fmt(m.i * sc * ax, d.decimals));
    s = s.replace("{j}", &fmt(m.j * sc * ay, d.decimals));
    s = s.replace("{f}", &fmt(feed * sc * d.feed_scale, d.feed_decimals));
    let s = trim_spaces(&s);
    if !s.is_empty() {
        // move templates may span lines (Vectric blocks); emit_lines expands again, like C++
        c.emit_lines(out, &s);
    }
    if m.x.is_some() {
        c.x = m.x;
    }
    if m.y.is_some() {
        c.y = m.y;
    }
    if m.z.is_some() {
        c.z = m.z;
    }
    if m.kind != MoveType::Rapid {
        c.f = Some(feed);
    }
    c.after_rapid = m.kind == MoveType::Rapid;
}

fn emit_job(out: &mut String, c: &mut Ctx, job: &Job, tool_num: i32) {
    let d = c.def;
    c.set("TOOLNAME", substituted(d, &job.tool));
    c.set("TOOLNUM", tool_num.to_string());
    c.set("TOOLNUM3", format!("{tool_num:03}"));
    c.set("RPM", job.rpm.to_string());
    c.set("ZZERO", job.z_zero.clone());
    c.set("MATERIAL", job.material.clone());
    for tp in &job.toolpaths {
        let sc = c.scale;
        c.set("PATHNAME", substituted(d, &tp.name));
        c.set("FEEDXY", fmt(tp.feed_xy * sc * d.feed_scale, d.feed_decimals));
        c.set("FEEDZ", fmt(tp.feed_z * sc * d.feed_scale, d.feed_decimals));
        let mut b = Rect::default();
        let mut z: Option<(f64, f64)> = None;
        for m in &tp.moves {
            if let (Some(x), Some(y)) = (m.x, m.y) {
                b.add(pt(x, y));
            }
            if let Some(mz) = m.z {
                z = Some(z.map_or((mz, mz), |(lo, hi)| (lo.min(mz), hi.max(mz))));
            }
        }
        let (zmin, zmax) = z.unwrap_or((0.0, 0.0));
        let e = b.is_empty();
        let [ax, ay, az] = d.axis_scale;
        let bx = |v: f64, a: f64| fmt(if e { 0.0 } else { v * sc * a }, d.decimals);
        c.set("XMIN", bx(b.x0, ax));
        c.set("XMAX", bx(b.x1, ax));
        c.set("YMIN", bx(b.y0, ay));
        c.set("YMAX", bx(b.y1, ay));
        c.set("ZMIN", fmt(zmin * sc * az, d.decimals));
        c.set("ZMAX", fmt(zmax * sc * az, d.decimals));
        c.emit_lines(out, &d.path_start);
        c.f = None; // force a feed word at the start of each path
        let mut cur = pt(c.x.unwrap_or(0.0), c.y.unwrap_or(0.0));
        // cutter compensation: on at the first straight cutting move after each plunge, off before each rapid
        let comp = tp.comp != 0 && knows_comp(d);
        let mut comp_on = false;
        for m in &tp.moves {
            if comp {
                let xy = m.x.is_some_and(|x| (x - cur.x).abs() > 1e-9) || m.y.is_some_and(|y| (y - cur.y).abs() > 1e-9);
                if comp_on && m.kind == MoveType::Rapid {
                    c.emit_lines(out, "G40\n");
                    comp_on = false;
                } else if !comp_on && m.kind == MoveType::Linear && xy {
                    c.emit_lines(out, &format!("G{} D{{TOOLNUM}}\n", tp.comp));
                    comp_on = true;
                }
            }
            if matches!(m.kind, MoveType::ArcCw | MoveType::ArcCcw) {
                for mm in linearize(m, cur, d.max_arc_sweep_deg, d.arcs) {
                    emit_move(out, c, &mm, tp.feed_xy, tp.feed_z);
                    cur = pt(mm.x.unwrap_or(cur.x), mm.y.unwrap_or(cur.y));
                }
            } else {
                emit_move(out, c, m, tp.feed_xy, tp.feed_z);
                cur = pt(m.x.unwrap_or(cur.x), m.y.unwrap_or(cur.y));
            }
        }
        if comp_on {
            c.emit_lines(out, "G40\n");
        }
        c.emit_lines(out, &d.path_end);
    }
}

/// Posts that cancel cutter compensation in their header (G40: the Mach / LinuxCNC / Fanuc-style families) can write
/// G41 / G42; GRBL, WinCNC's exact writer, ShopBot and the rest leave it out.
pub fn knows_comp(d: &PostDef) -> bool {
    d.header.contains("G40")
}

/// header notes as comments in the post's style ("({})", "[{}]", ";{}"...); posts without comments skip them
fn emit_notes(out: &mut String, def: &PostDef, notes: &[String]) {
    let Some(at) = def.comment.find("{}") else { return };
    for n in notes {
        out.push_str(&def.comment[..at]);
        out.push_str(&substituted(def, n));
        out.push_str(&def.comment[at + 2..]);
        out.push_str(if def.crlf { "\r\n" } else { "\n" });
    }
}

fn c_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Does `l` contain one of `words` (case-insensitive) as a whole token: preceded by start/whitespace/`;` (when
/// `anywhere`, else only by leading whitespace) and followed by end/whitespace(/`;` when `semi`)?
/// Stands in for the C++ regexes (no regex dependency).
fn has_word(l: &str, words: &[&str], anywhere: bool, semi: bool) -> bool {
    let b = l.as_bytes();
    let starts: Vec<usize> = if anywhere {
        (0..=b.len()).filter(|&p| p == 0 || c_space(b[p - 1]) || b[p - 1] == b';').collect()
    } else {
        vec![b.iter().position(|&c| !c_space(c)).unwrap_or(b.len())]
    };
    let term = |p: usize| p == b.len() || c_space(b[p]) || (semi && b[p] == b';');
    starts.into_iter().any(|p| {
        words.iter().any(|w| b.len() >= p + w.len() && b[p..p + w.len()].eq_ignore_ascii_case(w.as_bytes()) && term(p + w.len()))
            || (anywhere && shopbot_off(b, p).is_some_and(term))
    })
}

/// `SO,\s*\d+,\s*0` at p (ShopBot output off): returns the end
fn shopbot_off(b: &[u8], p: usize) -> Option<usize> {
    let mut k = p;
    if !b.get(k..k + 3)?.eq_ignore_ascii_case(b"SO,") {
        return None;
    }
    k += 3;
    while b.get(k).is_some_and(|&c| c_space(c)) {
        k += 1;
    }
    let d0 = k;
    while b.get(k).is_some_and(u8::is_ascii_digit) {
        k += 1;
    }
    if k == d0 || b.get(k) != Some(&b',') {
        return None;
    }
    k += 1;
    while b.get(k).is_some_and(|&c| c_space(c)) {
        k += 1;
    }
    (b.get(k) == Some(&b'0')).then_some(k + 1)
}

/// spindle off: M5 / M05 (any G-code), C7 (ShopBot), SO,n,0 (ShopBot output off), !MC0 (Roland)
fn spindle_off(l: &str) -> bool {
    has_word(l, &["M5", "M05", "C7", "!MC0"], true, true) || kosy_spindle(l) == Some(false)
}

/// KOSY / nccad switch the spindle with an output: "M10 O6.1" on, "M10 O6.0" off.
fn kosy_spindle(l: &str) -> Option<bool> {
    let u = l.to_ascii_uppercase();
    let w: Vec<&str> = u.split_whitespace().collect();
    w.windows(2).find(|p| p[0] == "M10" && (p[1] == "O6.0" || p[1] == "O6.1")).map(|p| p[1] == "O6.1")
}

/// Safety: every file must end with the spindle off. A footer without a spindle-off command (user .json / Vectric
/// .pp posts) gets "M5" before its program end (M30/M2/%/END), or at the end.
pub fn spindle_safe_footer(footer: &str) -> String {
    safe_footer(footer, false)
}

/// MultiCam controls start the spindle with M12 and stop it with M22 (Vectric's MultiCam posts); a post is taken for
/// one when its header or tool change starts the spindle with M12. Elsewhere M12 / M22 mean other things.
fn multicam(def: &PostDef) -> bool {
    [&def.header, &def.tool_change].iter().any(|b| getlines(b).any(|l| has_word(l, &["M12"], true, true)))
}

fn safe_footer(footer: &str, mc: bool) -> String {
    if getlines(footer).any(|l| spindle_off(l) || (mc && has_word(l, &["M22"], true, true))) {
        return footer.to_string();
    }
    let mut out = String::new();
    let mut added = false;
    for l in getlines(footer) {
        if !added && has_word(l, &["M30", "M030", "M2", "M02", "%", "END"], false, false) {
            out += if mc { "M22\n" } else { "M5\n" };
            added = true;
        }
        out += l;
        out += "\n";
    }
    if !added {
        out += if mc { "M22\n" } else { "M5\n" };
    }
    out
}

/// Safety: the spindle stops before every tool change (a user post's change block without M5 gets one first).
pub fn spindle_safe_tool_change(block: &str) -> String {
    safe_tool_change(block, false)
}
fn safe_tool_change(block: &str, mc: bool) -> String {
    if safe_footer(block, mc) == block { block.to_string() } else { format!("{}\n{block}", if mc { "M22" } else { "M5" }) }
}

/// Does this block of post lines move Z (a lift before the first sideways move)? Comments are not counted.
fn lifts_z(block: &str) -> bool {
    block.lines().any(|l| {
        let mut t = String::new();
        let mut depth = 0;
        for ch in l.split(';').next().unwrap_or("").chars() {
            match ch {
                '(' | '[' => depth += 1,
                ')' | ']' => depth -= 1,
                _ if depth == 0 => t.push(ch),
                _ => {}
            }
        }
        let t = t.replace("{ZZERO}", "");
        t.char_indices().any(|(i, c)| c == 'Z' && t[i + 1..].starts_with(|n: char| n.is_ascii_digit() || n == '-' || n == '{' || n == '.'))
    })
}

/// A file's first move goes sideways at whatever height the bit is, then down from the lift height (VCarve's own
/// order, safe where the header lifts first, as WinCNC's G53 Z0 does). When nothing before it lifts Z, the lift
/// comes first (inbox #264: an Estlcam file rapided sideways before raising Z).
fn lift_first<'a>(j: &'a Job, before: &str) -> std::borrow::Cow<'a, Job> {
    let starts_sideways = j.toolpaths.first().is_some_and(|t| {
        t.moves.len() >= 2 && t.moves[0].kind == MoveType::Rapid && t.moves[0].z.is_none() && t.moves[1].kind == MoveType::Rapid && t.moves[1].x.is_none() && t.moves[1].y.is_none() && t.moves[1].z.is_some()
    });
    if !starts_sideways || lifts_z(before) {
        return std::borrow::Cow::Borrowed(j);
    }
    let mut j = j.clone();
    j.toolpaths[0].moves.swap(0, 1);
    std::borrow::Cow::Owned(j)
}

/// Renders one or more files. With `tool_change` empty: one file per job (tool). Otherwise a single combined file.
pub fn post_jobs(jobs: &[Job], def: &PostDef) -> Vec<PostOutput> {
    // plasma: a torch's job is never written by the router templates (they hold the spindle on across rapids), and
    // a plasma style never writes a router bit's job
    if !def.plasma.is_empty() {
        return crate::plasma::post(jobs, def);
    }
    if jobs.iter().any(|j| j.plasma.is_some()) {
        // a router post with a torch among the bits: the bits' jobs as usual, the torch's in the plain plasma style
        let (torch, bits): (Vec<Job>, Vec<Job>) = jobs.iter().cloned().partition(|j| j.plasma.is_some());
        let bit_files = if bits.is_empty() { Vec::new() } else { post_jobs(&bits, def) };
        let torch_files = crate::plasma::post(&torch, def);
        if bit_files.len() != bits.len() {
            // a tool-change post put the bits in one file: the torch's files follow it
            return bit_files.into_iter().chain(torch_files).collect();
        }
        // a file per job, in the jobs' own order (the export plan and the setup sheet pair them by position)
        let (mut b, mut t) = (bit_files.into_iter(), torch_files.into_iter());
        return jobs.iter().filter_map(|j| if j.plasma.is_some() { t.next() } else { b.next() }).collect();
    }
    let mut outs = render_jobs(jobs, def);
    // a bit at 0 RPM (drag knife) never turns the spindle on: its file loses every spindle-on line (the spindle-off
    // at the end stays). A combined tool-change file only when every job in it is at 0 RPM.
    let combined = outs.len() != jobs.len();
    for (k, o) in outs.iter_mut().enumerate() {
        let still = if combined { jobs.iter().all(|j| j.rpm <= 0) } else { jobs.get(k).is_some_and(|j| j.rpm <= 0) };
        if still {
            let mc = multicam(def);
            o.text = o.text.split_inclusive('\n').filter(|l| !spindle_on(l) && !(mc && has_word(l, &["M12"], true, true))).collect();
        }
        // rotary: the Y words carry A-axis degrees (cam::wrap_jobs); written as A
        if let Some(j) = jobs.first().filter(|j| j.a_axis) {
            o.text = o.text.split_inclusive('\n').map(|l| y_to_a(l, j.a_along_y)).collect();
        }
        if let Some(f) = jobs.first().map(|j| j.fixture).filter(|f| (54..=59).contains(f)) {
            o.text = with_fixture(&o.text, f);
        }
    }
    outs
}

/// The file in work offset G`f` (54..=59): every G54..G59 word the post writes becomes it; a post that writes
/// none gets a line of its own before the first move.
fn with_fixture(text: &str, f: u8) -> String {
    let want = format!("G{f}");
    let words = ["G54", "G55", "G56", "G57", "G58", "G59"];
    let mut found = false;
    let mut out: String = text
        .split_inclusive('\n')
        .map(|l| {
            if !has_word(l, &words, true, true) {
                return l.to_string();
            }
            found = true;
            // replace whole words only, outside comments
            let b = l.as_bytes();
            let mut s: Vec<u8> = Vec::with_capacity(l.len());
            let (mut i, mut comment) = (0, false);
            while i < b.len() {
                match b[i] {
                    b'(' | b'[' | b';' => comment = true,
                    b')' | b']' => comment = false,
                    _ => {}
                }
                let start = i == 0 || !b[i - 1].is_ascii_alphanumeric();
                if !comment && start && i + 3 <= b.len() && words.iter().any(|w| b[i..i + 3].eq_ignore_ascii_case(w.as_bytes())) && b.get(i + 3).is_none_or(|c| !c.is_ascii_alphanumeric() && *c != b'.') {
                    s.extend_from_slice(want.as_bytes());
                    i += 3;
                    continue;
                }
                s.push(b[i]);
                i += 1;
            }
            String::from_utf8_lossy(&s).into_owned()
        })
        .collect();
    if !found {
        // before the first line that moves (G0 / G1 / G2 / G3 or a bare axis word), else at the top
        let moves = |l: &str| has_word(l, &["G0", "G00", "G1", "G01", "G2", "G02", "G3", "G03"], true, true) || l.trim_start().starts_with(['X', 'Y', 'Z', 'x', 'y', 'z']);
        let mut at = 0;
        for l in out.split_inclusive('\n') {
            if moves(l) {
                break;
            }
            at += l.len();
        }
        if at >= out.len() {
            at = 0;
        }
        out.insert_str(at, &format!("{want}\n"));
    }
    out
}

/// "G1 X1.5 Y90.0 Z-0.1" -> "G1 X1.5 A90.0 Z-0.1": a Y axis word (Y then a number, not inside a word or comment
/// text such as "[Y zero]") becomes A; with `along_y` an X axis word becomes Y as well (the axis lies along Y)
fn y_to_a(line: &str, along_y: bool) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut in_comment = false;
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'(' | b'[' | b';' => in_comment = true,
            b')' | b']' => in_comment = false,
            _ => {}
        }
        let word = !in_comment && b.get(i + 1).is_some_and(|n| n.is_ascii_digit() || *n == b'-' || *n == b'+' || *n == b'.') && (i == 0 || !b[i - 1].is_ascii_alphabetic());
        out.push(match c {
            b'Y' | b'y' if word => 'A',
            b'X' | b'x' if word && along_y => 'Y',
            _ => c as char,
        });
    }
    out
}

/// spindle on: M3 / M03 / M4 / M04 (any G-code), C6 (ShopBot), !MC1 (Roland)
fn spindle_on(l: &str) -> bool {
    (has_word(l, &["M3", "M03", "M4", "M04", "C6", "!MC1"], true, true) || kosy_spindle(l) == Some(true)) && !spindle_off(l)
}

fn render_jobs(jobs: &[Job], def: &PostDef) -> Vec<PostOutput> {
    let mut outs = Vec::new();
    if jobs.is_empty() {
        return outs;
    }
    if def.id == "wincnc-single" {
        // byte-exact VCarve-compatible writer
        return jobs.iter().map(|j| PostOutput { filename: format!("{}.{}", j.filename, def.extension), text: post_wincnc(j) }).collect();
    }
    let scale = if def.inches { 1.0 } else { 25.4 };
    let [ax, ay, az] = def.axis_scale;
    let make_ctx = |j: &Job| {
        let safe = def.safe_z.unwrap_or(j.safe_z * scale);
        let vars = [
            ("FILENAME", substituted(def, &j.filename)),
            ("DATE", j.timestamp.clone()),
            ("TIME", j.timestamp.clone()),
            ("UNITS", (if def.inches { "inches" } else { "mm" }).into()),
            ("SAFEZ", fmt(safe * az, def.decimals)),
            ("XH", def.home_x.or(j.home.map(|h| h[0] * scale)).map_or("0".into(), |v| fmt(v * ax, def.decimals))),
            ("YH", def.home_y.or(j.home.map(|h| h[1] * scale)).map_or("0".into(), |v| fmt(v * ay, def.decimals))),
            ("ZH", fmt(def.home_z.unwrap_or(safe) * az, def.decimals)),
            ("XLENGTH", fmt(j.board[0] * scale, def.decimals)),
            ("YLENGTH", fmt(j.board[1] * scale, def.decimals)),
            ("ZLENGTH", fmt(j.board[2] * scale, def.decimals)),
            ("MATERIAL", substituted(def, &j.material)),
            ("TOOLNAME", substituted(def, &j.tool)),
            ("TOOLNUM", j.slot.max(1).to_string()),
            ("TOOLNUM3", format!("{:03}", j.slot.max(1))),
            ("RPM", j.rpm.to_string()),
            ("ZZERO", j.z_zero.clone()),
            ("PATHNAME", String::new()),
            ("FEEDXY", "0".into()),
            ("FEEDZ", "0".into()),
        ];
        Ctx { def, scale, vars: vars.into_iter().map(|(k, v)| (k.to_string(), v)).collect(), x: None, y: None, z: None, f: None, after_rapid: true, a_axis: j.a_axis }
    };
    if def.tool_change.is_empty() {
        for (n, j) in (1..).zip(jobs) {
            let mut c = make_ctx(j);
            let mut out = String::new();
            c.emit_lines(&mut out, &def.header);
            emit_notes(&mut out, def, &j.notes);
            emit_job(&mut out, &mut c, &lift_first(j, &def.header), if j.slot > 0 { j.slot } else { n });
            c.emit_lines(&mut out, &safe_footer(&def.footer, multicam(def)));
            outs.push(PostOutput { filename: format!("{}.{}", j.filename, def.extension), text: number_lines(&out, def) });
        }
    } else {
        let mut c = make_ctx(&jobs[0]);
        let mut out = String::new();
        let mut base = jobs[0].filename.as_str();
        if let Some(us) = base.find('_').filter(|&us| us <= 2) {
            base = &base[us + 1..];
        }
        c.set("FILENAME", base.into());
        c.emit_lines(&mut out, &def.header);
        emit_notes(&mut out, def, &jobs[0].notes);
        let change = safe_tool_change(&def.tool_change, multicam(def));
        for (n, j) in (1..).zip(jobs) {
            c.set("TOOLNAME", substituted(def, &j.tool));
            let num = if j.slot > 0 { j.slot } else { n };
            c.set("TOOLNUM", num.to_string());
            c.set("TOOLNUM3", format!("{num:03}"));
            c.set("RPM", j.rpm.to_string());
            c.emit_lines(&mut out, &change);
            (c.x, c.y, c.z, c.f, c.after_rapid) = (None, None, None, None, true);
            emit_job(&mut out, &mut c, &lift_first(j, &format!("{}\n{change}", def.header)), num);
        }
        c.emit_lines(&mut out, &safe_footer(&def.footer, multicam(def)));
        outs.push(PostOutput { filename: format!("{base}.{}", def.extension), text: number_lines(&out, def) });
    }
    outs
}

/// built-in machine posts (47 checked against the C++ app + the industrial ISO family)
pub fn post_library() -> &'static [PostDef] {
    static LIB: OnceLock<Vec<PostDef>> = OnceLock::new();
    LIB.get_or_init(build_library)
}

/// None if unknown
pub fn find_post(id: &str) -> Option<&'static PostDef> {
    post_library().iter().find(|d| d.id == id)
}

fn build_library() -> Vec<PostDef> {
    let mut v: Vec<PostDef> = Vec::new();
    let base = |id: &str, name: &str, controller: &str, machines: &str, ext: &str| PostDef {
        id: id.into(),
        name: name.into(),
        controller: controller.into(),
        machines: machines.into(),
        extension: ext.into(),
        ..Default::default()
    };
    let grbl_like = |v: &mut Vec<PostDef>, id, name, controller, machines, inch: bool, ext| {
        let mut d = base(id, name, controller, machines, ext);
        d.inches = inch;
        d.decimals = if inch { 4 } else { 3 };
        d.max_arc_sweep_deg = 180.0;
        d.header = format!("({{FILENAME}})\n(Tool: {{TOOLNAME}})\nG90 {} G17 G94\nG54\nM3 S{{RPM}}\nG4 P2\n", if inch { "G20" } else { "G21" });
        d.path_start = "({PATHNAME})\n".into();
        d.footer = "M5\nG0 Z{ZH}\nM30\n".into();
        v.push(d);
    };
    let mach_like = |v: &mut Vec<PostDef>, id, name, controller, machines, inch: bool, atc: bool, ext, retract: &str| {
        let mut d = base(id, name, controller, machines, ext);
        d.inches = inch;
        d.decimals = if inch { 4 } else { 3 };
        d.header = format!("({{FILENAME}})\nG90 {} G17 G40 G49 G80\n", if inch { "G20" } else { "G21" });
        if atc {
            d.tool_change = format!("({{TOOLNAME}})\nM5\n{retract}\nT{{TOOLNUM}} M6\nG43 H{{TOOLNUM}}\nS{{RPM}} M3\n");
        } else {
            d.header += "(Tool: {TOOLNAME})\nT1 M6\nS{RPM} M3\n";
        }
        d.path_start = "({PATHNAME})\n".into();
        d.footer = format!("M5\n{retract}\nM30\n");
        v.push(d);
    };
    const G53: &str = "G53 G0 Z0";
    // ---- WinCNC family (the exact VCarve dialect we validated, plus ATC)
    v.push(PostDef { crlf: true, ..base("wincnc-single", "CAMaster / WinCNC single tool (inch, .tap)", "WinCNC", "CAMaster Stinger, Panther, Cobra; ShopSabre; Legacy", "tap") });
    v.push(PostDef {
        crlf: true,
        comment: "[{}]".into(),
        header: "[{FILENAME}]\n[{DATE}]\nG90 G20\nG53 Z0\n".into(),
        tool_change: "[TOOL: {TOOLNAME}]\nM5\nG53 Z0\nT{TOOLNUM} M6\nS{RPM} M3\nG53 Z0\n".into(),
        path_start: "[TOOLPATH NAME: {PATHNAME}]\n".into(),
        feed_change: "F{f}".into(),
        rapid: "G0 {X} {Y} {Z}".into(),
        linear: "G1 {X} {Y} {Z}".into(),
        arc_cw: "G2 {X} {Y} {Z} {I} {J}".into(),
        arc_ccw: "G3 {X} {Y} {Z} {I} {J}".into(),
        footer: "G53 Z0\nM5\nM30\n".into(),
        ..base("wincnc-atc", "CAMaster / WinCNC ATC (inch, .tap)", "WinCNC", "CAMaster ATC, ShopSabre, Laguna SmartShop MT", "tap")
    });
    // ---- GRBL family
    const GRBL_MACHINES: &str = "Shapeoko, X-Carve, Longmill, Onefinity, Genmitsu, BobsCNC, MillRight, OpenBuilds, Maslow, Nomad";
    grbl_like(&mut v, "grbl-in", "GRBL (inch, .nc)", "GRBL", GRBL_MACHINES, true, "nc");
    grbl_like(&mut v, "grbl-mm", "GRBL (mm, .nc)", "GRBL", GRBL_MACHINES, false, "nc");
    grbl_like(&mut v, "shapeoko-in", "Carbide 3D Shapeoko / Nomad (inch, .nc)", "GRBL", "Shapeoko 3/4/5 Pro, Nomad", true, "nc");
    grbl_like(&mut v, "shapeoko-mm", "Carbide 3D Shapeoko / Nomad (mm, .nc)", "GRBL", "Shapeoko 3/4/5 Pro, Nomad", false, "nc");
    grbl_like(&mut v, "xcarve-in", "Inventables X-Carve (inch, .gcode)", "GRBL", "X-Carve, X-Carve Pro, Carvey (Easel)", true, "gcode");
    grbl_like(&mut v, "xcarve-mm", "Inventables X-Carve (mm, .gcode)", "GRBL", "X-Carve, X-Carve Pro, Carvey (Easel)", false, "gcode");
    grbl_like(&mut v, "longmill-mm", "Sienci LongMill / AltMill (mm, .gcode)", "GRBL / grblHAL", "LongMill MK1/MK2, AltMill", false, "gcode");
    grbl_like(&mut v, "longmill-in", "Sienci LongMill / AltMill (inch, .gcode)", "GRBL / grblHAL", "LongMill MK1/MK2, AltMill", true, "gcode");
    grbl_like(&mut v, "onefinity-in", "Onefinity (inch, .ngc)", "Buildbotics", "Onefinity Woodworker, Journeyman, Foreman, Elite (Masso: see Masso)", true, "ngc");
    grbl_like(&mut v, "onefinity-mm", "Onefinity (mm, .ngc)", "Buildbotics", "Onefinity Woodworker, Journeyman, Foreman", false, "ngc");
    grbl_like(&mut v, "genmitsu-mm", "SainSmart Genmitsu (mm, .nc)", "GRBL", "Genmitsu 3018, 4030, PROVerXL", false, "nc");
    grbl_like(&mut v, "openbuilds-mm", "OpenBuilds BlackBox (mm, .gcode)", "GRBL", "OpenBuilds LEAD, WorkBee, Sphinx", false, "gcode");
    grbl_like(&mut v, "millright-in", "MillRight CNC (inch, .nc)", "GRBL", "MillRight Mega V, Carve King, Power Route", true, "nc");
    grbl_like(&mut v, "bobscnc-in", "BobsCNC (inch, .gcode)", "GRBL", "BobsCNC Evolution, Quantum", true, "gcode");
    grbl_like(&mut v, "maslow-mm", "Maslow CNC (mm, .nc)", "GRBL", "Maslow 4", false, "nc");
    grbl_like(&mut v, "grblhal-mm", "grblHAL (mm, .nc)", "grblHAL", "PrintNC, custom builds", false, "nc");
    grbl_like(&mut v, "foxalien-mm", "FoxAlien (mm, .nc)", "GRBL", "FoxAlien Masuter, Masuter Pro, Masuter 3S, Vasto, XE-PRO", false, "nc");
    grbl_like(&mut v, "foxalien-in", "FoxAlien (inch, .nc)", "GRBL", "FoxAlien Masuter, Masuter Pro, Masuter 3S, Vasto, XE-PRO", true, "nc");
    grbl_like(&mut v, "twotrees-mm", "Two Trees TTC (mm, .nc)", "GRBL", "Two Trees TTC 450, TTC 6050", false, "nc");
    grbl_like(&mut v, "tinyg-mm", "TinyG / g2core (mm, .gcode)", "TinyG / g2core", "Ooznest OX, older Shapeoko 2 and X-Carve conversions, custom builds", false, "gcode");
    grbl_like(&mut v, "smartbench-mm", "Yeti SmartBench (mm, .gcode)", "GRBL", "YetiTool SmartBench", false, "gcode");
    grbl_like(&mut v, "fluidnc-mm", "FluidNC (mm, .nc)", "FluidNC", "custom ESP32 builds", false, "nc");
    // ---- Mach / LinuxCNC family
    mach_like(&mut v, "mach3-in", "Mach3 / Mach4 (inch, .tap)", "Mach3/Mach4", "generic routers", true, false, "tap", G53);
    mach_like(&mut v, "mach3-mm", "Mach3 / Mach4 (mm, .tap)", "Mach3/Mach4", "generic routers", false, false, "tap", G53);
    mach_like(&mut v, "mach3-atc-in", "Mach3 / Mach4 with tool changer (inch, .tap)", "Mach3/Mach4", "ATC routers", true, true, "tap", G53);
    mach_like(&mut v, "avid-in", "Avid CNC / CNC Router Parts (inch, .tap)", "Mach4", "Avid PRO, Benchtop PRO, CRP", true, true, "tap", G53);
    mach_like(&mut v, "avid-mm", "Avid CNC / CNC Router Parts (mm, .tap)", "Mach4", "Avid PRO, Benchtop PRO", false, true, "tap", G53);
    mach_like(&mut v, "linuxcnc-in", "LinuxCNC (inch, .ngc)", "LinuxCNC", "generic, PrintNC", true, true, "ngc", G53);
    mach_like(&mut v, "linuxcnc-mm", "LinuxCNC (mm, .ngc)", "LinuxCNC", "generic, PrintNC", false, true, "ngc", G53);
    mach_like(&mut v, "pathpilot-in", "Tormach PathPilot (inch, .nc)", "PathPilot (LinuxCNC)", "Tormach PCNC, 24R router", true, true, "nc", "G30");
    mach_like(&mut v, "uccnc-in", "UCCNC (inch, .tap)", "UCCNC", "Stepcraft, generic", true, false, "tap", G53);
    mach_like(&mut v, "uccnc-mm", "UCCNC (mm, .tap)", "UCCNC", "Stepcraft, generic", false, false, "tap", G53);
    mach_like(&mut v, "stepcraft-mm", "Stepcraft (UCCNC, mm, .tap)", "UCCNC", "Stepcraft D, M and Q series", false, false, "tap", G53);
    mach_like(&mut v, "stepcraft-in", "Stepcraft (UCCNC, inch, .tap)", "UCCNC", "Stepcraft D, M and Q series", true, false, "tap", G53);
    mach_like(&mut v, "probotix-in", "Probotix (LinuxCNC, inch, .ngc)", "LinuxCNC", "Probotix Asteroid, Comet, Meteor, Nebula, GX", true, false, "ngc", G53);
    mach_like(&mut v, "machmotion-in", "MachMotion (inch, .tap)", "MachMotion (Mach4)", "MachMotion retrofits", true, true, "tap", G53);
    mach_like(&mut v, "mycnc-mm", "myCNC (mm, .nc)", "myCNC", "myCNC ET-series controllers", false, true, "nc", G53);
    mach_like(&mut v, "rosetta-mm", "RosettaCNC (mm, .ngc)", "RosettaCNC", "RosettaCNC boards", false, true, "ngc", G53);
    mach_like(&mut v, "centroid-in", "Centroid Acorn / Oak (inch, .nc)", "Centroid CNC12", "Acorn, Oak, Allin1DC", true, true, "nc", G53);
    mach_like(&mut v, "centroid-mm", "Centroid Acorn / Oak (mm, .nc)", "Centroid CNC12", "Acorn, Oak", false, true, "nc", G53);
    mach_like(&mut v, "masso-in", "Masso G3 / Touch (inch, .nc)", "Masso", "Masso G3, Touch, Onefinity Elite", true, true, "nc", G53);
    mach_like(&mut v, "masso-mm", "Masso G3 / Touch (mm, .nc)", "Masso", "Masso G3, Touch, Onefinity Elite", false, true, "nc", G53);
    // Onefinity Redline controller (RealTime CNC, ticket #61): Vectric's "Onefinity Realtime RTSX" v2 dialect. One
    // file with T / M6 on their own lines, M3 with its S on one line, units in the first line (it starts in mm),
    // CRLF, .ngc, M2 at the end. Arcs are never helical here and at most 180 degrees (the defaults).
    for inch in [true, false] {
        v.push(PostDef {
            inches: inch,
            decimals: if inch { 4 } else { 3 },
            crlf: true,
            header: format!("%\n({{FILENAME}})\nG17 {} G90\nG53 G0 Z0\n", if inch { "G20" } else { "G21" }),
            tool_change: "({TOOLNAME})\nM5\nT{TOOLNUM}\nM6\nG0 Z{SAFEZ}\nM3 S{RPM}\n".into(),
            path_start: "({PATHNAME})\n".into(),
            footer: "M5\nG0 Z{ZH}\nM2\n%\n".into(),
            ..base(
                if inch { "redline-in" } else { "redline-mm" },
                if inch { "Onefinity Redline / RealTime CNC (inch, .ngc)" } else { "Onefinity Redline / RealTime CNC (mm, .ngc)" },
                "RealTime CNC (Redline)",
                "Onefinity Gen 2 Elite, Apprentice, Elite with the Redline controller",
                "ngc",
            )
        });
    }
    mach_like(&mut v, "acorn-laguna-in", "Laguna IQ / Swift (Centroid, inch)", "Centroid", "Laguna IQ, Swift", true, true, "nc", G53);
    mach_like(&mut v, "eding-mm", "Eding CNC (mm, .nc)", "Eding CNC", "generic", false, true, "nc", G53);
    mach_like(&mut v, "planetcnc-mm", "PlanetCNC (mm, .gcode)", "PlanetCNC", "Mekanika, generic", false, false, "gcode", G53);
    // ---- Industrial G-code
    v.push(PostDef {
        decimals: 4,
        header: "%\nO0001 ({FILENAME})\nG20 G17 G40 G49 G80 G90\n".into(),
        tool_change: "({TOOLNAME})\nM5\nG53 G0 Z0\nT{TOOLNUM} M06\nG54 G43 H{TOOLNUM}\nS{RPM} M03\n".into(),
        path_start: "({PATHNAME})\n".into(),
        footer: "M05\nG53 G0 Z0\nM30\n%\n".into(),
        ..base("haas-in", "Haas (inch, .nc)", "Haas", "Haas VF, TM, Mini Mill", "nc")
    });
    v.push(PostDef {
        inches: false,
        decimals: 3,
        header: "%\nO0001 ({FILENAME})\nG21 G17 G40 G49 G80 G90\n".into(),
        tool_change: "({TOOLNAME})\nM5\nG91 G28 Z0\nG90\nT{TOOLNUM} M06\nG54 G43 H{TOOLNUM}\nS{RPM} M03\n".into(),
        path_start: "({PATHNAME})\n".into(),
        footer: "M05\nG91 G28 Z0\nG90\nM30\n%\n".into(),
        ..base("fanuc-mm", "Fanuc generic (mm, .nc)", "Fanuc", "Fanuc-controlled mills", "nc")
    });
    v.push(PostDef {
        inches: false,
        decimals: 3,
        header: "%\n({FILENAME})\nG90 G21 G17 G40 G49\nG54\nS{RPM} M03\n".into(),
        path_start: "({PATHNAME})\n".into(),
        footer: "M05\nG00 Z{ZH}\nM30\n%\n".into(),
        ..base("syntec-mm", "Syntec / Weihong (mm, .nc)", "Syntec, Weihong NcStudio", "Chinese 6090/1325 routers, CanCam", "nc")
    });
    v.push(PostDef {
        inches: false,
        decimals: 3,
        comment: String::new(),
        header: "G90 G21 G17\nS{RPM} M03\n".into(),
        footer: "M05\nG00 Z{ZH}\nM30\n".into(),
        ..base("richauto-mm", "RichAuto DSP A11/B11 (mm, .nc)", "RichAuto DSP", "Axiom, Laguna Swift (DSP), generic 1325 routers", "nc")
    });
    // Next Wave, as Vectric's own Next Wave / CNC Shark posts write it (reference/vectric-postp): lift, speed, M3,
    // then a 5 second wait for the spindle to come up to speed before the first cut; CR LF; M02 at the end.
    v.push(PostDef {
        decimals: 4,
        comment: "({})".into(),
        crlf: true,
        header: "({FILENAME})\nG90\nG20\nG00 Z{ZH}\nS{RPM}\nM3\nG04 P5\n".into(),
        path_start: "({PATHNAME})\n".into(),
        footer: "G00 Z{ZH}\nG00 X{XH} Y{YH}\nM5\nM02\n".into(),
        ..base("nextwave-in", "Next Wave Shark / Piranha (inch, .tap)", "Next Wave", "Shark HD, Piranha", "tap")
    });
    v.push(PostDef {
        inches: false,
        decimals: 3,
        arcs: false,
        header: ";{FILENAME}\nG90\nG21\nM3 S{RPM}\nG4 S2\n".into(),
        comment: ";{}".into(),
        path_start: ";{PATHNAME}\n".into(),
        footer: "M5\nG0 Z{SAFEZ}\nM2\n".into(),
        ..base("marlin-mm", "Marlin CNC (mm, .gcode)", "Marlin", "Snapmaker, converted 3D printers", "gcode")
    });
    v.push(PostDef {
        inches: false,
        decimals: 3,
        header: ";{FILENAME}\nG90\nG21\nM3 S{RPM}\n".into(),
        comment: ";{}".into(),
        path_start: ";{PATHNAME}\n".into(),
        footer: "M5\nG0 Z{SAFEZ}\nM2\n".into(),
        ..base("smoothie-mm", "Smoothieware (mm, .gcode)", "Smoothie", "generic", "gcode")
    });
    // ---- ShopBot (own language)
    let shopbot = |id: &str, name: &str, machines: &str, inch: bool, footer: &str| PostDef {
        inches: inch,
        decimals: if inch { 4 } else { 3 },
        arcs: false,
        comment: "'{}".into(),
        // MS takes units per SECOND (ShopBot's own posts multiply the rates by 0.0166): per minute here ran every
        // cut at the machine's top speed
        feed_scale: 1.0 / 60.0,
        feed_decimals: 2,
        header: "'{FILENAME}\nSA\nTR,{RPM}\nC6\nPAUSE 2\n".into(),
        path_start: "'{PATHNAME}\nMS,{FEEDXY},{FEEDZ}\n".into(),
        rapid: "J3,{x},{y},{z}".into(),
        linear: "M3,{x},{y},{z}".into(),
        modal_axes: false,
        footer: footer.into(),
        ..base(id, name, "ShopBot", machines, "sbp")
    };
    v.push(shopbot("shopbot-in", "ShopBot (inch, .sbp)", "ShopBot PRSalpha, PRSstandard, Desktop", true, "JZ,{ZH}\nC7\nEND\n"));
    v.push(shopbot("shopbot-mm", "ShopBot (mm, .sbp)", "ShopBot", false, "JZ,{ZH}\nC7\nEND\n"));
    // ---- Others
    v.push(PostDef {
        inches: false,
        decimals: 3,
        header: ";{FILENAME}\nG90\nG21\nM3 S{RPM}\nG4 S2\n".into(),
        comment: ";{}".into(),
        path_start: ";{PATHNAME}\n".into(),
        footer: "M5\nG0 Z{SAFEZ}\nM0\n".into(),
        ..base("duet-mm", "Duet RepRapFirmware CNC (mm, .gcode)", "RRF", "Duet-based routers", "gcode")
    });
    // Roland RML-1, as Vectric's own Roland posts write it (reference/vectric-postp): positions in machine steps,
    // speeds per second, "Z x,y,z" for every move, !MC1 / !MC0 spindle on / off, H = home. Was written in plain mm
    // and mm per minute (a hundredth of the size, sixty times the speed) until 2026-11-13.
    // (Vectric's MDX-15 / 20 posts send no spindle words; RML-1's !MC motor control is sent here on both so the
    // spindle-off rule holds)
    let roland = |id: &str, name: &str, machines: &str, steps: f64| PostDef {
        inches: false,
        decimals: 0,
        arcs: false,
        comment: String::new(),
        crlf: true,
        axis_scale: [steps; 3],
        feed_scale: 1.0 / 60.0,
        feed_decimals: 1,
        header: "^DF;\n!MC1;Z {XH},{YH},{ZH};\nV 64;F 64;\n".into(),
        feed_change: "V {f};F {f};".into(),
        rapid: "Z {x},{y},{z};".into(),
        linear: "Z {x},{y},{z};".into(),
        modal_axes: false,
        footer: "!MC0;\nH;\n".into(),
        ..base(id, name, "RML-1", machines, "rol")
    };
    v.push(roland("roland-mm", "Roland RML-1 (MDX-40 / 50 / 540, SRM-20, EGX; .rol)", "Roland MDX-40, MDX-50, MDX-540, SRM-20, EGX engravers", 100.0));
    v.push(roland("roland-modela-mm", "Roland Modela RML-1 (MDX-15 / 20; .rol)", "Roland Modela MDX-15, MDX-20", 40.0));
    // ---- Industrial ISO controllers (Rust only, 2026-10-09; the 47 above are byte-checked against the C++ app).
    // Plain ISO G-code with each controller's units word, comment style and tool call; G0/G1/G2/G3 with I/J
    // relative to the arc start, which all of them accept. Verify a new controller with File ▸ Export Air-Cut Test.
    struct Iso<'a> {
        /// G20/G21 (Fanuc family) or G70/G71 (OSAI, Fagor, Siemens)
        units: (&'a str, &'a str),
        /// "({})" or ";{}"
        comment: &'a str,
        /// tool call; {T} = tool number
        tool: &'a str,
        /// Z to the top before a tool change and at the end
        lift: &'a str,
        /// "%" lines around the program
        percent: bool,
    }
    let iso = |v: &mut Vec<PostDef>, id: &str, name: &str, controller: &str, machines: &str, inch: bool, ext: &str, k: &Iso| {
        let c = |t: &str| k.comment.replace("{}", t);
        let pc = if k.percent { "%\n" } else { "" };
        let tool = k.tool.replace("{T}", "{TOOLNUM}");
        let mut d = base(id, name, controller, machines, ext);
        d.inches = inch;
        d.decimals = if inch { 4 } else { 3 };
        d.comment = k.comment.into();
        d.header = format!("{pc}{}\nG90 {} G17 G40\n", c("{FILENAME}"), if inch { k.units.0 } else { k.units.1 });
        d.tool_change = format!("{}\nM05\n{}\n{tool}\nS{{RPM}} M03\n", c("{TOOLNAME}"), k.lift);
        d.path_start = format!("{}\n", c("{PATHNAME}"));
        d.footer = format!("M05\n{}\nM30\n{pc}", k.lift);
        v.push(d);
    };
    let fanuc = Iso { units: ("G20", "G21"), comment: "({})", tool: "T{T} M06\nG43 H{T}", lift: "G53 G0 Z0", percent: true };
    let osai = Iso { units: ("G70", "G71"), comment: ";{}", tool: "T{T}.{T} M06", lift: "G79 G0 Z0", percent: false };
    let fagor = Iso { units: ("G70", "G71"), comment: ";{}", tool: "T{T} D{T}\nM06", lift: "G53 G0 Z0", percent: false };
    let siemens = Iso { units: ("G70", "G71"), comment: ";{}", tool: "T{T} M6\nD1", lift: "SUPA G0 Z0 D0", percent: false };
    let plain = Iso { units: ("G20", "G21"), comment: "({})", tool: "T{T} M06", lift: "G53 G0 Z0", percent: false };
    let no_atc = Iso { units: ("G20", "G21"), comment: "({})", tool: "T{T} M06", lift: "G0 Z{SAFEZ}", percent: false };
    iso(&mut v, "fanuc-in", "Fanuc generic (inch, .nc)", "Fanuc / LNC", "Fanuc and LNC (Taiwan) controlled routers", true, "nc", &fanuc);
    // Komo's "Router Control Codes - Fanuc" sheet: the tool change is T<head><pocket, 3 digits> M6 on one line (after
    // M5 and a safe Z), the head is then called by its own T code alone on a line (T101 = main spindle 1), one M code
    // per block. Written from that sheet, not yet run on a machine.
    let komo = Iso { units: ("G20", "G21"), comment: "({})", tool: "T1{TOOLNUM3} M06\nT101\nG43 H{T}", lift: "G53 G0 Z0", percent: true };
    iso(&mut v, "komo-in", "Komo, Fanuc with tool changer (inch, .nc)", "Fanuc (Komo)", "Komo Fusion XL, Solution XL, Xtreme XL, Mach III, VR", true, "nc", &komo);
    iso(&mut v, "komo-mm", "Komo, Fanuc with tool changer (mm, .nc)", "Fanuc (Komo)", "Komo Fusion XL, Solution XL, Xtreme XL, Mach III, VR", false, "nc", &komo);
    iso(&mut v, "onsrud-in", "C.R. Onsrud, Fanuc (inch, .nc)", "Fanuc", "C.R. Onsrud routers with a Fanuc control (OSAI ones: see OSAI)", true, "nc", &fanuc);
    iso(&mut v, "mitsubishi-mm", "Mitsubishi M70 / M80 (mm, .nc)", "Mitsubishi", "ShopSabre IS-M, routers and mills with a Mitsubishi M70 / M80 / M800 control", false, "nc", &fanuc);
    iso(&mut v, "gsk-mm", "GSK / KND / HNC (mm, .nc)", "GSK, KND, Huazhong HNC", "Chinese machining centers and routers with a Fanuc-style control", false, "nc", &fanuc);
    iso(&mut v, "ddcs-mm", "DDCS V3.1 / V4.1 / Expert (mm, .nc)", "Digital Dream DDCS", "Stand-alone offline controllers on desktop and kit routers", false, "nc", &no_atc);
    iso(&mut v, "flashcut-in", "FlashCut CNC (inch, .nc)", "FlashCut", "Velox, FlashCut retrofits", true, "nc", &no_atc);
    iso(&mut v, "flashcut-mm", "FlashCut CNC (mm, .nc)", "FlashCut", "Velox, FlashCut retrofits", false, "nc", &no_atc);
    // Heidenhain plain language (Klartext): numbered blocks, L for every straight move, FMAX = rapid, the tool and
    // spindle speed in TOOL CALL. Arcs are written as short straight moves (a Klartext arc needs its centre in
    // absolute coordinates in a CC block). Written from the format's documentation, not yet run on a control.
    v.push(PostDef {
        inches: false,
        decimals: 3,
        arcs: false,
        comment: "{N} ; {}".into(),
        line_number_start: 0,
        line_number_step: 1,
        header: "{N} BEGIN PGM {FILENAME} MM\n".into(),
        tool_change: "{N} ; {TOOLNAME}\n{N} M5\n{N} L Z{ZH} FMAX\n{N} TOOL CALL {TOOLNUM} Z S{RPM}\n{N} M3\n".into(),
        path_start: "{N} ; {PATHNAME}\n".into(),
        rapid: "{N} L {X} {Y} {Z} R0 FMAX".into(),
        linear: "{N} L {X} {Y} {Z} R0 {F}".into(),
        footer: "{N} M5\n{N} L Z{ZH} FMAX\n{N} M30\n{N} END PGM {FILENAME} MM\n".into(),
        ..base("heidenhain-mm", "Heidenhain TNC plain language (mm, .h, experimental)", "Heidenhain TNC", "Routers and mills with a TNC 320 / 620 / 640 or iTNC 530", "h")
    });
    // Laguna and Techno, each control as the maker's own Vectric post writes it (reference/pp-makers): numbered
    // blocks, the same words in the same order. Not yet run on a machine.
    let numbered = |block: &str| block.lines().map(|l| if l.starts_with(['(', '%', '<']) { format!("{l}\n") } else { format!("N{{N}} {l}\n") }).collect::<String>();
    let maker = |id: &str, name: &str, controller: &str, machines: &str, ext: &str, inch: bool, arcs: bool, header: &str, change: &str, footer: &str| PostDef {
        inches: inch,
        decimals: if inch { 4 } else { 3 },
        arcs,
        header: numbered(header),
        tool_change: numbered(change),
        path_start: "({PATHNAME})\n".into(),
        rapid: "N{N} G00 {X} {Y} {Z}".into(),
        linear: "N{N} G01 {X} {Y} {Z} {F}".into(),
        arc_cw: "N{N} G02 {X} {Y} {Z} {I} {J} {F}".into(),
        arc_ccw: "N{N} G03 {X} {Y} {Z} {I} {J} {F}".into(),
        footer: numbered(footer),
        ..base(id, name, controller, machines, ext)
    };
    // hand-held controller (iQ, Swift, SmartShop I / J): one bit per file, millimetres, .mmg
    v.push(maker("laguna-hhc-mm", "Laguna iQ / Swift, hand-held controller (mm, .mmg)", "Laguna HHC", "Laguna iQ, Swift, SmartShop I, SmartShop J", "mmg", false, true, "({FILENAME})\n({TOOLNAME})\nM03 S{RPM}", "", "G00 Z{ZH}\nM05\nM30"));
    // iQ Pro / SmartShop M with tool changer: Laguna's post writes arcs by radius, so arcs go out as short lines here
    v.push(maker("laguna-m-mm", "Laguna iQ Pro / SmartShop M with tool changer (mm, .mmg)", "Laguna HHC ATC", "Laguna iQ Pro ATC, SmartShop M ATC", "mmg", false, false, "({FILENAME})\nG54", "({TOOLNAME})\nM05\nT{TOOLNUM} M06\nS{RPM} M3", "G00 Z{ZH}\nM05\nM30\n%"));
    v.push(maker("laguna-syntec-mm", "Laguna SmartShop, Syntec (mm, .nc)", "Syntec (Laguna)", "Laguna SmartShop 2, 2 Pro, 2 SUV with a Syntec control", "nc", false, false, "({FILENAME})\nG00 G17 G71 G40 G49 G80 G90\nG54", "({TOOLNAME})\nG00 G53 G49 Z0\nM05\nT{TOOLNUM} M06\nG00 G43 H{TOOLNUM} Z{ZH}\nM03 S{RPM}", "G00 G53 G49 Z0\nM05\nM30"));
    v.push(maker("laguna-br-in", "Laguna SmartShop, B&R (inch, .prg)", "B&R (Laguna Touch)", "Laguna SmartShop 2, SmartShop II, Puma, iQ Pro with the B&R touch screen", "prg", true, false, "({FILENAME})\nG00 G17 G40 G90\nG70\nG54", "({TOOLNAME})\nD0\nG00 Z0\nM05\nT{TOOLNUM} M06\nD{TOOLNUM}\nM03 S{RPM}\nG04 5", "D0\nG00 Z0\nM05\nM30"));
    v.push(maker("laguna-fanuc-in", "Laguna SmartShop, FANUC (inch, .nc)", "FANUC (Laguna)", "Laguna SmartShop 3, 2 Elite, MT Elite, Composite Fabricator with a FANUC control", "nc", true, false, "%\n<{FILENAME}>\nG00 G17 G20 G40 G49 G80 G90\nG52 X0 Y0\nG54", "({TOOLNAME})\nG05.1 Q0\nG00 G53 G49 Z0\nM05\nT{TOOLNUM} M06\nG05.1 Q1\nG00 G43 H{TOOLNUM} Z{ZH}\nM03 S{RPM}", "G00 G53 G49 Z0\nG05.1 Q0\nM05\nM30\n%"));
    v.push(maker("techno-titan-in", "Techno Titan with tool changer (inch, .nc)", "Techno Titan", "Techno Titan Series", "nc", true, true, "o0001\n({FILENAME})\nG00 G20 G17 G90 G70\nG00 G40 G49 G80", "({TOOLNAME})\nM05\nG53 Z0\nT{TOOLNUM} M06\nG43 H{TOOLNUM}\nG53 Z0\nS{RPM} M03", "G53 Z0\nM05\nM30"));
    // KOSY / nccad (MAXcomputer), as Vectric's KOSY post writes it (reference/vectric-postp): no speed word (set on
    // the machine), the spindle is output 6 (M10 O6.1 / O6.0), feeds in tenths of a mm per second (mm/min × 1/6),
    // arcs as lines (KOSY wants absolute arc centres), CR LF. Not yet run on a machine.
    v.push(PostDef {
        inches: false,
        decimals: 3,
        arcs: false,
        comment: String::new(),
        crlf: true,
        feed_scale: 1.0 / 6.0,
        feed_decimals: 1,
        header: "{FILENAME}\nGCarve\nG90\nG00 Z{ZH}\nG00 X{XH} Y{YH}\nM10 O6.1\n".into(),
        // lifted and parked first, then the spindle off as the last line (the spindle-safety rule: nothing after it)
        footer: "G0 Z{SAFEZ}\nG0 Z{ZH}\nG0 X{XH} Y{YH}\nM10 O6.0\n".into(),
        ..base("kosy-mm", "KOSY / nccad (mm, .knc, experimental)", "nccad (MAXcomputer)", "KOSY 2 / 3 / A3 / A4 routers", "knc")
    });
    // isel Remote, DIN/ISO interpreter (isel's own G and M code table + a matching sample): G71 = mm, ";" comments,
    // numbered blocks, the speed on its own line before M3, G53 cancels the work offset (so G54 comes back after
    // the lift), M2 would leave the spindle running: M5 then M30. Not yet run on a machine.
    v.push(PostDef {
        inches: false,
        decimals: 3,
        comment: ";{}".into(),
        line_number_start: 10,
        line_number_step: 5,
        header: "%\n;{FILENAME}\nN{N} G90\nN{N} G17\nN{N} G71\n".into(),
        tool_change: ";{TOOLNAME}\nN{N} M5\nN{N} G53 G0 Z0\nN{N} T{TOOLNUM} M6\nN{N} S{RPM}\nN{N} M3\nN{N} G54\n".into(),
        path_start: ";{PATHNAME}\n".into(),
        rapid: "N{N} G0 {X} {Y} {Z}".into(),
        linear: "N{N} G1 {X} {Y} {Z} {F}".into(),
        arc_cw: "N{N} G2 {X} {Y} {Z} {I} {J} {F}".into(),
        arc_ccw: "N{N} G3 {X} {Y} {Z} {I} {J} {F}".into(),
        footer: "N{N} M5\nN{N} G53 G0 Z0\nN{N} M30\n".into(),
        ..base("isel-mm", "isel Remote DIN/ISO (mm, .iso, experimental)", "isel Remote", "isel ICP, ICV, Euromod, Flatcom, OverHead", "iso")
    });
    // Estlcam's own controller: no unit word (Estlcam holds the unit), spindle M03 S, ends with M05 and no M30.
    v.push(PostDef {
        inches: false,
        decimals: 3,
        header: "({FILENAME})\n(Tool: {TOOLNAME})\nG90\nM03 S{RPM}\n".into(),
        path_start: "({PATHNAME})\n".into(),
        footer: "M05\n".into(),
        ..base("estlcam-mm", "Estlcam controller (mm, .nc)", "Estlcam", "Machines driven by Estlcam's own controller firmware", "nc")
    });
    iso(&mut v, "osai-mm", "OSAI (mm, .iso)", "OSAI", "Techno, NewCNC, CMS, Weinig, SERON, Saom, CanCam, Italian routers with OSAI", false, "iso", &osai);
    iso(&mut v, "osai-in", "OSAI (inch, .iso)", "OSAI", "Techno, CMS and other OSAI routers", true, "iso", &osai);
    iso(&mut v, "fagor-mm", "Fagor 8055 / 8065 / 8070 (mm, .pim)", "Fagor", "DMS, Freedom Patriot, Fagor-controlled routers and mills", false, "pim", &fagor);
    iso(&mut v, "fagor-in", "Fagor 8055 / 8065 / 8070 (inch, .pim)", "Fagor", "DMS, Freedom Patriot, Fagor-controlled routers and mills", true, "pim", &fagor);
    iso(&mut v, "siemens-mm", "Siemens Sinumerik 828D / 840D (mm, .mpf)", "Siemens Sinumerik", "Sinumerik-controlled routers and machining centers", false, "mpf", &siemens);
    iso(&mut v, "smartcore-in", "CAMaster SmartCore / Yaskawa (inch, .nc)", "Yaskawa SmartCore", "CAMaster Stinger / Panther / Cobra with SmartCore", true, "nc", &plain);
    // MultiCam, as Vectric's own MultiCam posts write it (reference/vectric-postp): Z counts positive DOWN (every
    // Z is written negated), feeds per second, M12 / M22 start and stop the spindle, G70 inch / G75 mm. Until
    // 2026-11-13 these were plain Fanuc-style files: on a MultiCam a lift read as a plunge. The metric control
    // wants absolute arc centres, so its arcs go out as short lines. Not yet run on a machine.
    let multicam = |id: &str, name: &str, inch: bool| PostDef {
        inches: inch,
        decimals: if inch { 4 } else { 3 },
        arcs: inch,
        comment: if inch { String::new() } else { "//{}".into() },
        crlf: true,
        axis_scale: [1.0, 1.0, -1.0],
        feed_scale: 1.0 / 60.0,
        feed_decimals: 1,
        header: if inch { "M90\nG90\nG17\nG70\nG74\n".into() } else { "M90\n//{FILENAME}\nG17\nG90\nG75\nG00 X0. Y0.\n".into() },
        tool_change: "M22\nG00 T{TOOLNUM}\nG97 S{RPM}\nG00 Z{ZH}\nG00 X{XH} Y{YH}\nM12\n".into(),
        rapid: "G00 {X} {Y} {Z}".into(),
        linear: "G01 {X} {Y} {Z} {F}".into(),
        arc_cw: "G02 {X} {Y} {I} {J} {F}".into(),
        arc_ccw: "G03 {X} {Y} {I} {J} {F}".into(),
        // (lifted and back at zero before M22: the spindle-off is the last thing that happens)
        footer: "G00 Z{ZH}\nG00 X0. Y0.\nM22\nM02\n".into(),
        ..base(id, name, "MultiCam", "MultiCam 1000 / 3000 / 5000 / Apex / Classic", "cnc")
    };
    v.push(multicam("multicam-in", "MultiCam G-code (inch, .cnc)", true));
    v.push(multicam("multicam-mm", "MultiCam Classic G-code (mm, .cnc)", false));
    iso(&mut v, "axyz-in", "AXYZ A2MC (inch, .nc)", "AXYZ A2MC", "AXYZ Infinite, Pacer, Trident", true, "nc", &plain);
    iso(&mut v, "axyz-mm", "AXYZ A2MC (mm, .nc)", "AXYZ A2MC", "AXYZ Infinite, Pacer, Trident", false, "nc", &plain);
    iso(&mut v, "thermwood-in", "Thermwood SuperControl (inch, .nc)", "Thermwood SuperControl", "Thermwood Cut Center, Model 43 / 45 / 53 / 67 / 90", true, "nc", &plain);
    iso(&mut v, "techno-in", "Techno CNC G-code interface (inch, .nc)", "Techno G-code interface", "Techno LC, HD, Goliath", true, "nc", &plain);
    iso(&mut v, "techno-mm", "Techno CNC G-code interface (mm, .nc)", "Techno G-code interface", "Techno LC, HD, Goliath", false, "nc", &plain);
    iso(&mut v, "laguna-touch-in", "Laguna SmartShop / Touch (inch, .nc)", "Laguna Touch", "Laguna SmartShop II / M, Elite", true, "nc", &plain);
    iso(&mut v, "starcnc-in", "Larken StarCNC (inch, .nc)", "StarCNC", "Larken routers", true, "nc", &no_atc);
    iso(&mut v, "delta-in", "Delta CNC (Legacy) (inch, .nc)", "Delta CNC", "Legacy Maverick, Explorer, Phoenix", true, "nc", &no_atc);
    iso(&mut v, "din-mm", "DIN 66025 G-code (mm, .nc): cncGraF, Beamicon, KinetiC-NC, Mecanumeric", "DIN 66025", "Sorotec, Mecanumeric, cncGraF, Beamicon, KinetiC-NC (CNC-Step); WinPC-NC and isel Remote: see their own posts", false, "nc", &no_atc);
    // WinPC-NC (Lewetz), as Vectric's own WinPC-NC posts write it (reference/vectric-postp): feeds in mm per SECOND,
    // numbered blocks from 0, CR LF. It shared the DIN post until 2026-11-13, so its files asked for 60 times the feed.
    v.push(PostDef {
        inches: false,
        decimals: 3,
        crlf: true,
        feed_scale: 1.0 / 60.0,
        feed_decimals: 1,
        line_number_start: 0,
        line_number_step: 1,
        header: "%\n({FILENAME})\nN{N} G17\nN{N} G90\nN{N} G71\nN{N} M05\n".into(),
        tool_change: "({TOOLNAME})\nN{N} M05\nN{N} G00 Z{ZH}\nN{N} T{TOOLNUM} M06\nN{N} S{RPM} M03\nN{N} G00 Z{ZH}\nN{N} G00 X{XH} Y{YH}\n".into(),
        path_start: "({PATHNAME})\n".into(),
        rapid: "N{N} G00 {X} {Y} {Z}".into(),
        linear: "N{N} G01 {X} {Y} {Z} {F}".into(),
        arc_cw: "N{N} G02 {X} {Y} {I} {J} {F}".into(),
        arc_ccw: "N{N} G03 {X} {Y} {I} {J} {F}".into(),
        footer: "N{N} G00 Z{ZH}\nN{N} M05\nN{N} M30\n".into(),
        ..base("winpc-mm", "WinPC-NC (mm, .nc)", "WinPC-NC", "Stepcraft (WinPC-NC), CNC-Step High-Z S, Haase, Lewetz", "nc")
    });
    iso(&mut v, "format4-mm", "Felder Format-4 F4Integrate (ISO import, mm, .iso)", "F4Integrate", "Felder Format-4 profit", false, "iso", &osai);
    // ---- GRBL senders that take over at M6 (gSender's tool-change wizard / fixed tool sensor, Carbide Motion's
    // BitSetter): the whole job in one file, an M6 before every bit, the first one too (inbox #236)
    const M6_MACHINES: &str = "Shapeoko, LongMill, AltMill, X-Carve and other GRBL machines run from gSender or Carbide Motion";
    grbl_like(&mut v, "grbl-m6-in", "GRBL, one file with tool changes (gSender; inch, .nc)", "GRBL + gSender", M6_MACHINES, true, "nc");
    grbl_like(&mut v, "grbl-m6-mm", "GRBL, one file with tool changes (gSender; mm, .nc)", "GRBL + gSender", M6_MACHINES, false, "nc");
    let n = v.len();
    for d in &mut v[n - 2..] {
        d.header = d.header.replace("(Tool: {TOOLNAME})\n", "").replace("M3 S{RPM}\nG4 P2\n", "");
        d.tool_change = "({TOOLNAME})\nM5\nG0 Z{SAFEZ}\nT{TOOLNUM} M6\nM3 S{RPM}\nG4 P2\n".into();
    }
    // ---- makers' own dialects, translated from their Vectric posts by `pp_export` (tests) and cleaned by hand
    v.extend(serde_json::from_str::<Vec<PostDef>>(include_str!("posts_extra.json")).expect("posts_extra.json"));
    // ---- plasma tables (plasma.rs writes these files: only id, names, units and style matter here)
    for (id, name, controller, machines, style, inch, ext) in [
        ("plasma-firecontrol", "Langmuir FireControl plasma (inch, .nc)", "FireControl", "Langmuir CrossFire, CrossFire PRO, XR", "firecontrol", true, "nc"),
        ("plasma-firecontrol-mm", "Langmuir FireControl plasma (mm, .nc)", "FireControl", "Langmuir CrossFire, CrossFire PRO, XR", "firecontrol", false, "nc"),
        ("plasma-qtplasmac", "LinuxCNC QtPlasmaC plasma (inch, .ngc)", "LinuxCNC QtPlasmaC", "LinuxCNC plasma tables, Mesa THCAD", "qtplasmac", true, "ngc"),
        ("plasma-qtplasmac-mm", "LinuxCNC QtPlasmaC plasma (mm, .ngc)", "LinuxCNC QtPlasmaC", "LinuxCNC plasma tables, Mesa THCAD", "qtplasmac", false, "ngc"),
        ("plasma-mach", "Mach3 / Mach4 plasma (inch, .tap)", "Mach3, Mach4", "Plasma tables on Mach3 / Mach4 with the controller's own height control", "mach", true, "tap"),
        ("plasma-grblhal", "grblHAL plasma (mm, .nc)", "grblHAL", "grblHAL plasma tables (torch on M3)", "grblhal", false, "nc"),
    ] {
        let mut d = base(id, name, controller, machines, ext);
        (d.inches, d.decimals, d.plasma) = (inch, if inch { 4 } else { 3 }, style.into());
        v.push(d);
    }
    v
}

/// User post as JSON (same keys as the C++ writer). The C++ writer prints `maxArcSweepDeg` as `180`, this one as
/// `180.0`; both readers accept either.
pub fn post_to_json(d: &PostDef) -> String {
    serde_json::to_string_pretty(d).expect("PostDef serializes") + "\n"
}

/// User-defined post (same fields as [`PostDef`]; missing keys keep their defaults, unknown keys are ignored).
pub fn post_from_json(json: &str) -> Result<PostDef, String> {
    let mut d: PostDef = serde_json::from_str(json).map_err(|e| e.to_string())?;
    if d.id.is_empty() {
        d.id = "custom".into();
    }
    if d.name.is_empty() {
        d.name = d.id.clone();
    }
    Ok(d)
}

/// C atoi: leading whitespace, optional sign, digits; 0 when none (saturating instead of UB on overflow)
fn atoi(s: &str) -> i32 {
    let t = s.trim_start_matches(|c: char| c.is_ascii() && c_space(c as u8));
    let (neg, t) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let v = t.bytes().take_while(u8::is_ascii_digit).fold(0i64, |a, c| (a * 10 + i64::from(c - b'0')).min(1 << 40));
    (if neg { -v } else { v }).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Vectric .pp post-processor file -> PostDef (header/footer/move blocks and [VAR] formats are translated;
/// unsupported sections are ignored). Good enough for the common milling posts; verify the output on your controller.
///
/// Format: free text with "+" comment lines, settings like  POST_NAME = "name"  FILE_EXTENSION = "tap"
/// UNITS = "INCHES", variables  VAR X_POSITION = [X|A|X|1.4]  (name, A/C incremental, output prefix, digits
/// before.after), and blocks  begin HEADER / RAPID_MOVE / FEED_MOVE / CW_ARC_MOVE / CCW_ARC_MOVE / FOOTER /
/// TOOLCHANGE / NEW_SEGMENT ... end, whose lines are quoted strings using [VAR] substitutions.
pub fn post_from_vectric_pp(text: &str) -> Result<PostDef, String> {
    struct Var {
        token: String,
        prefix: String,
        always: bool,
    }
    let mut d = PostDef { comment: String::new(), ..Default::default() };
    let mut vars: Vec<Var> = Vec::new();
    let mut blocks: HashMap<String, Vec<String>> = HashMap::new();
    let mut cur = String::new();
    let unquote = |v: &str| -> String {
        match (v.find('"'), v.rfind('"')) {
            (Some(a), Some(b)) if b > a => v[a + 1..b].to_string(),
            _ => v.to_string(),
        }
    };
    let rtrim = |v: &str| v.trim_end_matches(|c: char| c.is_ascii() && c_space(c as u8)).to_string();
    for raw in getlines(text) {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let Some(ns) = line.find(|c| c != ' ' && c != '\t') else { continue };
        let t = &line[ns..];
        if t.starts_with('+') {
            continue; // comment
        }
        let ut = t.to_ascii_uppercase();
        if !cur.is_empty() {
            if ut == "END" {
                cur.clear();
                continue;
            } else if t.starts_with('"') {
                blocks.entry(cur.clone()).or_default().push(unquote(t));
                continue;
            } else if !ut.starts_with("BEGIN ") {
                continue;
            }
            // Vectric's own posts have no "end" lines: the next "begin" closes the block
        }
        if let Some(rest) = ut.strip_prefix("BEGIN ") {
            cur = rtrim(rest);
            continue;
        }
        let Some(eq) = t.find('=') else { continue };
        let key = rtrim(&ut[..eq]);
        let val = &t[eq + 1..];
        match key.as_str() {
            "POST_NAME" => d.name = unquote(val),
            "FILE_EXTENSION" => d.extension = unquote(val),
            "UNITS" => d.inches = unquote(val).to_ascii_uppercase().starts_with("INCH"),
            "LINE_ENDING" => {
                let le = unquote(val);
                d.crlf = le.contains("13") || le.contains("\\r");
            }
            "SUBSTITUTE" => d.substitute = unquote(val),
            "LINE_NUMBER_START" => d.line_number_start = atoi(val),
            "LINE_NUMBER_INCREMENT" => d.line_number_step = atoi(val),
            // absolute centres: not supported, use lines
            "ARC_CENTRE_I_J_ABSOLUTE" | "ARC_CENTER_I_J_ABSOLUTE" => {
                if unquote(val).eq_ignore_ascii_case("YES") {
                    d.arcs = false;
                }
            }
            _ if key.starts_with("VAR ") => {
                // VAR X_POSITION = [X|A|X|1.4]  -> token X, A always / C when changed, output prefix X, 1 digit before, 4 after
                let (Some(lb), Some(rb)) = (val.find('['), val.find(']')) else { continue };
                let spec = if rb > lb { &val[lb + 1..rb] } else { &val[lb + 1..] }; // C++ substr(lb+1, rb-lb-1) wraps to "the rest"
                let parts: Vec<&str> = spec.split('|').collect();
                let mut vr = Var { token: parts[0].to_string(), prefix: String::new(), always: false };
                let mut decimals = 4;
                if parts.len() >= 2 {
                    vr.always = parts[1].eq_ignore_ascii_case("A");
                }
                if parts.len() >= 3 {
                    vr.prefix = parts[2].to_string();
                }
                if parts.len() >= 4 {
                    decimals = parts[3].find('.').map_or(0, |dot| atoi(&parts[3][dot + 1..]));
                }
                let name = rtrim(&key[4..]);
                // fifth field = a multiplier on the value (0.0166 = per second, 100 = hundredths, steps per mm …)
                let mult = parts.get(4).and_then(|m| m.trim().parse::<f64>().ok()).filter(|m| (m - 1.0).abs() > 1e-9);
                if let Some(m) = mult {
                    match name.as_str() {
                        "FEED_RATE" | "CUT_RATE" | "PLUNGE_RATE" => {
                            if !is_one(&d.feed_scale) && (d.feed_scale - m).abs() > 1e-9 {
                                return Err("this post scales its cutting and plunge rates differently, which GCarve can't write".into());
                            }
                            d.feed_scale = m;
                        }
                        "X_POSITION" => d.axis_scale[0] = m,
                        "Y_POSITION" => d.axis_scale[1] = m,
                        "Z_POSITION" => d.axis_scale[2] = m,
                        _ => {} // laser power, home positions: not written by GCarve's moves
                    }
                }
                if name == "X_POSITION" {
                    d.decimals = decimals;
                }
                if name == "FEED_RATE" {
                    d.feed_decimals = decimals;
                }
                vars.push(vr);
            }
            _ => {}
        }
    }
    // VCarve 12 keeps its posts in a database (postp.ppdb) where the name is stored apart: those files have no
    // POST_NAME line. A file with post blocks is still a post; the caller names it after the file.
    if d.name.is_empty() && blocks.is_empty() {
        return Err("no POST_NAME and no post blocks found: not a Vectric post file".into());
    }
    d.id = if d.name.is_empty() { String::new() } else { "pp-".to_string() + &d.name.bytes().map(|c| if c.is_ascii_alphanumeric() { c as char } else { '-' }).collect::<String>() };
    d.controller = "Vectric .pp".into();
    d.machines = d.name.clone();
    // translate [VAR] tokens into our placeholders. Axis vars: A (always) -> prefix + bare number, C (changed) -> modal word.
    let xlate = |line: &str| -> String {
        let mut s = line.to_string();
        for v in &vars {
            let up = v.token.to_ascii_uppercase();
            let p = &v.prefix;
            let rep = match up.as_str() {
                "X" | "Y" | "Z" | "I" | "J" => {
                    if v.always {
                        format!("{p}{{{}}}", up.to_ascii_lowercase())
                    } else {
                        format!("{{{up}}}")
                    }
                }
                "F" | "FC" | "FP" => {
                    if v.always {
                        format!("{p}{{f}}")
                    } else {
                        "{F}".into()
                    }
                }
                "S" => format!("{p}{{RPM}}"),
                "T" => format!("{p}{{TOOLNUM}}"),
                "N" => format!("{p}{{N}}"),
                "SAFEZ" => format!("{p}{{SAFEZ}}"),
                "XMIN" | "XMAX" | "YMIN" | "YMAX" | "ZMIN" | "ZMAX" | "XH" | "YH" | "ZH" | "XLENGTH" | "YLENGTH" | "ZLENGTH" => format!("{p}{{{up}}}"),
                _ => continue,
            };
            s = s.replace(&format!("[{}]", v.token), &rep);
        }
        const FIXED: &[(&str, &str)] = &[
            ("[X]", "{X}"),
            ("[Y]", "{Y}"),
            ("[Z]", "{Z}"),
            ("[I]", "{I}"),
            ("[J]", "{J}"),
            ("[F]", "{F}"),
            ("[FC]", "{F}"),
            ("[FP]", "{F}"),
            ("[S]", "S{RPM}"),
            ("[T]", "{TOOLNUM}") /* no VAR line: Vectric writes the bare number ("T[T]" in its own posts) */,
            ("[N]", ""),
            ("[SAFEZ]", "Z{SAFEZ}"),
            ("[ZH]", "Z{SAFEZ}"),
            ("[XH]", "X0"),
            ("[YH]", "Y0"),
            ("[TOOL_NAME]", "{TOOLNAME}"),
            ("[TOOLS_USED]", "{TOOLNAME}"),
            ("[TOOLPATH_NAME]", "{PATHNAME}"),
            ("[TP_PATHNAME]", "{PATHNAME}"),
            ("[TOOLPATH_NOTES]", ""),
            ("[TOOL_NOTES]", ""),
            ("[TP_FILENAME]", "{FILENAME}"),
            ("[FILE_NAME]", "{FILENAME}"),
            ("[DATE]", "{DATE}"),
            ("[TIME]", "{TIME}"),
            ("[FEED_RATE]", "{FEEDXY}"),
            ("[PLUNGE_RATE]", "{FEEDZ}"),
            ("[XMIN]", "{XMIN}"),
            ("[XMAX]", "{XMAX}"),
            ("[YMIN]", "{YMIN}"),
            ("[YMAX]", "{YMAX}"),
            ("[ZMIN]", "{ZMIN}"),
            ("[ZMAX]", "{ZMAX}"),
            ("[XLENGTH]", "{MATERIAL}"),
            ("[YLENGTH]", ""),
            ("[ZLENGTH]", ""),
            ("[Z_ORIGIN]", "{ZZERO}"),
            ("[TOOLPATHS_OUTPUT_DIRECTORY]", ""),
            ("[PRODUCT]", "GCarve"),
            ("[PRODUCT_VERSION]", ""),
        ];
        for (from, to) in FIXED {
            s = s.replace(from, to);
        }
        // any remaining [NAME] we don't know: drop it
        while let Some(a) = s.find('[') {
            let Some(b) = s[a..].find(']') else { break };
            s.replace_range(a..=a + b, "");
        }
        s
    };
    let join = |key: &str| -> String { blocks.get(key).map_or(String::new(), |ls| ls.iter().map(|l| xlate(l) + "\n").collect()) };
    d.header = join("HEADER");
    d.footer = join("FOOTER");
    d.path_start = join("NEW_SEGMENT");
    d.tool_change = join("TOOLCHANGE");
    d.feed_change = join("FEED_RATE_CHANGE").trim_end_matches('\n').to_string();
    // multi-line blocks keep their lines; trailing newline dropped
    let move_tpl = |key: &str, def: &str| -> String {
        match blocks.get(key) {
            Some(ls) if !ls.is_empty() => ls.iter().map(|l| trim_spaces(&xlate(l))).collect::<Vec<_>>().join("\n"),
            _ => def.to_string(),
        }
    };
    d.rapid = move_tpl("RAPID_MOVE", "G0 {X} {Y} {Z}");
    d.linear = move_tpl("FEED_MOVE", "G1 {X} {Y} {Z} {F}");
    d.plunge = move_tpl("PLUNGE_MOVE", "");
    d.retract = move_tpl("RETRACT_MOVE", "");
    d.first_linear = move_tpl("FIRST_FEED_MOVE", "");
    d.arc_cw = move_tpl("CW_ARC_MOVE", "");
    d.arc_ccw = move_tpl("CCW_ARC_MOVE", "");
    if d.arc_cw.is_empty() || d.arc_ccw.is_empty() || !d.arcs {
        d.arcs = false;
        d.arc_cw = d.linear.clone();
        d.arc_ccw = d.linear.clone();
    }
    Ok(d)
}

#[cfg(test)]
mod tests {
    #[test]
    fn safe_z_home_and_board_size_come_from_the_job_unless_the_post_sets_them() {
        use crate::job::{Job, Move, Toolpath};
        let tp = Toolpath { name: "P".into(), feed_xy: 100.0, feed_z: 30.0, moves: vec![Move::rapid(Some(1.0), Some(1.0), Some(0.5)), Move::linear(None, None, Some(-0.1))], ..Default::default() };
        let job = Job { filename: "p".into(), tool: "E".into(), toolpaths: vec![tp], safe_z: 1.5, board: [24.0, 12.0, 0.75], ..Default::default() };
        let mut def = PostDef { id: "t".into(), decimals: 2, footer: "Z{SAFEZ} H{XH},{YH},{ZH} B{XLENGTH}x{YLENGTH}x{ZLENGTH}\nM5\n".into(), ..Default::default() };
        let text = |d: &PostDef| post_jobs(std::slice::from_ref(&job), d)[0].text.clone();
        assert!(text(&def).contains("Z1.50 H0,0,1.50 B24.00x12.00x0.75"), "{}", text(&def));
        def.inches = false;
        assert!(text(&def).contains("Z38.10 H0,0,38.10 B609.60x304.80x19.05"), "{}", text(&def));
        // Job Setup's park position
        let parked = Job { home: Some([2.0, 3.0]), ..job.clone() };
        assert!(post_jobs(&[parked], &def)[0].text.contains("H50.80,76.20,38.10"));
        // set in the post file: its own units, as written
        let def = post_from_json(r#"{"id":"t","decimals":2,"inches":false,"safeZ":10,"homeX":5,"homeY":600,"footer":"Z{SAFEZ} H{XH},{YH},{ZH}\nM5\n"}"#).unwrap();
        assert!(text(&def).contains("Z10.00 H5.00,600.00,10.00"), "{}", text(&def));
        assert!(post_to_json(&def).contains("\"safeZ\": 10.0"));
        assert!(!post_to_json(&post_library()[0]).contains("safeZ"), "built-ins export without the settings they don't set");
    }

    #[test]
    fn a_zero_rpm_job_never_turns_the_spindle_on_in_any_post() {
        use crate::job::{Job, Move, Toolpath};
        let tp = Toolpath { name: "K".into(), feed_xy: 100.0, feed_z: 30.0, moves: vec![Move::rapid(Some(1.0), Some(1.0), Some(0.5)), Move::linear(None, None, Some(-0.05)), Move::linear(Some(2.0), None, None), Move::rapid(None, None, Some(0.5))], ..Default::default() };
        let job = |rpm| Job { filename: "k".into(), tool: "Knife".into(), rpm, toolpaths: vec![tp.clone()], z_zero: "Material Surface".into(), ..Default::default() };
        for def in post_library().iter().filter(|d| d.plasma.is_empty()) {
            // MultiCam's own words: M12 on, M22 off
            let mc = multicam(def);
            let on = |l: &str| spindle_on(l) || (mc && has_word(l, &["M12"], true, true));
            let off = |l: &str| spindle_off(l) || (mc && has_word(l, &["M22"], true, true));
            for o in post_jobs(&[job(0)], def) {
                assert!(!o.text.lines().any(on), "{}: spindle turned on for a knife", def.id);
                assert!(o.text.lines().any(off), "{}: no spindle off at the end", def.id);
            }
            // a normal bit keeps its spindle-on
            let normal = post_jobs(&[job(18000)], def);
            assert!(normal.iter().any(|o| o.text.lines().any(on)) || def.id.contains("laser") || def.id.contains("marlin"), "{}: lost the spindle-on", def.id);
        }
    }

    #[test]
    fn the_komo_post_changes_tools_the_way_komos_code_sheet_says() {
        use crate::job::{Job, Move, Toolpath};
        let tp = Toolpath { name: "Cut".into(), feed_xy: 100.0, feed_z: 30.0, moves: vec![Move::rapid(Some(1.0), Some(1.0), Some(0.5)), Move::linear(None, None, Some(-0.05)), Move::rapid(None, None, Some(0.5))], ..Default::default() };
        let job = |slot| Job { filename: "k".into(), tool: "End mill".into(), rpm: 16000, slot, toolpaths: vec![tp.clone()], z_zero: "Material Surface".into(), ..Default::default() };
        if let Ok(id) = std::env::var("GCARVE_POST_OUT") {
            println!("{}", post_jobs(&[job(3), job(12)], find_post(&id).unwrap()).iter().map(|o| format!("--- {}\n{}", o.filename, o.text)).collect::<String>());
        }
        let out = post_jobs(&[job(3), job(12)], find_post("komo-in").unwrap());
        assert_eq!(out.len(), 1, "one file with tool changes");
        let l: Vec<&str> = out[0].text.lines().collect();
        if std::env::var("GCARVE_KOMO_OUT").is_ok() {
            println!("{}", out[0].text);
        }
        let at = |w: &str| l.iter().position(|x| *x == w).unwrap_or_else(|| panic!("{w} missing in\n{}", out[0].text));
        // spindle off and Z up before the change; head 1 + pocket on the M6 line; the head called alone on its line
        assert!(at("M05") < at("G53 G0 Z0") && at("G53 G0 Z0") < at("T1003 M06") && at("T1003 M06") < at("T101") && at("T101") < at("G43 H3"));
        assert!(at("T1012 M06") > at("G43 H3") && l.contains(&"G43 H12") && l.contains(&"S16000 M03"));
        // one M code per block
        assert!(l.iter().all(|x| x.starts_with('(') || x.split_whitespace().filter(|w| w.starts_with('M')).count() <= 1), "{}", out[0].text);
        assert!(l.first() == Some(&"%") && l.last() == Some(&"%") && l[l.len() - 2] == "M30");
    }

    /// Every Vectric .pp under a folder (reference/pp: posts published on GitHub, see its manifest.json) through
    /// the translator and a small job: `GCARVE_PP_DIR=../reference/pp cargo test -p gcarve-core --lib pp_survey --
    /// --ignored --nocapture`. Prints what fails to translate, writes nothing, or cuts without a move.
    /// Writes  (built-in posts whose dialect comes from a maker's Vectric post) from a list
    /// [{pp, id, name, controller, machines}]: .
    #[test]
    #[ignore]
    fn pp_export() {
        let Ok(list) = std::env::var("GCARVE_PP_LIST") else { return };
        let list: Vec<BTreeMap<String, String>> = serde_json::from_str(&std::fs::read_to_string(list).unwrap()).unwrap();
        let mut out = Vec::new();
        for e in &list {
            let text = String::from_utf8_lossy(&std::fs::read(&e["pp"]).unwrap()).to_string();
            let mut d = post_from_vectric_pp(&text).unwrap();
            (d.id, d.name, d.controller, d.machines) = (e["id"].clone(), e["name"].clone(), e["controller"].clone(), e["machines"].clone());
            out.push(d);
        }
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/posts_extra.json"), serde_json::to_string_pretty(&out).unwrap() + "
").unwrap();
    }

    #[test]
    #[ignore]
    fn pp_survey() {
        use crate::job::{Job, Move, Toolpath};
        let Ok(dir) = std::env::var("GCARVE_PP_DIR") else { return };
        fn walk(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pp")) {
                    out.push(p);
                }
            }
        }
        let mut files = Vec::new();
        walk(std::path::Path::new(&dir), &mut files);
        files.sort();
        let tp = Toolpath { name: "Cut".into(), feed_xy: 100.0, feed_z: 30.0, moves: vec![Move::rapid(Some(1.0), Some(1.0), Some(0.5)), Move::linear(None, None, Some(-0.05)), Move::linear(Some(2.0), None, None), Move::linear(None, Some(2.0), None), Move::rapid(None, None, Some(0.5))], ..Default::default() };
        let job = Job { filename: "k".into(), tool: "End mill".into(), rpm: 16000, slot: 3, toolpaths: vec![tp], z_zero: "Material Surface".into(), ..Default::default() };
        let (mut ok, mut bad) = (0, Vec::new());
        for f in &files {
            let text = String::from_utf8_lossy(&std::fs::read(f).unwrap()).to_string();
            let name = f.strip_prefix(&dir).unwrap_or(f).display().to_string();
            let def = match post_from_vectric_pp(&text) {
                Ok(d) => d,
                Err(e) => {
                    bad.push(format!("{name}: {e}"));
                    continue;
                }
            };
            let out = post_jobs(std::slice::from_ref(&job), &def);
            let t = out.first().map(|o| o.text.as_str()).unwrap_or("");
            // the job runs out to x = 2 in: some line must carry a number that is 2 in the post's units and scale
            // (2, 50.8, 5080 hundredths, 2032 HPGL units, ±)
            let two = 2.0 * if def.inches { 1.0 } else { 25.4 } * def.axis_scale[0].abs();
            let moves = t.lines().filter(|l| l.split(|c: char| !(c.is_ascii_digit() || c == '.')).filter_map(|w| w.parse::<f64>().ok()).any(|v| (v - two).abs() < 0.02 * two.max(1.0))).count();
            if t.is_empty() {
                bad.push(format!("{name}: nothing written"));
            } else if moves < 1 {
                bad.push(format!("{name}: no moves in the output ({} lines)", t.lines().count()));
            } else if !t.lines().any(spindle_off) {
                bad.push(format!("{name}: no spindle off"));
            } else {
                ok += 1;
            }
        }
        println!("{ok} of {} posts translate and write a job; {} do not:", files.len(), bad.len());
        for b in &bad {
            println!("  {b}");
        }
    }

    #[test]
    fn roland_writes_machine_steps_and_speeds_per_second_like_vectrics_roland_posts() {
        use crate::job::{Job, Move, Toolpath};
        let tp = Toolpath { name: "Cut".into(), feed_xy: 60.0, feed_z: 30.0, moves: vec![Move::rapid(Some(1.0), Some(2.0), Some(0.5)), Move::linear(None, None, Some(-0.1)), Move::linear(Some(3.0), None, None), Move::rapid(None, None, Some(0.5))], ..Default::default() };
        let job = Job { filename: "k".into(), tool: "End mill".into(), rpm: 12000, toolpaths: vec![tp], z_zero: "Material Surface".into(), ..Default::default() };
        let t = post_jobs(std::slice::from_ref(&job), find_post("roland-mm").unwrap())[0].text.clone();
        // 1 in = 25.4 mm = 2540 hundredths; 30 in/min = 762 mm/min = 12.7 mm/s; ends with the spindle off
        assert!(t.contains("Z 2540,5080,1270;") && t.contains("Z 7620,5080,-254;") && t.contains("V 12.7;F 12.7;") && t.trim_end().ends_with("!MC0;\r\nH;"), "{t}");
        assert!(t.contains("\r\n"), "RML files end their lines with CR LF");
        let m = post_jobs(std::slice::from_ref(&job), find_post("roland-modela-mm").unwrap())[0].text.clone();
        assert!(m.contains("Z 1016,2032,508;"), "Modela steps are 1/40 mm: {m}");
        // a Vectric post that scales its coordinates is translated with the same steps
        let pp = "POST_NAME = \"r\"\nFILE_EXTENSION = \"rol\"\nUNITS = \"MM\"\nVAR FEED_RATE = [F|A||1.0|0.0166]\nVAR X_POSITION = [X|A||1.0|100]\nVAR Y_POSITION = [Y|A||1.0|100]\nVAR Z_POSITION = [Z|A||1.0|100]\nbegin FEED_MOVE\n\"Z [X],[Y],[Z]\"\nbegin RAPID_MOVE\n\"Z [X],[Y],[Z]\"\nbegin FOOTER\n\"!MC0;\"\n";
        let d = post_from_vectric_pp(pp).unwrap();
        assert!(d.axis_scale == [100.0; 3] && (d.feed_scale - 0.0166).abs() < 1e-9);
        // and a post without POST_NAME (VCarve 12 keeps the name in its database) is still a post
        assert!(post_from_vectric_pp(&pp.replacen("POST_NAME = \"r\"\n", "", 1)).is_ok());
        assert!(post_from_vectric_pp("just some text").is_err());
    }

    use super::*;

    #[test]
    fn getlines_matches_std_getline() {
        assert_eq!(getlines("").count(), 0);
        assert_eq!(getlines("\n").collect::<Vec<_>>(), [""]);
        assert_eq!(getlines("a\n\nb").collect::<Vec<_>>(), ["a", "", "b"]);
        assert_eq!(getlines("a\r\nb\n").collect::<Vec<_>>(), ["a\r", "b"]);
    }

    #[test]
    fn spindle_words() {
        assert!(spindle_off("M5") && spindle_off("g0 z1 m05;") && spindle_off("C7") && spindle_off("SO, 1, 0") && spindle_off("!MC0;^IN;"));
        assert!(!spindle_off("M50") && !spindle_off("XM5") && !spindle_off("SO,1,1") && !spindle_off("SO,,0"));
        assert_eq!(spindle_safe_footer("G0 Z1\nM30\n"), "G0 Z1\nM5\nM30\n");
        assert_eq!(spindle_safe_footer(""), "M5\n");
        assert_eq!(spindle_safe_footer("  m02"), "M5\n  m02\n");
        assert_eq!(spindle_safe_footer("M20"), "M20\nM5\n");
    }

    #[test]
    fn line_numbers_and_atoi() {
        let d = PostDef { line_number_start: 100, line_number_step: 5, ..Default::default() };
        assert_eq!(number_lines("N{N}a\nN{N}b{N}", &d), "N100a\nN105b110");
        assert_eq!(atoi(" 100"), 100);
        assert_eq!(atoi("-3x"), -3);
        assert_eq!(atoi("x"), 0);
    }
    /// Ticket #61: the Onefinity Redline controller starts in mm and wants M3 with its speed on one line.
    #[test]
    fn the_redline_post_states_units_starts_the_spindle_with_its_speed_and_ends_with_it_off() {
        let tp = crate::job::Toolpath { name: "Cut".into(), feed_xy: 100.0, feed_z: 30.0, moves: vec![Move::rapid(Some(1.0), Some(0.0), Some(0.5)), Move::linear(None, None, Some(-0.1)), Move { kind: MoveType::ArcCcw, x: Some(1.0), y: Some(0.0), z: None, i: -1.0, j: 0.0 }, Move::rapid(None, None, Some(0.5))], ..Default::default() };
        let job = Job { filename: "k".into(), tool: "End mill".into(), rpm: 16000, slot: 2, toolpaths: vec![tp], ..Default::default() };
        for (id, unit) in [("redline-in", "G20"), ("redline-mm", "G21")] {
            let out = post_jobs(std::slice::from_ref(&job), find_post(id).unwrap());
            assert_eq!(out.len(), 1, "one file with tool changes");
            assert!(out[0].filename.ends_with(".ngc"));
            let text = out[0].text.replace("\r\n", "\n");
            let lines: Vec<&str> = text.lines().collect();
            assert!(lines.contains(&format!("G17 {unit} G90").as_str()), "{text}");
            let m3 = lines.iter().position(|l| *l == "M3 S16000").expect("M3 with S on one line");
            let plunge = lines.iter().position(|l| l.starts_with("G1") && l.contains('Z')).unwrap();
            assert!(m3 < plunge && lines[..m3].contains(&"T2") && lines[..m3].contains(&"M6"), "{text}");
            // the full circle goes out as two half circles with incremental centers
            assert_eq!(lines.iter().filter(|l| l.starts_with("G3") && l.contains('I') && l.contains('J')).count(), 2, "{text}");
            let m5 = lines.iter().rposition(|l| *l == "M5").unwrap();
            assert!(m5 > plunge && lines[m5..].contains(&"M2"), "{text}");
        }
    }

    /// Inbox #264: an Estlcam file went sideways before it lifted Z. A file whose header doesn't lift Z now lifts first;
    /// one whose header does (WinCNC's G53 Z0) keeps VCarve's order, sideways then down to the lift height.
    #[test]
    fn a_file_lifts_z_before_its_first_sideways_move_unless_the_header_already_did() {
        let tp = crate::job::Toolpath { name: "Cut".into(), feed_xy: 100.0, feed_z: 30.0, moves: vec![Move::rapid(Some(1.0), Some(1.0), None), Move::rapid(None, None, Some(0.8)), Move::linear(None, None, Some(-0.1)), Move::linear(Some(2.0), None, None)], ..Default::default() };
        let job = Job { filename: "k".into(), tool: "Bit".into(), rpm: 18000, slot: 1, toolpaths: vec![tp], ..Default::default() };
        let first_g0 = |id: &str| {
            let out = post_jobs(std::slice::from_ref(&job), find_post(id).unwrap());
            out[0].text.lines().find(|l| l.contains("G0") && (l.contains('X') || l.contains('Z'))).unwrap_or_default().to_string()
        };
        for id in ["estlcam-mm", "grbl-in", "grbl-mm", "mach3-in"] {
            let l = first_g0(id);
            assert!(l.contains('Z') && !l.contains('X'), "{id}: first move {l:?} should lift Z only");
        }
        assert!(lifts_z("G90 G20\nG53 Z0\n") && !lifts_z("(Tool: {TOOLNAME})\n[Z Zero: {ZZERO}]\nG90\nM03 S{RPM}\n"));
    }

    /// gSender (and Carbide Motion) stop at M6 and measure the new bit: the job is one file, every bit has its M6
    /// with the spindle off before it, and only the end of the file has M30.
    #[test]
    fn the_grbl_tool_change_style_is_one_file_with_an_m6_before_every_bit() {
        let tp = crate::job::Toolpath { name: "Cut".into(), feed_xy: 100.0, feed_z: 30.0, moves: vec![Move::rapid(Some(1.0), Some(0.0), Some(0.5)), Move::linear(None, None, Some(-0.1)), Move::rapid(None, None, Some(0.5))], ..Default::default() };
        let job = |slot, rpm| Job { filename: "k".into(), tool: "Bit".into(), rpm, slot, toolpaths: vec![tp.clone()], ..Default::default() };
        for (id, unit) in [("grbl-m6-in", "G20"), ("grbl-m6-mm", "G21")] {
            let out = post_jobs(&[job(1, 18000), job(2, 12000)], find_post(id).unwrap());
            assert_eq!(out.len(), 1, "one file");
            let text = &out[0].text;
            let lines: Vec<&str> = text.lines().collect();
            assert!(lines.iter().any(|l| l.contains(unit)), "{text}");
            let at = |w: &str| lines.iter().position(|l| *l == w).unwrap_or_else(|| panic!("{w} missing in\n{text}"));
            let (t1, t2) = (at("T1 M6"), at("T2 M6"));
            assert!(lines[..t1].iter().all(|l| !l.starts_with("M3") && !l.starts_with("G1")), "nothing runs before the first M6\n{text}");
            assert!(at("M3 S18000") > t1 && at("M3 S18000") < t2 && at("M3 S12000") > t2, "{text}");
            assert_eq!(lines[t2 - 2], "M5", "spindle off before the change\n{text}");
            assert_eq!(lines.iter().filter(|l| **l == "M30").count(), 1, "{text}");
            assert_eq!(lines.last(), Some(&"M30"));
        }
    }

    /// Job Setup "Work offset" (ticket #269): a post's G54 becomes the chosen offset; a post that writes none gets
    /// the offset on its own line before the first move; comments keep their text; the project keeps the choice.
    #[test]
    fn the_work_offset_replaces_the_posts_g54_or_comes_before_the_first_move() {
        let tp = crate::job::Toolpath { name: "Cut".into(), feed_xy: 100.0, feed_z: 30.0, moves: vec![Move::rapid(Some(1.0), Some(0.0), Some(0.5)), Move::linear(None, None, Some(-0.1)), Move::rapid(None, None, Some(0.5))], ..Default::default() };
        let job = |f| Job { filename: "k".into(), tool: "Bit".into(), toolpaths: vec![tp.clone()], fixture: f, ..Default::default() };
        let mach = find_post("laguna-m-mm").unwrap();
        let plain = post_jobs(&[job(0)], mach)[0].text.clone();
        let g56 = post_jobs(&[job(56)], mach)[0].text.clone();
        assert!(plain.contains("G54") && !g56.contains("G54") && g56.contains("G56"), "{g56}");
        let first_move = |t: &str| t.lines().position(|l| l.starts_with("G0") || l.starts_with("G1")).unwrap();
        // a post with no G54 at all
        let grbl = find_post("mach3-mm").unwrap();
        assert!(!["G54", "G55", "G56", "G57", "G58", "G59"].iter().any(|w| post_jobs(&[job(0)], grbl)[0].text.contains(w)));
        let t = post_jobs(&[job(57)], grbl)[0].text.clone();
        let at = t.lines().position(|l| l == "G57").unwrap_or_else(|| panic!("{t}"));
        assert!(at < first_move(&t), "{t}");
        // words only, outside comments
        assert_eq!(with_fixture("(G54 here)\nG90 G54 G17\nG540\n", 55), "(G54 here)\nG90 G55 G17\nG540\n");
        // saved with the project
        let mut d = crate::document::Document::default();
        d.material.fixture = 58;
        d.sync_sheet();
        let back = crate::project::load_project(&crate::project::save_project(&d)).unwrap();
        assert_eq!(back.material.fixture, 58);
    }

    /// Vectric's own posts have no "end" lines (800 of the 824 it ships): every block went into the header, so an
    /// uploaded post wrote its move templates once at the top and moved with our defaults. And a tool number
    /// without a VAR line is the bare number ("T[T]" is how those posts write T1).
    #[test]
    fn a_vectric_post_without_end_lines_keeps_its_blocks_apart() {
        let pp = "POST_NAME = \"r\"\nFILE_EXTENSION = \"ngc\"\nUNITS = \"INCHES\"\nVAR X_POSITION = [X|C|X|1.5]\nVAR Y_POSITION = [Y|C|Y|1.5]\nVAR Z_POSITION = [Z|C|Z|1.5]\nVAR SPINDLE_SPEED = [S|A| S|1.0]\n\nbegin HEADER\n\n\"G17 G20 G90\"\n\"T[T]\"\n\"M6\"\n\nbegin SPINDLE_ON\n\n\"M3[S]\"\n\nbegin RAPID_MOVE\n\n\"G0[X][Y][Z]\"\n\nbegin FEED_MOVE\n\n\"G1[X][Y][Z]\"\n\nbegin FOOTER\n\n\"M5\"\n\"M2\"\n";
        let d = post_from_vectric_pp(pp).unwrap();
        assert!(d.header.contains("G17 G20 G90\nT{TOOLNUM}\nM6") && !d.header.contains("G0") && !d.header.contains("M2"), "{:?}", d.header);
        assert_eq!((d.rapid.as_str(), d.linear.as_str(), d.footer.as_str()), ("G0{X}{Y}{Z}", "G1{X}{Y}{Z}", "M5\nM2\n"));
    }

    #[test]
    fn the_makers_own_dialects_load_with_unique_ids() {
        let lib = post_library();
        for id in ["kinetic-mm", "hammer-mm", "snapmaker-mm", "twotrees-ed1-mm", "techno-lcplus-in", "redline-in", "redline-mm"] {
            assert_eq!(lib.iter().filter(|d| d.id == id).count(), 1, "{id}");
        }
        assert_eq!(lib[0].id, "wincnc-single");
        assert!(lib.last().unwrap().id.starts_with("plasma-"), "plasma posts stay last");
    }

}
