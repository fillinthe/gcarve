//! 3D Models (Qt ReliefDialog.qml): import STL, place / size / depth / mirror, remove, and start a 3D Model toolpath.
//! Modeless. Each model is a component: combined in list order (add / subtract / higher / lower), with a lift, a
//! height band and smoothing; a 3D toolpath cuts one or all of them combined (`relief::composite`). Height maps are
//! saved in the project; older projects with only the file path are re-read on the desktop.

#[allow(unused_imports)] // a file may only use it under one cfg
use gcarve_ui::i18n;
use super::{hint, unit_label, Fields, Host};
use crate::widgets::TipExt;
use eframe::egui;
use gcarve_core::document::{Document, Relief};
use gcarve_core::relief::rasterize_relief;

const CELLS: usize = 400_000;
/// `Relief::combine`: how a component goes onto the ones above it in the list (VCarve's combine modes)
const COMBINE: [&str; 4] = ["Add", "Subtract", "Keep the higher", "Keep the lower"]; // i18n

pub enum Next {
    Keep,
    Close,
    /// open a New 3D Model toolpath dialog
    Toolpath,
}

#[derive(Default)]
pub struct ReliefDialog {
    pub cur: usize,
    /// the relief the fields were filled from
    filled: i32,
    name: String,
    f: Fields,
    keep_aspect: bool,
}

impl ReliefDialog {
    /// opened at the model in list place `cur`
    pub fn at(cur: usize) -> Self {
        ReliefDialog { cur, filled: -1, ..Default::default() }
    }
    fn fill(&mut self, doc: &Document, r: &Relief) {
        self.f = Fields::new(doc);
        self.filled = r.id;
        self.name = r.name.clone();
        self.f.set("x", r.x);
        self.f.set("y", r.y);
        self.f.set("w", r.w);
        self.f.set("h", r.h);
        self.f.set("depth", r.depth);
        self.f.set("lift", r.lift);
        self.keep_aspect = true;
    }

    pub fn ui(&mut self, ctx: &egui::Context, host: &mut Host) -> Next {
        let mut open = true;
        let mut next = Next::Keep;
        let mut remove = false;
        let mut import = false;
        let mut apply = false;
        let mut mirror: Option<bool> = None;
        // inbox #236: (cut the part free, side facing up, quarter turns)
        let mut shape: Option<(bool, u8, u8)> = None;
        let mut picture = false;
        let mut pic_edit: Option<(bool, u32, bool)> = None;
        // component settings: (combine, slice low %, slice high %, smoothing)
        let mut comp_edit: Option<(u8, f64, f64, u32)> = None;
        let mut swap: Option<usize> = None;
        let mut outline = false;
        let mut cut_out = false;
        // free turn in degrees about X, Y, Z (None = unchanged); Some from the fields or "Lay flat"
        let mut turn: Option<[f64; 3]> = None;
        // "The file is in" changed: inches per file unit; the model goes back to its true size
        let mut units: Option<f64> = None;
        let doc = &host.canvas.doc;
        if !doc.reliefs.is_empty() {
            self.cur = self.cur.min(doc.reliefs.len() - 1);
            if doc.reliefs[self.cur].id != self.filled {
                let r = doc.reliefs[self.cur].clone();
                self.fill(doc, &r);
            }
        }
        let have = !doc.reliefs.is_empty();
        crate::widgets::Dialog::new(i18n::t("3D Models")).open(&mut open).close_footer().width(520.0).show(ctx, |ui| {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(200.0);
                    egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                        if !have {
                            hint(ui, i18n::t("No 3D models yet"));
                        }
                        for (i, r) in doc.reliefs.iter().enumerate() {
                            let label = if r.height.is_empty() { format!("{}  (file missing)", r.name) } else { r.name.clone() };
                            // after the first: how it goes onto the ones above it
                            let label = if i > 0 { format!("{}  {label}", ["+", "−", "▲", "▼"][r.combine.min(3) as usize]) } else { label };
                            if ui.selectable_label(i == self.cur, label).clicked() {
                                self.cur = i;
                            }
                        }
                    });
                    if doc.reliefs.len() > 1 {
                        ui.horizontal(|ui| {
                            if ui.add_enabled(self.cur > 0, egui::Button::new(i18n::t("Up"))).tip(i18n::t("Components combine from the top of the list down")).clicked() {
                                swap = Some(self.cur - 1);
                            }
                            if ui.add_enabled(self.cur + 1 < doc.reliefs.len(), egui::Button::new(i18n::t("Down"))).clicked() {
                                swap = Some(self.cur);
                            }
                        });
                    }
                });
                ui.add_enabled_ui(have, |ui| {
                    egui::Grid::new("relief").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                        ui.label(i18n::t("Name"));
                        if ui.add(crate::widgets::field(&mut self.name).desired_width(200.0)).lost_focus() {
                            apply = true;
                        }
                        ui.end_row();
                        for (key, label) in [("x", "X"), ("y", "Y"), ("w", i18n::t("Width")), ("h", i18n::t("Height"))] {
                            ui.label(unit_label(label, doc));
                            if self.f.ui(ui, key, doc) {
                                apply = true;
                            }
                            ui.end_row();
                        }
                        ui.label("");
                        crate::widgets::checkbox(ui, &mut self.keep_aspect, i18n::t("Keep proportions")).on_hover_text(i18n::t("A new width or height scales the whole model, its depth too"));
                        ui.end_row();
                        if let Some(r) = doc.reliefs.get(self.cur).filter(|r| r.tris.is_some()) {
                            ui.label(i18n::t("The file is in")).tip(i18n::t("STL and OBJ files don't say their units. Pick the one your CAD program exported in: the model goes to its true size"));
                            ui.horizontal(|ui| {
                                let mut k = UNITS.iter().position(|(u, _)| (u - r.unit).abs() < 1e-9).map_or(3, |k| k as u8);
                                let names = [(0u8, i18n::t("Millimetres")), (1, i18n::t("Inches")), (2, i18n::t("Centimetres")), (3, i18n::t("Sized by hand"))];
                                let shown = if k == 3 { 4 } else { 3 };
                                if super::combo(ui, "relief-unit", &mut k, &names[..shown], 130.0) && k < 3 {
                                    units = Some(UNITS[k as usize].0);
                                }
                                if ui.button(i18n::t("True size")).on_hover_text(i18n::t("Back to the size in the file")).clicked() {
                                    units = Some(if r.unit > 0.0 { r.unit } else { UNITS[0].0 });
                                }
                            });
                            ui.end_row();
                        }
                        ui.label(unit_label(i18n::t("Depth"), doc)).tip(i18n::t("Total carved depth: the model's top sits at the board surface, its base this far down"));
                        if self.f.ui(ui, "depth", doc) {
                            apply = true;
                        }
                        ui.end_row();
                        ui.label("");
                        let mut m = doc.reliefs.get(self.cur).map(|r| r.mirror).unwrap_or(false);
                        if crate::widgets::checkbox(ui, &mut m, i18n::t("Mirror")).changed() {
                            mirror = Some(m);
                        }
                        ui.end_row();
                        if let Some(r) = doc.reliefs.get(self.cur).filter(|r| r.pic.is_empty()) {
                            let (mut free, mut up, spin) = (r.free, r.up, r.spin);
                            ui.label("");
                            if crate::widgets::checkbox(ui, &mut free, i18n::t("Cut the part free"))
                                .on_hover_text(i18n::t("Clears the board round the model down to its lowest point, so the bit reaches sides that taper to the bottom. Then cut it out: Outline as vectors, and a Profile with tabs."))
                                .changed()
                            {
                                shape = Some((free, up, spin));
                            }
                            ui.end_row();
                            ui.label(i18n::t("Side facing up"));
                            ui.horizontal(|ui| {
                                let sides = [(0u8, i18n::t("Top (as drawn)")), (1, i18n::t("Bottom")), (2, i18n::t("Right side")), (3, i18n::t("Left side")), (4, i18n::t("Back")), (5, i18n::t("Front"))];
                                ui.add_enabled_ui(r.tris.is_some(), |ui| {
                                    if super::combo(ui, "relief-up", &mut up, &sides, 130.0) {
                                        shape = Some((free, up, spin));
                                    }
                                    if ui.button(i18n::t("Turn 90°")).on_hover_text(i18n::t("Turns the model a quarter turn on the board")).clicked() {
                                        shape = Some((free, up, (spin + 1) % 4));
                                    }
                                });
                                if r.tris.is_none() {
                                    ui.label(egui::RichText::new(i18n::t("import the model again to turn it")).small().color(crate::theme::text_dim()));
                                }
                            });
                            ui.end_row();
                            ui.label(i18n::t("Tilt (degrees)")).tip(i18n::t("Turns the model freely: about X, then Y, then Z (on the board)"));
                            ui.add_enabled_ui(r.tris.is_some(), |ui| {
                                ui.horizontal(|ui| {
                                    let mut rot = r.rot;
                                    let mut changed = false;
                                    for (k, axis) in ["X ", "Y ", "Z "].iter().enumerate() {
                                        changed |= ui.add(egui::DragValue::new(&mut rot[k]).range(-180.0..=180.0).speed(0.5).max_decimals(1).prefix(*axis).suffix("°")).changed();
                                    }
                                    if changed {
                                        turn = Some(rot);
                                    }
                                });
                            });
                            ui.end_row();
                            ui.label("");
                            ui.add_enabled_ui(r.tris.is_some(), |ui| {
                                ui.horizontal(|ui| {
                                    if ui.button(i18n::t("Lay flat on its biggest face")).on_hover_text(i18n::t("Puts the model's largest flat face down on the board (the side that sat on the bed in your CAD)")).clicked() {
                                        if let Some(rot) = r.tris.as_ref().and_then(|t| gcarve_core::relief::lay_flat_angles(t)) {
                                            shape = Some((free, 0, 0));
                                            turn = Some(rot);
                                        }
                                    }
                                    if r.rot != [0.0; 3] && ui.button(i18n::t("Straighten")).clicked() {
                                        turn = Some([0.0; 3]);
                                    }
                                });
                            });
                            ui.end_row();
                        }
                        if let Some(r) = doc.reliefs.get(self.cur) {
                            let (mut comb, mut lo, mut hi, mut sm) = (r.combine, r.clip_lo * 100.0, r.clip_hi * 100.0, r.smooth);
                            let mut changed = false;
                            let several = doc.reliefs.len() > 1;
                            if several {
                            ui.label(i18n::t("Combine")).tip(i18n::t("How this component goes onto the ones above it in the list when a 3D toolpath cuts all models combined"));
                            let names: Vec<(u8, String)> = COMBINE.iter().enumerate().map(|(i, n)| (i as u8, i18n::tr(n))).collect();
                            let refs: Vec<(u8, &str)> = names.iter().map(|(i, n)| (*i, n.as_str())).collect();
                            changed |= super::combo(ui, "relief-combine", &mut comb, &refs, 200.0);
                            ui.end_row();
                            ui.label(unit_label(i18n::t("Lift"), doc)).tip(i18n::t("Raises this component's base above the board's base, so it stands on top of the others"));
                            if self.f.ui(ui, "lift", doc) {
                                apply = true;
                            }
                            ui.end_row();
                            }
                            ui.label(i18n::t("Keep height (%)")).tip(i18n::t("Keep only this band of the model's height, stretched over its depth. Raise the bottom to cut away a base or background (a zero plane); lower the top to flatten it"));
                            ui.horizontal(|ui| {
                                changed |= ui.add(egui::DragValue::new(&mut lo).range(0.0..=99.0).speed(0.5).prefix(i18n::t("from "))).changed();
                                changed |= ui.add(egui::DragValue::new(&mut hi).range(1.0..=100.0).speed(0.5).prefix(i18n::t("to "))).changed();
                            });
                            ui.end_row();
                            if r.pic.is_empty() {
                                ui.label(i18n::t("Smoothing"));
                                changed |= ui.add(egui::DragValue::new(&mut sm).range(0..=50).suffix(i18n::t(" cells"))).on_hover_text(i18n::t("Softens facets and steps in the model's surface")).changed();
                                ui.end_row();
                            }
                            if changed {
                                comp_edit = Some((comb, lo / 100.0, hi.max(lo + 1.0) / 100.0, sm));
                            }
                        }
                        // a relief made from a picture: how its brightness becomes height
                        if let Some(r) = doc.reliefs.get(self.cur).filter(|r| !r.pic.is_empty()) {
                            let (mut inv, mut smooth, mut levels) = (r.pic_invert, r.pic_smooth, r.pic_levels);
                            ui.label(i18n::t("Picture"));
                            let mut changed = crate::widgets::checkbox(ui, &mut inv, i18n::t("Dark parts stand high")).on_hover_text(i18n::t("Off: light parts stay high (white = the surface). On: a lithophane, thick where dark and thin where light, to hold up to a light behind it")).changed();
                            ui.end_row();
                            ui.label(i18n::t("Smoothing"));
                            changed |= ui.add(egui::DragValue::new(&mut smooth).range(0..=20).suffix(i18n::t(" px"))).on_hover_text(i18n::t("Blurs grain and noise so the surface doesn't step")).changed();
                            ui.end_row();
                            ui.label("");
                            changed |= crate::widgets::checkbox(ui, &mut levels, i18n::t("Auto contrast")).on_hover_text(i18n::t("Stretches the picture's own light and dark over the whole depth")).changed();
                            ui.end_row();
                            if changed {
                                pic_edit = Some((inv, smooth, levels));
                            }
                        }
                    });
                });
            });
            ui.horizontal_wrapped(|ui| {
                if ui.button(i18n::t("Import model…")).clicked() {
                    import = true;
                }
                if ui.button(i18n::t("From a picture…")).on_hover_text(i18n::t("A photo or logo becomes the height: light parts stay high, dark parts are carved deep (or the other way round for a lithophane)")).clicked() {
                    picture = true;
                }
                if ui.add_enabled(have, egui::Button::new(i18n::t("Remove"))).clicked() {
                    remove = true;
                }
                if ui.add_enabled(have, egui::Button::new(i18n::t("Outline as vectors"))).tip(i18n::t("Draws closed vectors round where the models stand above their base (all of them combined): to cut them out, or to keep a 3D toolpath inside")).clicked() {
                    outline = true;
                }
                if ui.add_enabled(have, egui::Button::new(i18n::t("Cut it out with tabs"))).tip(i18n::t("Outlines the models and adds a Profile toolpath that cuts the part out through the board, with 4 tabs holding it")).clicked() {
                    cut_out = true;
                }
            });
            // one row high (a bare right-to-left layout takes all the height left)
            ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 30.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_enabled(have, crate::widgets::Button::new(i18n::t("Add 3D toolpath")).primary(true)).clicked() {
                    next = Next::Toolpath;
                }
            });
            hint(ui, i18n::t("A 3D model comes in at the size in its file, depth included; a picture's footprint is stretched to the width and height and its light and dark map to the depth. Use a ball-nose bit for finishing and an end mill for roughing. A lithophane: tick Dark parts stand high, cut it from white acrylic or Corian and keep the thinnest part about 1 / 16 in thick (board thickness minus depth)."));
        });
        if import {
            host.files.pick_into(ctx, i18n::t("3D models (.stl .3mf .obj .step)"), crate::files::MODEL_EXTS, "stl");
        }
        if picture {
            host.files.pick_into(ctx, i18n::t("Pictures (.png .jpg .webp)"), &["png", "jpg", "jpeg", "webp"], "relief-picture");
        }
        if let Some((inv, smooth, levels)) = pic_edit.filter(|_| have) {
            let doc = &mut host.canvas.doc;
            doc.checkpoint();
            let r = &mut doc.reliefs[self.cur];
            (r.pic_invert, r.pic_smooth, r.pic_levels) = (inv, smooth, levels);
            gcarve_core::relief::rasterize_picture(r);
            host.canvas.touch();
        }
        if let Some(j) = swap.filter(|_| have) {
            let doc = &mut host.canvas.doc;
            doc.checkpoint();
            doc.reliefs.swap(j, j + 1);
            self.cur = if self.cur == j { j + 1 } else { j };
            host.canvas.touch();
        }
        if let Some((comb, lo, hi, sm)) = comp_edit.filter(|_| have) {
            let doc = &mut host.canvas.doc;
            doc.checkpoint();
            let r = &mut doc.reliefs[self.cur];
            (r.combine, r.clip_lo, r.clip_hi, r.smooth) = (comb, lo, hi, sm);
            host.canvas.touch();
        }
        if outline && have {
            host.canvas.doc.checkpoint();
            let n = host.canvas.outline_models().len();
            *host.message = if n == 0 { i18n::t("Nothing stands above the base to outline").into() } else { i18n::tf("Drew {n} outlines round the 3D models", &[("n", &n.to_string())]) };
            host.canvas.mutated();
        }
        if cut_out && have {
            host.canvas.cut_out_models();
            *host.message = host.canvas.status.clone();
            open = false; // the cut-out's form takes over, with the drawing free to place tabs on
        }
        if (apply || mirror.is_some()) && have {
            let doc = &mut host.canvas.doc;
            let vals = ["x", "y", "w", "h", "depth", "lift"].map(|k| self.f.get(k, doc));
            let keep = self.keep_aspect;
            let name = self.name.clone();
            let (_, u, dec) = crate::shell::unit(doc);
            let tol = 0.51 * 10f64.powi(-(dec as i32)) / u;
            doc.checkpoint();
            let r = &mut doc.reliefs[self.cur];
            let aspect = if r.h > 0.0 { r.w / r.h } else { 1.0 };
            // a box counts as edited only when it differs from the model by more than the box shows: the boxes show
            // rounded numbers (9.000 for 228.6 mm), and taking those for edits made every box "changed", so Keep
            // proportions never scaled anything and sizes crept to their rounded values
            let moved = |typed: f64, was: f64| typed.is_finite() && (typed - was).abs() > tol;
            let (w_changed, h_changed) = (moved(vals[2], r.w) && vals[2] > 0.0, moved(vals[3], r.h) && vals[3] > 0.0);
            let (w0, d0) = (r.w, r.depth);
            r.name = name;
            if moved(vals[0], r.x) {
                r.x = vals[0];
            }
            if moved(vals[1], r.y) {
                r.y = vals[1];
            }
            if w_changed {
                r.w = vals[2];
            }
            if h_changed {
                r.h = vals[3];
            }
            if keep && w_changed && !h_changed {
                r.h = r.w / aspect;
            } else if keep && h_changed && !w_changed {
                r.w = r.h * aspect;
            }
            let d_changed = moved(vals[4], r.depth) && vals[4] > 0.0;
            if d_changed {
                r.depth = vals[4];
            }
            // a real part keeps its shape: the depth scales with the footprint unless it was typed too
            if keep && r.unit > 0.0 && (w_changed || h_changed) && !d_changed && w0 > 1e-9 {
                r.depth = d0 * r.w / w0;
            }
            if moved(vals[5], r.lift) {
                r.lift = vals[5];
            }
            if let Some(m) = mirror {
                r.mirror = m;
            }
            let r = r.clone();
            self.fill(doc, &r);
            host.canvas.touch();
        }
        if let (Some(_), None, true) = (turn, shape, have) {
            let r = &host.canvas.doc.reliefs[self.cur];
            shape = Some((r.free, r.up, r.spin));
        }
        if let (Some((free, up, spin)), true) = (shape, have) {
            let doc = &mut host.canvas.doc;
            doc.checkpoint();
            let r = &mut doc.reliefs[self.cur];
            r.free = free;
            let rot = turn.unwrap_or(r.rot);
            if (up, spin, rot) != (r.up, r.spin, r.rot) {
                if let Some(base) = r.tris.clone() {
                    // the model keeps its scale: the footprint (and a true-size model's depth) follow the new pose
                    let was = gcarve_core::relief::extent(&gcarve_core::relief::posed(&base, r));
                    let (scale, depth, mid) = (if was[0] > 1e-9 { r.w / was[0] } else { 0.0 }, r.depth, (r.x + r.w / 2.0, r.y + r.h / 2.0));
                    (r.up, r.spin, r.rot) = (up, spin, rot);
                    gcarve_core::relief::size_to(&base, r, scale);
                    if r.unit <= 0.0 {
                        r.depth = depth; // sized by hand: the depth stays as typed
                    }
                    (r.x, r.y) = (mid.0 - r.w / 2.0, mid.1 - r.h / 2.0);
                    rasterize_relief(&gcarve_core::relief::posed(&base, r), r, CELLS);
                }
            }
            let r = r.clone();
            *host.message = size_note(doc, &r);
            self.fill(doc, &r);
            host.canvas.touch();
        }
        if let (Some(u), true) = (units, have) {
            let doc = &mut host.canvas.doc;
            doc.checkpoint();
            let r = &mut doc.reliefs[self.cur];
            if let Some(base) = r.tris.clone() {
                let mid = (r.x + r.w / 2.0, r.y + r.h / 2.0);
                if gcarve_core::relief::size_to(&base, r, u) {
                    r.unit = u;
                    (r.x, r.y) = (mid.0 - r.w / 2.0, mid.1 - r.h / 2.0);
                }
            }
            let r = r.clone();
            *host.message = size_note(doc, &r);
            self.fill(doc, &r);
            host.canvas.touch();
        }
        if remove && have {
            let doc = &mut host.canvas.doc;
            doc.checkpoint();
            let id = doc.reliefs[self.cur].id;
            doc.reliefs.remove(self.cur);
            doc.ops.retain(|o| o.relief != id);
            self.cur = self.cur.saturating_sub(1);
            self.filled = -1;
            host.canvas.touch();
        }
        if matches!(next, Next::Toolpath) {
            return Next::Toolpath;
        }
        if open { Next::Keep } else { Next::Close }
    }
}

/// Qt Canvas::importRelief: fit into half the board, keep the model's proportions, centre it.
pub fn import_file(name: &str, bytes: &[u8], host: &mut Host) {
    let doc = &mut host.canvas.doc;
    let tris = match crate::files::model_tris(name, bytes) {
        Ok(t) => t,
        Err(e) => {
            host.cloud.report("stl", &crate::files::scrub(&e, name));
            *host.message = i18n::tf("Cannot load the 3D model: {e}", &[("e", &e)]);
            return;
        }
    };
    let stem = std::path::Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| name.to_string());
    let mut r = Relief { id: doc.next_relief_id, name: stem.clone(), source: name.to_string(), ..Default::default() };
    doc.next_relief_id += 1;
    // its true size (ticket #236: every model came in half the board wide and 1/4 in deep, whatever the file said)
    r.unit = gcarve_core::relief::guess_unit(&tris, doc.material.w.max(doc.material.h));
    r.depth = 0.25f64.min(doc.material.t * 0.5); // a flat model (no height) keeps this
    let unit = r.unit;
    if !gcarve_core::relief::size_to(&tris, &mut r, unit) {
        (r.unit, r.w, r.h) = (0.0, doc.material.w * 0.5, doc.material.h * 0.5);
    } else if r.w.max(r.h) > 10.0 * doc.material.w.max(doc.material.h) {
        // over ten boards wide at its true size (a wrong unit or a broken file; error log #411: one miles wide never
        // finished its 3D toolpath): fitted into half the board, proportions kept, the size note says so
        let k = 0.5 * (doc.material.w / r.w).min(doc.material.h / r.h);
        (r.unit, r.w, r.h, r.depth) = (0.0, r.w * k, r.h * k, r.depth * k);
    }
    r.x = (doc.material.w - r.w) / 2.0;
    r.y = (doc.material.h - r.h) / 2.0;
    rasterize_relief(&tris, &mut r, CELLS);
    r.tris = Some(std::sync::Arc::new(tris)); // kept for this session: the model can be turned
    *host.message = size_note(doc, &r);
    // a part far smaller than the board (9 in on a 60 × 96 in sheet was a speck): the view goes to it, with room round it
    let near = (r.w.max(r.h) * 3.0 < doc.material.w.max(doc.material.h)).then(|| { let pad = r.w.max(r.h) * 0.6; gcarve_core::geom::Rect { x0: r.x - pad, y0: r.y - pad, x1: r.x + r.w + pad, y1: r.y + r.h + pad } });
    doc.checkpoint();
    doc.reliefs.push(r);
    host.canvas.touch();
    if near.is_some() {
        host.canvas.zoom_to(near);
    }
}

/// inches per file unit of the "The file is in" choices: mm, in, cm
const UNITS: [(f64, &str); 3] = [(1.0 / 25.4, "mm"), (1.0, "in"), (1.0 / 2.54, "cm")];

/// What size the model is now and what to do when that is wrong or it doesn't fit the board
fn size_note(doc: &Document, r: &Relief) -> String {
    let (uname, u, dec) = crate::shell::unit(doc);
    let size = format!("{:.dec$} × {:.dec$} × {:.dec$} {uname}", r.w * u, r.h * u, r.depth * u);
    let read = UNITS.iter().find(|(v, _)| (v - r.unit).abs() < 1e-9).map_or("", |(_, n)| n);
    let m = &doc.material;
    // short first: the status line shows about 70 characters
    let what = if r.unit == 0.0 {
        i18n::tf("{name}: {size}, fitted to the board", &[("name", &r.name), ("size", &size)])
    } else {
        i18n::tf("{name}: {size} (from {read})", &[("name", &r.name), ("size", &size), ("read", &read)])
    };
    let hint = if r.depth > m.t + 1e-6 {
        i18n::t("Thicker than the board")
    } else if r.w > m.w + 1e-6 || r.h > m.h + 1e-6 {
        i18n::t("Bigger than the board")
    } else {
        i18n::t("Wrong? Set the unit in 3D Models")
    };
    format!("{what}. {hint}")
}

/// A picture becomes a relief (light = high, or dark = high for a lithophane): sized like an imported model, half the
/// board, keeping the picture's shape, centred. The picture is kept in the project (≤ 600 px), so it comes back anywhere.
pub fn import_picture(name: &str, bytes: &[u8], host: &mut Host) {
    let (gray, w, h) = match super::trace::load_gray(name, bytes, 600) {
        Ok(g) => g,
        Err(e) => {
            host.cloud.report("relief picture", &crate::files::scrub(&e, name));
            *host.message = i18n::tf("Cannot read the picture: {e}", &[("e", &e)]);
            return;
        }
    };
    let doc = &mut host.canvas.doc;
    let stem = std::path::Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| name.to_string());
    let mut r = Relief { id: doc.next_relief_id, name: stem.clone(), source: name.to_string(), pic: gcarve_core::photo::b64_encode(&gray), pic_w: w as u32, pic_h: h as u32, ..Default::default() };
    doc.next_relief_id += 1;
    let aspect = w as f64 / h as f64;
    let (max_w, max_h) = (doc.material.w * 0.5, doc.material.h * 0.5);
    r.w = max_w.min(max_h * aspect);
    r.h = r.w / aspect;
    r.x = (doc.material.w - r.w) / 2.0;
    r.y = (doc.material.h - r.h) / 2.0;
    r.depth = 0.2f64.min(doc.material.t * 0.5);
    gcarve_core::relief::rasterize_picture(&mut r);
    doc.checkpoint();
    doc.reliefs.push(r);
    host.canvas.touch();
    *host.message = i18n::tf("Made a relief from {stem}. Set its depth and size in 3D Models, then add a 3D Model toolpath (a ball-nose bit finishes it best).", &[("stem", &stem)]);
}

/// Desktop: reliefs saved as a source path get their height field back after a project load (a picture's is rebuilt
/// by the project loader on every device).
#[cfg(not(target_arch = "wasm32"))]
pub fn rehydrate(doc: &mut Document) {
    for r in &mut doc.reliefs {
        if r.height.is_empty() && r.pic.is_empty() && !r.source.is_empty() {
            if let Ok(tris) = std::fs::read(&r.source).map_err(|e| e.to_string()).and_then(|b| crate::files::model_tris(&r.source, &b)) {
                rasterize_relief(&gcarve_core::relief::posed(&tris, r), r, CELLS);
                r.tris = Some(std::sync::Arc::new(tris));
            }
        }
    }
}
#[cfg(target_arch = "wasm32")]
pub fn rehydrate(_doc: &mut Document) {}
