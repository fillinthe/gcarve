//! Cut Plan (File › New from a Wizard › New Cut Plan…): a parts list and the sheets you have or can buy, in several
//! sizes, become a layout over the cheapest mix of sheets, with what to buy, the cost and the waste. The parts
//! list reads like a cut-list file (`cutlist::parse`: name, length, width, how many); stock is one size a line,
//! "W x H", "W x H x how many on hand", "@ price" after either. A size with a count is stock on hand: free, used
//! first, never more than the count. A size without one can be bought as often as needed. The result opens as a
//! new project: one sheet per board, parts labelled, a cut-out toolpath with tabs over every sheet.
//! A part line may go on with "grain" (its length follows the sheet's grain) and the edges to band (`cutlist`).
//! Table-saw mode packs with straight cuts right across only and keeps their order; "Print the list" is the
//! shopping list, the parts, a picture of every sheet and that cut order as a page (`report`).

#[allow(unused_imports)] // a file may only use it under one cfg
use gcarve_ui::i18n;
use super::sign::bit;
use super::{hint, unit_label, Host};
use crate::canvas::Canvas;
use crate::cutlist::Part;
use eframe::egui;
use gcarve_core::document::{Document, Material, Op, OpType, Side, ToolType};
use gcarve_core::geom::Rect;

#[derive(Clone, Debug, PartialEq)]
pub struct Stock {
    pub w: f64,
    pub h: f64,
    /// sheets on hand; None = buy as many as it takes
    pub have: Option<usize>,
    /// price of one sheet, 0 = not given
    pub price: f64,
}

/// One board of the plan: which stock size, and where each part (index into the expanded parts) lands on it.
#[derive(Clone, Debug)]
pub struct Sheet {
    pub stock: usize,
    pub parts: Vec<(usize, Rect)>,
    /// table-saw mode: the straight cuts in an order that works, each on a piece an earlier one made
    pub cuts: Vec<Cut>,
}

/// One saw cut right across a piece: `piece` is the wood before the cut (sheet coordinates), cut `at` from its
/// left edge (`vertical`) or its bottom edge.
#[derive(Clone, Copy, Debug)]
pub struct Cut {
    pub piece: Rect,
    pub vertical: bool,
    pub at: f64,
}

#[derive(Clone, Debug)]
pub struct CutPlanSpec {
    pub parts: Vec<Part>,
    pub stock: Vec<Stock>,
    pub sheets: Vec<Sheet>,
    pub t: f64,
    /// border trimmed off every sheet edge, and the space between parts (the saw's kerf)
    pub margin: f64,
    pub gap: f64,
}

/// "W x H", "W x H x how many", each with an optional "@ price"; blank lines and # comments skipped.
pub fn parse_stock(text: &str, doc: &Document) -> Result<Vec<Stock>, String> {
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let bad = || i18n::tf("Sheets, line {n}: \"{line}\" should be width x height, with x how many you have and @ the price if you like", &[("n", &(n + 1)), ("line", &line)]);
        let (size, price) = line.split_once('@').unwrap_or((line, ""));
        let price = price.trim().trim_start_matches('$').trim();
        let price: f64 = if price.is_empty() { 0.0 } else { price.parse().map_err(|_| bad())? };
        let p: Vec<&str> = size.split(['x', 'X', '×', '*']).map(str::trim).filter(|p| !p.is_empty()).collect();
        if !(2..=3).contains(&p.len()) {
            return Err(bad());
        }
        let w = crate::units::get(doc, p[0], true).map_err(|_| bad())?;
        let h = crate::units::get(doc, p[1], true).map_err(|_| bad())?;
        let have = if p.len() == 3 { Some(p[2].parse::<usize>().map_err(|_| bad())?) } else { None };
        if w <= 0.0 || h <= 0.0 || have == Some(0) || !(0.0..1e6).contains(&price) {
            return Err(bad());
        }
        out.push(Stock { w, h, have, price });
    }
    if out.is_empty() {
        return Err(i18n::t("Type the sheet sizes, one a line: width x height.").into());
    }
    Ok(out)
}

/// what one sheet of `s` costs the plan: its price, nothing when it is on hand, else its area at the going rate
fn cost(s: &Stock, rate: f64) -> f64 {
    if s.price > 0.0 { s.price } else if s.have.is_some() { 0.0 } else { s.w * s.h * rate }
}

/// One try at filling a `w` × `h` sheet with the parts of `rest` (indices into `sizes`): the free space is kept as
/// its biggest rectangles (MaxRects), each part goes where it fits best. `pref` 1 / 2 = rather lay the long side
/// along X / Y (a sheet of equal parts fills best one way round), `low` = lowest free spot instead of tightest
/// fit, `by_side` = longest parts first instead of biggest. Parts are packed a gap bigger, so the gap is exact.
/// A part's third value = keep the grain. `saw` = a table saw cuts it: the free space is split by one straight
/// cut right across, then one across the strip (never an L), and the cuts are returned in the order made.
#[allow(clippy::too_many_arguments)]
fn pack(sizes: &[Size], rest: &[usize], w: f64, h: f64, gap: f64, margin: f64, saw: bool, (pref, low, by_side): (u8, bool, bool)) -> Packed {
    const E: f64 = 1e-9;
    let mut order = rest.to_vec();
    let key = |i: usize| { let (l, b, _) = sizes[i]; if by_side { l.max(b) } else { l * b } };
    order.sort_by(|a, b| key(*b).total_cmp(&key(*a)));
    let mut free = vec![Rect { x0: 0.0, y0: 0.0, x1: w - 2.0 * margin + gap, y1: h - 2.0 * margin + gap }];
    let (mut out, mut cuts) = (Vec::new(), Vec::new());
    // the wood of a packed box: without the saw kerf packed along with it, in sheet coordinates
    let wood = |r: &Rect| Rect { x0: r.x0 + margin, y0: r.y0 + margin, x1: r.x1 + margin - gap, y1: r.y1 + margin - gap };
    for i in order {
        let (l, b, grain) = sizes[i];
        // grain: the part's length runs along the sheet's long side, and only that way
        let ways = if !grain { vec![(l, b), (b, l)] } else if h > w { vec![(b, l)] } else { vec![(l, b)] };
        let mut best: Option<((bool, f64, f64), Rect, usize)> = None;
        for (k, f) in free.iter().enumerate() {
            for &(pw, ph) in &ways {
                let (pw, ph) = (pw + gap, ph + gap);
                if pw > f.w() + E || ph > f.h() + E {
                    continue;
                }
                let off = (pref == 1 && pw < ph) || (pref == 2 && pw > ph);
                let (dx, dy) = (f.w() - pw, f.h() - ph);
                let score = if low { (off, f.y0, f.x0) } else { (off, dx.min(dy), dx.max(dy)) };
                if best.as_ref().is_none_or(|(s, ..)| score < *s) {
                    best = Some((score, Rect { x0: f.x0, y0: f.y0, x1: f.x0 + pw, y1: f.y0 + ph }, k));
                }
            }
        }
        let Some((_, p, k)) = best else { continue };
        out.push((i, wood(&p)));
        if saw {
            // the first cut goes right across the piece, the second across the strip the part is in: of the two
            // ways round, the one that leaves the bigger single offcut
            let f = free.swap_remove(k);
            let (right, top) = (f.x1 - p.x1, f.y1 - p.y1);
            let upright = right * f.h() >= top * f.w();
            let (first, second) = if upright { (Rect { x0: p.x1, ..f }, Rect { x1: p.x1, y0: p.y1, ..f }) } else { (Rect { y0: p.y1, ..f }, Rect { x0: p.x1, y1: p.y1, ..f }) };
            let strip = if upright { Rect { x1: p.x1, ..f } } else { Rect { y1: p.y1, ..f } };
            for (piece, left, vertical) in [(f, first, upright), (strip, second, !upright)] {
                // a sliver thinner than the blade still takes a trim cut, but leaves no wood
                if left.w() > E && left.h() > E {
                    cuts.push(Cut { piece: wood(&piece), vertical, at: if vertical { p.w() } else { p.h() } - gap });
                }
                if left.w() > gap + E && left.h() > gap + E {
                    free.push(left);
                }
            }
            continue;
        }
        // every free rectangle the part touches is cut into what is left of it on each side
        let mut next: Vec<Rect> = Vec::new();
        for f in free {
            if p.x0 >= f.x1 - E || p.x1 <= f.x0 + E || p.y0 >= f.y1 - E || p.y1 <= f.y0 + E {
                next.push(f);
                continue;
            }
            if p.x0 > f.x0 + E { next.push(Rect { x1: p.x0, ..f }) }
            if p.x1 < f.x1 - E { next.push(Rect { x0: p.x1, ..f }) }
            if p.y0 > f.y0 + E { next.push(Rect { y1: p.y0, ..f }) }
            if p.y1 < f.y1 - E { next.push(Rect { y0: p.y1, ..f }) }
        }
        let inside = |a: &Rect, b: &Rect| a.x0 >= b.x0 - E && a.y0 >= b.y0 - E && a.x1 <= b.x1 + E && a.y1 <= b.y1 + E;
        free = (0..next.len()).filter(|&a| !(0..next.len()).any(|b| a != b && inside(&next[a], &next[b]) && (!inside(&next[b], &next[a]) || b < a))).map(|a| next[a]).collect();
    }
    (out, cuts)
}

/// length, width, keep the grain
pub type Size = (f64, f64, bool);
type Packed = (Vec<(usize, Rect)>, Vec<Cut>);

/// The parts of `rest` that fit one `w` × `h` sheet, with their boxes: the try that takes the most wood, then the
/// one that leaves the biggest piece free.
/// ponytail: the best of 12 quick tries, not a search; a guillotine or genetic packer if sheets come out loose.
fn fill(sizes: &[Size], rest: &[usize], w: f64, h: f64, gap: f64, margin: f64, saw: bool) -> Packed {
    let score = |p: &Packed| {
        let (mx, my) = p.0.iter().fold((0.0f64, 0.0f64), |(x, y), (_, r)| (x.max(r.x1), y.max(r.y1)));
        (p.0.iter().map(|(_, r)| r.w() * r.h()).sum::<f64>(), -(mx * my))
    };
    let mut best: Packed = Default::default();
    for pref in 0..3 {
        for (low, by_side) in [(false, false), (false, true), (true, false), (true, true)] {
            let p = pack(sizes, rest, w, h, gap, margin, saw, (pref, low, by_side));
            if best.0.is_empty() || score(&p) > score(&best) {
                best = p;
            }
        }
    }
    best
}

/// Which sheets, and where every part goes. `sizes` = (length, width, keep the grain) per part, quantities
/// expanded. `saw` = only straight cuts right across (a table saw), with their order.
/// ponytail: greedy, one sheet at a time: the size that costs least per area of parts it takes (stock on hand
/// first, it is free). Not a global optimum; a search over sheet mixes if users find cheaper plans by hand.
pub fn plan(sizes: &[Size], stock: &[Stock], gap: f64, margin: f64, saw: bool) -> Result<Vec<Sheet>, String> {
    let priced: Vec<&Stock> = stock.iter().filter(|s| s.price > 0.0).collect();
    let rate = if priced.is_empty() { 1.0 } else { priced.iter().map(|s| s.price).sum::<f64>() / priced.iter().map(|s| s.w * s.h).sum::<f64>() };
    let mut left: Vec<Option<usize>> = stock.iter().map(|s| s.have).collect();
    let mut rest: Vec<usize> = (0..sizes.len()).collect();
    let mut sheets = Vec::new();
    while !rest.is_empty() {
        let mut best: Option<(f64, f64, Sheet)> = None;
        for (k, s) in stock.iter().enumerate().filter(|(k, _)| left[*k] != Some(0)) {
            let (parts, cuts) = fill(sizes, &rest, s.w, s.h, gap, margin, saw);
            let area: f64 = parts.iter().map(|(_, r)| r.w() * r.h()).sum();
            if area <= 0.0 {
                continue;
            }
            let per = cost(s, rate) / area;
            if best.as_ref().is_none_or(|(b, a, _)| per < *b - 1e-12 || (per <= *b + 1e-12 && area > *a)) {
                best = Some((per, area, Sheet { stock: k, parts, cuts }));
            }
        }
        let Some((_, _, sheet)) = best else {
            let (l, w, _) = sizes[rest[0]];
            return Err(i18n::tf("Cut plan: {n} part(s) fit no sheet that is left, the first is {l} × {w}. Add a bigger sheet, or more of them.", &[("n", &rest.len()), ("l", &trim(l)), ("w", &trim(w))]));
        };
        rest.retain(|i| !sheet.parts.iter().any(|(p, _)| p == i));
        if let Some(n) = &mut left[sheet.stock] {
            *n -= 1;
        }
        sheets.push(sheet);
    }
    Ok(sheets)
}

fn trim(v: f64) -> String {
    format!("{:.3}", v).trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The shopping list: a line per sheet size used, then cost, waste and the biggest piece left over.
pub fn summary(sheets: &[Sheet], stock: &[Stock], parts: &[Part], doc: &Document) -> Vec<String> {
    let size = |w: f64, h: f64| format!("{} × {}", crate::units::text(doc, w), crate::units::text(doc, h));
    let mut out = Vec::new();
    let (mut total, mut board, mut used) = (0.0, 0.0, 0.0);
    for (k, s) in stock.iter().enumerate() {
        let n = sheets.iter().filter(|sh| sh.stock == k).count();
        if n == 0 {
            continue;
        }
        total += s.price * n as f64;
        board += s.w * s.h * n as f64;
        let price = if s.price > 0.0 { format!(" (${:.2})", s.price * n as f64) } else { String::new() };
        out.push(match s.have {
            Some(h) => i18n::tf("Use {n} of your {h}: {size}{price}", &[("n", &n), ("h", &h), ("size", &size(s.w, s.h)), ("price", &price)]),
            None => i18n::tf("Buy {n}: {size}{price}", &[("n", &n), ("size", &size(s.w, s.h)), ("price", &price)]),
        });
    }
    // what is left of a sheet beyond its parts, as one strip off the top or off the right, whichever is bigger
    let mut off: Option<(f64, f64, f64, usize)> = None;
    for (j, sh) in sheets.iter().enumerate() {
        let s = &stock[sh.stock];
        used += sh.parts.iter().map(|(_, r)| r.w() * r.h()).sum::<f64>();
        let (mx, my) = sh.parts.iter().fold((0.0f64, 0.0f64), |(x, y), (_, r)| (x.max(r.x1), y.max(r.y1)));
        for (w, h) in [(s.w, s.h - my), (s.w - mx, s.h)] {
            if w.min(h) >= 6.0 && off.is_none_or(|o| w * h > o.0) {
                off = Some((w * h, w, h, j));
            }
        }
    }
    let waste = (100.0 * (1.0 - used / board.max(1e-9))).round();
    out.push(if total > 0.0 { i18n::tf("{n} sheet(s), ${total}, {waste} % waste", &[("n", &sheets.len()), ("total", &format!("{total:.2}")), ("waste", &waste)]) } else { i18n::tf("{n} sheet(s), {waste} % waste", &[("n", &sheets.len()), ("waste", &waste)]) });
    if let Some((_, w, h, j)) = off {
        out.push(i18n::tf("Biggest piece left over: about {size}, on sheet {j}", &[("size", &size(w, h)), ("j", &(j + 1))]));
    }
    let band: f64 = parts.iter().map(|p| p.qty as f64 * (p.band.0 as f64 * p.length + p.band.1 as f64 * p.width)).sum();
    if band > 0.0 {
        out.push(i18n::tf("Edge banding: {len} {unit}, before trimming", &[("len", &crate::units::text(doc, band)), ("unit", &crate::units::name(doc))]));
    }
    out
}

/// The plan from the typed parts and sheets; `n` = thickness, space between parts, border (inches). With it, the
/// shopping list. Shared by the dialog and the assistants' `cut_plan` tool.
pub fn work_out(doc: &Document, parts: &str, stock: &str, n: [f64; 3], grain: bool, saw: bool) -> Result<(CutPlanSpec, Vec<String>), String> {
    let parts = crate::cutlist::parse(doc, parts).map_err(|e| i18n::tf("Parts: {e}", &[("e", &e)]))?;
    let stock = parse_stock(stock, doc)?;
    if n[0] <= 0.0 || n[1] < 0.0 || n[2] < 0.0 {
        return Err(i18n::t("Cut plan: give the sheets a thickness.").into());
    }
    if parts.iter().map(|p| p.qty).sum::<usize>() > 400 {
        return Err(i18n::t("Cut plan: 400 parts at most in one plan.").into());
    }
    let sizes: Vec<Size> = parts.iter().flat_map(|p| std::iter::repeat_n((p.length, p.width, p.grain || grain), p.qty)).collect();
    let sheets = plan(&sizes, &stock, n[1], n[2], saw)?;
    let lines = summary(&sheets, &stock, &parts, doc);
    Ok((CutPlanSpec { parts, stock, sheets, t: n[0], margin: n[2], gap: n[1] }, lines))
}

pub struct CutPlanDialog {
    parts: String,
    stock: String,
    grain: bool,
    /// cut on a table saw: straight cuts right across only
    saw: bool,
    /// thickness, space between parts, border
    size: [String; 3],
    /// the inputs the answer below was worked out from, and the answer
    key: String,
    answer: Result<(CutPlanSpec, Vec<String>), String>,
    pub done: Option<CutPlanSpec>,
}

impl CutPlanDialog {
    pub fn new(doc: &Document) -> Self {
        CutPlanDialog {
            parts: i18n::t("Side, 30, 11.25, 2\nTop, 24, 11.25\nBottom, 24, 11.25\nShelf, 22.5, 11, 3").into(),
            stock: "48 x 96 @ 60\n24 x 48 @ 20".into(),
            grain: false,
            saw: false,
            size: [0.75, 0.5, 0.5].map(|v| crate::units::text(doc, v)),
            key: String::new(),
            answer: Err(String::new()),
            done: None,
        }
    }

    fn work_out(&self, doc: &Document) -> Result<(CutPlanSpec, Vec<String>), String> {
        let n = self.size.iter().map(|s| crate::units::get(doc, s, true)).collect::<Result<Vec<f64>, String>>()?;
        work_out(doc, &self.parts, &self.stock, [n[0], n[1], n[2]], self.grain, self.saw)
    }

    /// false = closed
    pub fn ui(&mut self, ctx: &egui::Context, host: &mut Host) -> bool {
        let (mut open, mut ok, mut cancel, mut print) = (true, false, false, false);
        let doc = &host.canvas.doc;
        // worked out again only when something typed changed
        let key = format!("{}\u{1}{}\u{1}{}\u{1}{}{}", self.parts, self.stock, self.size.join("\u{1}"), self.grain, self.saw);
        if key != self.key {
            self.answer = self.work_out(doc);
            self.key = key;
        }
        crate::widgets::Dialog::new(i18n::t("New Cut Plan")).open(&mut open).width(460.0).show(ctx, |ui| {
            ui.label(i18n::tf("Parts, one a line: name, length, width, how many (in {unit})", &[("unit", &crate::units::long_name(doc))]));
            ui.add(egui::TextEdit::multiline(&mut self.parts).desired_rows(4).desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
            hint(ui, i18n::t("A line may go on: \", grain\" keeps that part's length along the grain, then the edges to band: L for each long edge, W for each short one, or all (Side, 30, 11.25, 2, grain, LL)."));
            ui.label(i18n::t("Sheets, one size a line: width x height"));
            ui.add(egui::TextEdit::multiline(&mut self.stock).desired_rows(2).desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
            hint(ui, i18n::t("Add \"x 2\" for sheets or offcuts you already have (used first, never more than you have), and \"@ 60\" for what one costs. A size without a count is bought as often as needed."));
            egui::Grid::new("cutplan").num_columns(2).spacing([14.0, 6.0]).show(ui, |ui| {
                for (i, label) in [i18n::t("Sheet thickness"), i18n::t("Space between parts"), i18n::t("Border at the sheet edge")].iter().enumerate() {
                    ui.label(unit_label(label, doc));
                    crate::units::num_field(ui, label, &mut self.size[i], doc, true, 110.0);
                    ui.end_row();
                }
            });
            crate::widgets::checkbox(ui, &mut self.grain, i18n::t("Keep the grain: every part's length runs along its sheet's long side"));
            crate::widgets::checkbox(ui, &mut self.saw, i18n::t("For a table saw: straight cuts right across only (the printed list gives their order)"));
            ui.add_space(4.0);
            match &self.answer {
                Ok((_, lines)) => {
                    for l in lines {
                        ui.label(egui::RichText::new(l).color(crate::theme::text_strong()));
                    }
                }
                Err(e) => hint(ui, e),
            }
            print = self.answer.is_ok() && ui.button(i18n::t("Print the list…")).on_hover_text(i18n::t("The shopping list, the parts and a picture of every sheet as a page to print")).clicked();
            hint(ui, i18n::t("Opens as a new project: one sheet per board with the parts laid out and named, cut out with a 1/4 in end mill and tabs. The space between parts must hold the bit."));
            let (o, c) = crate::widgets::ok_cancel(ui);
            ok = o;
            cancel = c;
        });
        if cancel {
            return false;
        }
        if let (true, Ok((spec, _))) = (print, &self.answer) {
            *host.message = crate::setupsheet::open_page("cut_plan.html", &report(spec, &host.canvas.doc), i18n::t("Cut plan"));
        }
        if ok {
            match &self.answer {
                Ok((spec, _)) => {
                    self.done = Some(spec.clone());
                    return false;
                }
                Err(e) => *host.message = e.clone(),
            }
        }
        open
    }
}

/// Fills an empty canvas with the plan. Returns the shopping list, for the status line.
pub fn build(c: &mut Canvas, s: &CutPlanSpec) -> String {
    let lines = summary(&s.sheets, &s.stock, &s.parts, &c.doc);
    let names: Vec<String> = s.parts.iter().flat_map(|p| (0..p.qty).map(|k| crate::cutlist::label(p, k))).collect();
    let base = Material { t: s.t, back_of: None, ..c.doc.material.clone() };
    c.doc.sheets = s.sheets.iter().map(|sh| {
        let st = &s.stock[sh.stock];
        let size = format!("{} × {}", crate::units::text(&c.doc, st.w), crate::units::text(&c.doc, st.h));
        Material { w: st.w, h: st.h, price: st.price, name: if st.have.is_some() { i18n::tf("{size} (have)", &[("size", &size)]) } else { size }, ..base.clone() }
    }).collect();
    c.doc.material = c.doc.sheets[0].clone();
    c.doc.active_sheet = 0;
    let layers = (c.doc.layer_named(i18n::t("Cut list")), c.doc.layer_named(i18n::t("Part labels")));
    for (j, sh) in s.sheets.iter().enumerate() {
        for (i, r) in &sh.parts {
            for id in crate::cutlist::add_part(&mut c.doc, names[*i].clone(), r.x0, r.y0, r.w(), r.h(), layers) {
                c.doc.find_mut(id).unwrap().sheet = j as i32;
            }
        }
    }
    let mill = bit(c, ToolType::EndMill, 0.25, i18n::t("1/4 End Mill (0.25 inch)"));
    c.doc.ops = vec![Op { kind: OpType::Profile, name: i18n::t("Cut out parts").into(), tool: mill, layer_scope: layers.0, depth: s.t, side: Side::Outside, tabs: true, tab_count: 4, tab_corners: true, ..Default::default() }];
    c.sel.clear();
    c.mutated();
    i18n::tf("Cut plan: {lines}. Each sheet is a tab under the drawing.", &[("lines", &lines.join(" · "))])
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The plan as a page to print: what to buy, the parts, a picture of every sheet and, for a table saw, the cuts
/// in order.
pub fn report(s: &CutPlanSpec, doc: &Document) -> String {
    let n = |v: f64| { let t = crate::units::text(doc, v); if t.contains('.') { t.trim_end_matches('0').trim_end_matches('.').to_string() } else { t } };
    let names: Vec<String> = s.parts.iter().flat_map(|p| (0..p.qty).map(|k| crate::cutlist::label(p, k))).collect();
    let mut h = format!("<!doctype html><meta charset=utf-8><title>{t}</title><style>body{{font:14px system-ui,sans-serif;margin:24px;color:#111}}h1{{font-size:22px}}h2{{font-size:16px;margin-top:28px;break-after:avoid}}table{{border-collapse:collapse}}td,th{{border:1px solid #bbb;padding:3px 9px;text-align:left}}svg{{max-width:100%;max-height:520px;border:1px solid #111;background:#f4f1ea;break-inside:avoid}}li{{margin:2px 0}}</style><h1>{t}</h1><ul>", t = esc(i18n::t("Cut plan")));
    for l in summary(&s.sheets, &s.stock, &s.parts, doc) {
        h += &format!("<li>{}</li>", esc(&l));
    }
    h += &format!("</ul><p>{}</p><h2>{}</h2><table><tr>", esc(&i18n::tf("Sizes in {unit}. Sheets are {t} thick.", &[("unit", &crate::units::long_name(doc)), ("t", &n(s.t))])), esc(i18n::t("Parts")));
    for c in [i18n::t("Part"), i18n::t("Length"), i18n::t("Width"), i18n::t("How many"), i18n::t("Grain"), i18n::t("Edges to band")] {
        h += &format!("<th>{}</th>", esc(c));
    }
    for p in &s.parts {
        let band = match p.band { (0, 0) => String::new(), (l, w) => i18n::tf("{l} long, {w} short", &[("l", &l), ("w", &w)]) };
        h += &format!("<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td>", esc(&p.name), n(p.length), n(p.width), p.qty, if p.grain { esc(i18n::t("along the length")) } else { String::new() }, esc(&band));
    }
    h += "</table>";
    for (j, sh) in s.sheets.iter().enumerate() {
        let st = &s.stock[sh.stock];
        h += &format!("<h2>{}</h2>", esc(&i18n::tf("Sheet {j}: {w} × {h}", &[("j", &(j + 1)), ("w", &n(st.w)), ("h", &n(st.h))])));
        h += &format!("<svg viewBox=\"0 0 {} {}\" width=\"{}\">", st.w, st.h, (st.w * 9.0).round());
        for (i, r) in &sh.parts {
            let f = (r.w().min(r.h()) * 0.2).min(r.w().max(r.h()) / (names[*i].chars().count() as f64 * 0.62 + 1.0)).clamp(0.4, 2.2);
            let (cx, cy) = ((r.x0 + r.x1) / 2.0, st.h - (r.y0 + r.y1) / 2.0);
            let turn = if r.h() > r.w() { format!(" transform=\"rotate(-90 {cx} {cy})\"") } else { String::new() };
            h += &format!("<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#fff\" stroke=\"#111\" stroke-width=\"0.12\"/><text x=\"{cx}\" y=\"{cy}\" font-size=\"{f:.2}\" text-anchor=\"middle\"{turn}><tspan x=\"{cx}\">{}</tspan><tspan x=\"{cx}\" dy=\"1.15em\">{} × {}</tspan></text>", r.x0, st.h - r.y1, r.w(), r.h(), esc(&names[*i]), n(r.w()), n(r.h()));
        }
        h += "</svg>";
        if !sh.cuts.is_empty() {
            h += &format!("<p>{}</p><ol>", esc(&if s.margin > 0.0 { i18n::tf("Cuts in order. First trim {m} off every edge.", &[("m", &n(s.margin))]) } else { i18n::t("Cuts in order.").to_string() }));
            for c in &sh.cuts {
                let (w, ht) = (c.piece.w(), c.piece.h());
                // the two pieces a cut makes; the kerf comes off the second
                let (a, b) = if c.vertical { ((c.at, ht), (w - c.at - s.gap, ht)) } else { ((w, c.at), (w, ht - c.at - s.gap)) };
                h += &format!("<li>{}</li>", esc(&i18n::tf("The {w} × {h} piece: cut it into {aw} × {ah} and about {bw} × {bh}", &[("w", &n(w)), ("h", &n(ht)), ("aw", &n(a.0)), ("ah", &n(a.1)), ("bw", &n(b.0)), ("bh", &n(b.1))])));
            }
            h += "</ol>";
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use gcarve_core::geom::bounds;

    #[test]
    fn sheets_read_sizes_counts_and_prices() {
        let doc = Document::default();
        let s = parse_stock("48 x 96 @ $60\n# offcuts\n24x48x2\n", &doc).unwrap();
        assert_eq!(s, vec![Stock { w: 48.0, h: 96.0, have: None, price: 60.0 }, Stock { w: 24.0, h: 48.0, have: Some(2), price: 0.0 }]);
        assert!(parse_stock("48", &doc).unwrap_err().starts_with("Sheets, line 1"));
        assert!(parse_stock("48 x 96 x 0", &doc).is_err() && parse_stock("", &doc).is_err());
    }

    #[test]
    fn the_plan_uses_stock_on_hand_first_then_the_cheapest_sheets_and_no_part_overlaps_or_leaves_its_sheet() {
        // 12 parts of 20 × 30: one free offcut takes 1, a full sheet takes 6, the last few go on the small size
        let sizes = vec![(30.0, 20.0, false); 12];
        let stock = vec![Stock { w: 48.0, h: 96.0, have: None, price: 60.0 }, Stock { w: 24.0, h: 48.0, have: None, price: 20.0 }, Stock { w: 22.0, h: 32.0, have: Some(1), price: 0.0 }];
        let (gap, margin) = (0.5, 0.5);
        let sheets = plan(&sizes, &stock, gap, margin, false).unwrap();
        assert_eq!(sheets[0].stock, 2, "the offcut on hand goes first");
        assert_eq!(sheets.iter().filter(|s| s.stock == 2).count(), 1, "and only the one there is");
        let mut seen: Vec<usize> = sheets.iter().flat_map(|s| s.parts.iter().map(|p| p.0)).collect();
        seen.sort();
        assert_eq!(seen, (0..12).collect::<Vec<_>>(), "every part once");
        for sh in &sheets {
            let st = &stock[sh.stock];
            for (k, (_, a)) in sh.parts.iter().enumerate() {
                assert!(a.x0 >= margin - 1e-6 && a.y0 >= margin - 1e-6 && a.x1 <= st.w - margin + 1e-6 && a.y1 <= st.h - margin + 1e-6, "{a:?} inside the border");
                for (_, b) in &sh.parts[k + 1..] {
                    assert!(a.x1 + gap <= b.x0 + 1e-3 || b.x1 + gap <= a.x0 + 1e-3 || a.y1 + gap <= b.y0 + 1e-3 || b.y1 + gap <= a.y0 + 1e-3, "parts keep the gap: {a:?} {b:?}");
                }
            }
        }
        // 11 parts left after the offcut: a full sheet holds 6 ($10 a part), the small one 1 ($20 a part)
        assert_eq!(sheets.iter().filter(|s| s.stock == 0).count(), 2, "{sheets:?}");
        let lines = summary(&sheets, &stock, &[], &Document::default());
        assert!(lines.iter().any(|l| l.starts_with("Buy 2: 48")) && lines.iter().any(|l| l.starts_with("Use 1 of your 1")), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("$120.00")), "{lines:?}");
        assert_eq!(sheets.iter().map(|s| s.parts.len()).collect::<Vec<_>>(), [1, 6, 5], "six to a full sheet, stood up two across");
        // grain kept: a part's length runs along the sheet's long side, so this one can't turn to fit
        let wide = [Stock { w: 40.0, h: 30.0, have: None, price: 0.0 }];
        assert!(plan(&[(28.0, 35.0, true)], &wide, 0.5, 0.5, false).is_err());
        assert!(plan(&[(28.0, 35.0, false)], &wide, 0.5, 0.5, false).is_ok());
        let tall = plan(&[(30.0, 20.0, true)], &[Stock { w: 24.0, h: 48.0, have: None, price: 0.0 }], 0.5, 0.5, false).unwrap();
        assert!(tall[0].parts[0].1.h() > 29.9, "length along the 48");
        // 300 parts are planned at once
        let many: Vec<Size> = (0..300).map(|i| (6.0 + (i % 7) as f64 * 3.0, 4.0 + (i % 5) as f64 * 2.5, false)).collect();
        assert_eq!(plan(&many, &stock[..2], gap, margin, false).unwrap().iter().map(|s| s.parts.len()).sum::<usize>(), 300);
        // stock on hand runs out
        assert!(plan(&sizes, &stock[2..], gap, margin, false).unwrap_err().contains("11 part(s)"));
    }

    #[test]
    fn a_table_saw_plan_is_made_of_cuts_right_across_that_end_in_exactly_the_parts() {
        let sizes: Vec<Size> = (0..40).map(|i| (8.0 + (i % 6) as f64 * 4.5, 5.0 + (i % 4) as f64 * 3.0, i % 3 == 0)).collect();
        let stock = [Stock { w: 48.0, h: 96.0, have: None, price: 0.0 }];
        let (kerf, margin) = (0.125, 0.25);
        let sheets = plan(&sizes, &stock, kerf, margin, true).unwrap();
        assert_eq!(sheets.iter().map(|s| s.parts.len()).sum::<usize>(), 40);
        for sh in &sheets {
            // replay the cuts on the trimmed sheet: every cut must be on a piece that is lying there
            let mut pieces = vec![Rect { x0: margin, y0: margin, x1: 48.0 - margin, y1: 96.0 - margin }];
            let same = |a: &Rect, b: &Rect| (a.x0 - b.x0).abs() < 1e-6 && (a.y0 - b.y0).abs() < 1e-6 && (a.x1 - b.x1).abs() < 1e-6 && (a.y1 - b.y1).abs() < 1e-6;
            for c in &sh.cuts {
                let k = pieces.iter().position(|p| same(p, &c.piece)).unwrap_or_else(|| panic!("cut on a piece that is not there: {c:?}"));
                let p = pieces.swap_remove(k);
                assert!(c.at > 0.0 && c.at < if c.vertical { p.w() } else { p.h() }, "{c:?}");
                if c.vertical {
                    pieces.extend([Rect { x1: p.x0 + c.at, ..p }, Rect { x0: p.x0 + c.at + kerf, ..p }]);
                } else {
                    pieces.extend([Rect { y1: p.y0 + c.at, ..p }, Rect { y0: p.y0 + c.at + kerf, ..p }]);
                }
            }
            for (i, r) in &sh.parts {
                assert!(pieces.iter().any(|p| same(p, r)), "part {i} {r:?} is one of the pieces the cuts leave");
                let (l, b, grain) = sizes[*i];
                assert!(!grain || (r.h() - l).abs() < 1e-6, "grain: length {l} along the 96, got {} × {} ({b})", r.w(), r.h());
            }
        }
    }

    #[test]
    fn the_printed_list_names_every_part_the_banding_and_the_saw_cuts_and_keeps_names_as_text() {
        let doc = Document::default();
        let d = CutPlanDialog { parts: "Side <b>, 30, 11.25, 2, grain, LL\nTop, 24, 11.25, 1, , all".into(), stock: "48 x 96 @ 60".into(), saw: true, ..CutPlanDialog::new(&doc) };
        let (spec, lines) = d.work_out(&doc).unwrap();
        // 2 sides × 2 long edges × 30 + the top all round (2 × 24 + 2 × 11.25)
        assert!(lines.iter().any(|l| l.starts_with("Edge banding: 190.500 in")), "{lines:?}");
        let page = report(&spec, &doc);
        if let Ok(out) = std::env::var("GCARVE_CUTPLAN_HTML") {
            let d = CutPlanDialog { saw: true, ..CutPlanDialog::new(&doc) };
            std::fs::write(out, report(&d.work_out(&doc).unwrap().0, &doc)).unwrap();
        }
        assert!(page.contains("Side &lt;b&gt; 1/2") && !page.contains("<b>"), "names are text, never markup");
        assert!(page.contains("Buy 1: 48") && page.contains("<svg") && page.contains("2 long, 0 short") && page.contains("along the length"));
        assert!(page.contains("Cuts in order. First trim 0.5 off every edge.") && page.matches("<li>The ").count() == spec.sheets[0].cuts.len() && !spec.sheets[0].cuts.is_empty());
        // no saw, no cut order
        let (plain, _) = CutPlanDialog { saw: false, ..d }.work_out(&doc).unwrap();
        assert!(plain.sheets.iter().all(|s| s.cuts.is_empty()) && !report(&plain, &doc).contains("Cuts in order"));
    }

    #[test]
    fn a_cut_plan_opens_as_sheets_of_their_own_sizes_with_named_parts_and_clean_toolpaths() {
        let mut c = Canvas::default();
        let d = CutPlanDialog { parts: "Side, 30, 11.25, 6\nTop, 46, 20, 4\nCleat, 20, 3, 5".into(), stock: "48 x 96 @ 60\n24 x 48 x 1".into(), ..CutPlanDialog::new(&c.doc) };
        let (spec, _) = d.work_out(&c.doc).unwrap();
        let msg = build(&mut c, &spec);
        assert!(msg.starts_with("Cut plan: ") && msg.contains("Buy "), "{msg}");
        assert_eq!(c.doc.sheets.len(), spec.sheets.len());
        assert!(c.doc.sheets.iter().any(|m| m.w == 24.0 && m.name.ends_with("(have)")) && c.doc.sheets.iter().any(|m| m.w == 48.0 && m.price == 60.0));
        let cut = c.doc.layers.iter().position(|l| l.name == "Cut list").unwrap() as i32;
        let parts: Vec<_> = c.doc.shapes.iter().filter(|s| s.layer == cut).collect();
        assert_eq!(parts.len(), 15);
        for p in &parts {
            let (m, b) = (&c.doc.sheets[p.sheet as usize], bounds(&p.c));
            assert!(b.x0 >= 0.49 && b.y0 >= 0.49 && b.x1 <= m.w - 0.49 && b.y1 <= m.h - 0.49, "{b:?} on its {} × {} sheet", m.w, m.h);
        }
        assert!(c.doc.texts.len() >= 10, "parts carry their names: {}", c.doc.texts.len());
        if let Ok(out) = std::env::var("GCARVE_CUTPLAN_OUT") {
            std::fs::write(out, gcarve_core::project::save_project(&c.doc)).unwrap();
        }
        for j in 0..c.doc.sheets.len() as i32 {
            c.doc.set_active_sheet(j);
            let gen = gcarve_core::pipeline::regenerate(&c.doc);
            assert!(gen.warnings.is_empty(), "sheet {j}: {:?}", gen.warnings);
            assert!(gen.paths.iter().all(|p| !p.is_empty()), "the cut-out cuts on sheet {j}");
        }
    }
}
