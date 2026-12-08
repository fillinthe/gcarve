//! Tool Library (Qt ToolsDialog.qml): the project's bits (= the user's saved library), per-material feed presets,
//! chip-load suggestions and the feeds meter. Edits save the library for new projects.

#[allow(unused_imports)] // a file may only use it under one cfg
use gcarve_ui::i18n;
use super::{feed_meter, hint, material_combo, rate_label, unit_label, Fields, Host};
use crate::widgets::TipExt;
use crate::toollib;
use eframe::egui::{self, RichText};
use gcarve_core::document::{Document, FeedPreset, Tool, ToolType};
use gcarve_core::feeds::{FeedAssessment, FeedSuggestion};
use gcarve_core::pipeline;

/// seconds without a change before an edited bit goes into the project (and its toolpaths are worked out again)
const TYPING_PAUSE: f64 = 0.6;

pub struct ToolsDialog {
    pub cur: usize,
    name: String,
    /// the bit's Tool Library folder
    group: String,
    kind: ToolType,
    flutes: String,
    rpm: String,
    slot: String,
    f: Fields,
    // preset being edited
    p_material: String,
    p_rpm: String,
    pub browser: crate::bitbrowser::BitBrowser,
    share_one: super::share::ShareBox,
    share_all: super::share::ShareBox,
    query: String,
    /// the form's text when the bit was loaded / last applied: a different text = the person edited something
    loaded_key: String,
    /// undo point taken for this bit's edits
    editing: bool,
    /// time of the last edit not yet written to the library file
    dirty_since: Option<f64>,
    /// when the form first differed from the project: an edit goes in once typing pauses (inbox #236, typing 12000
    /// RPM reworked a 3D toolpath five times)
    typed_since: Option<(f64, String)>,
}

impl ToolsDialog {
    pub fn new(doc: &Document, cur: usize) -> Self {
        let mut d = ToolsDialog { cur: 0, name: String::new(), group: String::new(), kind: ToolType::EndMill, flutes: "2".into(), rpm: String::new(), slot: String::new(), f: Fields::new(doc), p_material: doc.material.kind.clone(), p_rpm: String::new(), browser: Default::default(), share_one: Default::default(), share_all: Default::default(), query: String::new(), loaded_key: String::new(), editing: false, dirty_since: None, typed_since: None };
        d.load(doc, cur);
        d
    }

    fn load(&mut self, doc: &Document, i: usize) {
        let Some(t) = doc.tools.get(i) else { return };
        self.cur = i;
        self.name = t.name.clone();
        self.group = t.group.clone();
        self.kind = t.kind;
        self.flutes = t.flutes.to_string();
        self.rpm = t.rpm.to_string();
        self.slot = t.slot.to_string();
        self.f.set_fine("diameter", t.diameter);
        self.f.set_raw("angle", t.angle);
        if t.kind == ToolType::TaperedBall {
            self.f.map.insert("angle".into(), super::fmt_len(t.angle)); // a taper like 5.12° keeps its decimals
        }
        self.f.set_fine("radius", t.radius);
        self.f.set_fine("cutLength", t.cut_length);
        self.f.set_fine("stickOut", t.stick_out);
        self.f.set_fine("holderDia", t.holder_dia);
        self.f.set_fine("pierceHeight", t.pierce_height);
        self.f.set_raw("pierceDelay", t.pierce_delay);
        self.f.set_fine("cutHeight", t.cut_height);
        self.f.set("stepdown", t.stepdown);
        self.f.set_rate("feedXY", t.feed_xy);
        self.f.set_rate("feedZ", t.feed_z);
        let hit = t.presets.iter().find(|p| p.material.eq_ignore_ascii_case(&self.p_material));
        self.f.set_rate("pFeedXY", hit.map(|p| p.feed_xy).unwrap_or(t.feed_xy));
        self.f.set_rate("pFeedZ", hit.map(|p| p.feed_z).unwrap_or(t.feed_z));
        self.f.set("pStepdown", hit.map(|p| p.stepdown).unwrap_or(t.stepdown));
        self.p_rpm = hit.map(|p| p.rpm).unwrap_or(t.rpm).to_string();
        self.loaded_key = self.edit_key();
        self.editing = false;
    }

    /// The form's numbers into the selected bit (one undo point per bit and editing session); false = nothing to do
    fn apply_edit(&mut self, doc: &mut Document) -> bool {
        if self.cur >= doc.tools.len() {
            return false;
        }
        if !std::mem::replace(&mut self.editing, true) {
            doc.checkpoint();
        }
        let old = &doc.tools[self.cur];
        let mut t = self.tool(doc, old);
        // feeds typed here are what the bit cuts at from now on (they used to lose to the automatic suggestion
        // until a material preset was saved); 0.5 % covers a number shown rounded in mm and read back
        let moved = |a: f64, b: f64| (a - b).abs() > 0.005 * a.abs().max(b.abs()).max(1e-9);
        t.own_feeds |= moved(t.feed_xy, old.feed_xy) || moved(t.feed_z, old.feed_z) || moved(t.stepdown, old.stepdown) || t.rpm != old.rpm;
        doc.tools[self.cur] = t;
        true
    }

    /// everything the bit form edits, as one string (not the material preset fields)
    fn edit_key(&self) -> String {
        let f: String = ["diameter", "angle", "radius", "cutLength", "stickOut", "holderDia", "pierceHeight", "pierceDelay", "cutHeight", "stepdown", "feedXY", "feedZ"].iter().map(|k| format!("{}|", self.f.text(k))).collect();
        format!("{f}{}|{}|{:?}|{}|{}|{}", self.name, self.group, self.kind, self.flutes, self.rpm, self.slot)
    }

    fn spec(&self, doc: &Document) -> gcarve_core::feeds::Cutter {
        // a tapered ball nose cuts with its tip: chip loads by the tip ball (Tool::cut_diameter)
        let t = Tool { kind: self.kind, diameter: self.f.get_or("diameter", doc, 0.25), radius: self.f.get_or("radius", doc, 0.0), angle: self.f.raw_or("angle", 5.0), ..Default::default() };
        gcarve_core::feeds::Cutter { vbit: self.kind == ToolType::VBit, diameter: t.cut_diameter(), flutes: self.flutes.trim().parse().unwrap_or(2) }
    }
    fn advice(&self, doc: &Document, material: &str, fxy: &str, fz: &str, rpm: &str, step: &str) -> (FeedSuggestion, FeedAssessment) {
        let c = self.spec(doc);
        let t = Tool { kind: self.kind, diameter: c.diameter, flutes: c.flutes, chip_loads: doc.tools.get(self.cur).map(|t| t.chip_loads.clone()).unwrap_or_default(), ..Default::default() };
        let mut d = doc.clone();
        d.material.kind = material.to_string(); // presets are per material name
        let s = pipeline::suggest(&d, &t);
        let a = pipeline::assess(&d, &t, self.f.rate_or(fxy, 0.0), self.f.rate_or(fz, 0.0), rpm.trim().parse().unwrap_or(0), self.f.get_or(step, doc, 0.0));
        (s, a)
    }

    fn tool(&self, doc: &Document, base: &Tool) -> Tool {
        Tool {
            name: self.name.clone(),
            group: self.group.trim().to_string(),
            kind: self.kind,
            diameter: self.f.get_or("diameter", doc, base.diameter).max(0.001),
            angle: self.f.raw_or("angle", base.angle),
            radius: self.f.get_or("radius", doc, base.radius).max(0.0),
            cut_length: self.f.get_or("cutLength", doc, base.cut_length).max(0.0),
            stick_out: self.f.get_or("stickOut", doc, base.stick_out).max(0.0),
            holder_dia: self.f.get_or("holderDia", doc, base.holder_dia).max(0.0),
            pierce_height: self.f.get_or("pierceHeight", doc, base.pierce_height).max(0.0),
            pierce_delay: self.f.raw_or("pierceDelay", base.pierce_delay).max(0.0),
            cut_height: self.f.get_or("cutHeight", doc, base.cut_height).max(0.0),
            stepdown: self.f.get_or("stepdown", doc, base.stepdown).max(0.0),
            feed_xy: self.f.rate_or("feedXY", base.feed_xy).max(0.0),
            feed_z: self.f.rate_or("feedZ", base.feed_z).max(0.0),
            rpm: self.rpm.trim().parse().unwrap_or(base.rpm),
            flutes: self.flutes.trim().parse::<i32>().unwrap_or(2).max(1),
            slot: self.slot.trim().parse::<i32>().unwrap_or(base.slot).max(0),
            ..base.clone()
        }
    }

    /// false = closed
    pub fn ui(&mut self, ctx: &egui::Context, host: &mut Host) -> bool {
        let mut open = true;
        enum Act {
            Load(usize),
            Delete,
            Duplicate,
            SavePreset,
            RemovePreset,
            Import,
            Export,
            AddBit(Box<Tool>),
            /// a drawn side profile for this bit (None = back to the plain shape)
            Form(Option<Vec<gcarve_core::geom::Pt>>),
        }
        let mut act: Option<Act> = None;
        let doc = &host.canvas.doc;
        if self.cur >= doc.tools.len() {
            self.cur = doc.tools.len().saturating_sub(1);
        }
        let board = doc.material.kind.clone();
        let slots = toollib::machine_slots(doc);
        let (base_s, base_a) = self.advice(doc, &board, "feedXY", "feedZ", &self.rpm, "stepdown");
        let (pre_s, pre_a) = self.advice(doc, &self.p_material.clone(), "pFeedXY", "pFeedZ", &self.p_rpm, "pStepdown");
        let unit = if doc.bare_unit_in > 0.0 { doc.bare_unit_in } else { 1.0 };
        let unit_name = crate::units::name(doc);
        let used = |i: usize| doc.ops.iter().filter(|o| o.tool as usize == i || (o.clear_tool >= 0 && o.clear_tool as usize == i)).count();
        let q = self.query.trim().to_lowercase();
        let mut shown: Vec<usize> = (0..doc.tools.len()).filter(|&i| q.is_empty() || format!("{} {} {}", doc.tools[i].name, kind_label(&doc.tools[i]), doc.tools[i].group).to_lowercase().contains(&q)).collect();
        // folders: bits without one first, then each folder A–Z under its heading (list order kept inside)
        shown.sort_by(|&a, &b| doc.tools[a].group.to_lowercase().cmp(&doc.tools[b].group.to_lowercase()));
        let foldered = shown.iter().any(|&i| !doc.tools[i].group.is_empty());
        crate::widgets::Dialog::new(i18n::t("Tool Library")).width(900.0).open(&mut open).close_footer().show(ctx, |ui| {
            ui.horizontal_top(|ui| {
                // ---- the library: search, rows with size / type / use, then the actions
                ui.vertical(|ui| {
                    ui.set_width(290.0);
                    ui.add(crate::widgets::field(&mut self.query).hint_text(i18n::t("Search your bits…")).desired_width(290.0));
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical().max_height(crate::widgets::list_height(ui, 250.0)).id_salt("tools-list").show(ui, |ui| {
                        ui.set_width(290.0);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        let mut heading: Option<String> = None;
                        for &i in &shown {
                            let t = &doc.tools[i];
                            if foldered && heading.as_deref() != Some(t.group.to_lowercase().as_str()) {
                                heading = Some(t.group.to_lowercase());
                                ui.add_space(4.0);
                                ui.label(RichText::new(if t.group.is_empty() { i18n::t("No folder") } else { t.group.as_str() }).small().family(crate::widgets::bold_family()).color(crate::theme::text_dim()));
                            }
                            let (r, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 44.0), egui::Sense::click());
                            let on = i == self.cur;
                            if on || resp.hovered() {
                                ui.painter().rect_filled(r, 5.0, if on { crate::theme::accent() } else { crate::theme::row_hover() });
                            }
                            crate::bitbrowser::bit_icon(ui.painter(), egui::Rect::from_min_size(r.left_top() + egui::vec2(8.0, 6.0), egui::vec2(16.0, 32.0)), crate::bitbrowser::tool_family(t), Some(t.angle));
                            let sub_col = if on { egui::Color32::from_white_alpha(200) } else { crate::theme::text_dim() };
                            let name = if slots > 0 { format!("{}  {}", slot_text(t.slot), t.name) } else { t.name.clone() };
                            let p = ui.painter_at(r);
                            p.text(r.left_top() + egui::vec2(34.0, 15.0), egui::Align2::LEFT_CENTER, name, crate::theme::font(13.0), crate::theme::text());
                            let n = used(i);
                            let sub = format!("{} · Ø {} {} · {}F{}", kind_label(t), super::fmt_len(t.diameter / unit), unit_name, t.flutes, if n > 0 { format!(" · {n} toolpath{}", if n == 1 { "" } else { "s" }) } else { String::new() });
                            p.text(r.left_top() + egui::vec2(34.0, 31.0), egui::Align2::LEFT_CENTER, sub, crate::theme::font(11.0), sub_col);
                            if resp.clicked() {
                                act = Some(Act::Load(i));
                            }
                        }
                        if shown.is_empty() {
                            hint(ui, i18n::t("No bit matches. Clear the search, or add one from the catalog."));
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.add(crate::widgets::Button::new(i18n::t("Add a bit…")).primary(true)).tip(i18n::t("Pick the kind and the size, then add a plain bit or a maker's exact one (Whiteside, Amana, SpeTool, Onsrud and more)")).clicked() {
                            self.browser.mm = doc.bare_unit_in > 0.0 && doc.bare_unit_in < 0.1;
                            self.browser.open = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button(i18n::t("Duplicate")).clicked() {
                            act = Some(Act::Duplicate);
                        }
                        let n = used(self.cur);
                        let del = if n > 0 { i18n::tf("Delete ({n} toolpath{s} switch)", &[("n", &n), ("s", &(if n == 1 { "" } else { "s" }))]) } else { i18n::t("Delete").into() };
                        if ui.add_enabled(doc.tools.len() > 1, egui::Button::new(del)).clicked() {
                            act = Some(Act::Delete);
                        }
                    });
                    ui.add_space(4.0);
                    egui::CollapsingHeader::new(i18n::t("Import, export, share")).id_salt("tools-more").show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button(i18n::t("Import…")).tip(i18n::t("GCarve bit library (.json), a Fusion 360 tools.json or a Vectric tool database (.vtdb)")).clicked() {
                                act = Some(Act::Import);
                            }
                            if ui.button(i18n::t("Export…")).clicked() {
                                act = Some(Act::Export);
                            }
                        });
                        if let Some(t) = doc.tools.get(self.cur) {
                            let one = std::slice::from_ref(t);
                            self.share_one.ui(ui, host.cloud, i18n::t("this bit"), "bits", &t.name, || crate::library::bits_json(one));
                        }
                        self.share_all.ui(ui, host.cloud, "all bits", "bits", &format!("{} bits", doc.tools.len()), || crate::library::bits_json(&doc.tools));
                    });
                    hint(ui, i18n::t("Changes save as you type."));
                });
                ui.separator();
                // ---- the selected bit
                ui.vertical(|ui| {
                    ui.set_min_width(560.0);
                    let cur = doc.tools.get(self.cur);
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(egui::vec2(30.0, 48.0), egui::Sense::hover());
                        if let Some(t) = cur {
                            crate::bitbrowser::bit_icon(ui.painter(), r, crate::bitbrowser::tool_family(t), Some(self.f.raw_or("angle", t.angle)));
                        }
                        ui.vertical(|ui| {
                            ui.add(crate::widgets::field(&mut self.name).desired_width(440.0).font(crate::theme::font(15.0)));
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(i18n::t("Folder")).small().color(crate::theme::text_dim()));
                                ui.add(crate::widgets::field(&mut self.group).desired_width(120.0).hint_text(i18n::t("none (e.g. V-bits)")));
                                // VCarve's tool name format: a pattern of the bit's own numbers, kept on this device
                                ui.label(RichText::new(i18n::t("Name pattern")).small().color(crate::theme::text_dim()));
                                let (fmt, r) = super::stored_field(ui, NAME_FMT_KEY, DEFAULT_NAME_FMT, |t| crate::widgets::field(t).desired_width(190.0));
                                r.on_hover_text("Name pattern: {type} {diameter} {angle} {flutes} {radius}");
                                if ui.button(i18n::t("Rename")).on_hover_text(i18n::t("Rename this bit from the pattern")).clicked() {
                                    if let Some(t) = doc.tools.get(self.cur) {
                                        let shown = Tool { kind: self.kind, diameter: self.f.get_or("diameter", doc, t.diameter), angle: self.f.raw_or("angle", t.angle), radius: self.f.get_or("radius", doc, t.radius), flutes: self.flutes.trim().parse().unwrap_or(t.flutes), ..t.clone() };
                                        self.name = bit_name(&shown, &fmt, doc);
                                    }
                                }
                            });
                            let n = used(self.cur);
                            let text = if n == 0 { i18n::t("Not used by any toolpath in this project").to_string() } else { i18n::tf("Used by {n} toolpath{s} in this project", &[("n", &n), ("s", &(if n == 1 { "" } else { "s" }))]) };
                            ui.label(RichText::new(text).small().color(crate::theme::text_dim()));
                        });
                    });
                    ui.add_space(8.0);
                    ui.horizontal_top(|ui| {
                        card(ui, i18n::t("Shape"), 270.0, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 2.0;
                                let was = self.kind;
                                // the torch only for plasma work: a router user saw it among the bits (UX review 2026-11-27)
                                let plasma = self.kind == ToolType::Plasma || doc.material.post.starts_with("plasma") || doc.tools.iter().any(|t| t.kind == ToolType::Plasma);
                                for (k, label) in [(ToolType::EndMill, i18n::t("End mill")), (ToolType::VBit, i18n::t("V-bit")), (ToolType::BallNose, i18n::t("Ball nose")), (ToolType::TaperedBall, i18n::t("Tapered ball")), (ToolType::RoundOver, i18n::t("Round-over")), (ToolType::Plasma, i18n::t("Plasma torch"))] {
                                    if k == ToolType::Plasma && !plasma {
                                        continue;
                                    }
                                    ui.selectable_value(&mut self.kind, k, label);
                                }
                                // a V-bit's 90° or no tip size makes no tapered ball nose: start from a common one
                                if self.kind == ToolType::TaperedBall && was != self.kind {
                                    if !(0.25..30.0).contains(&self.f.raw_or("angle", 90.0)) {
                                        self.f.map.insert("angle".into(), "5".into());
                                    }
                                    if self.f.get_or("radius", doc, 0.0) <= 0.0 {
                                        self.f.set_fine("radius", 0.25 / 25.4);
                                    }
                                }
                            });
                            // custom form cutter: the selected open vector, drawn as the bit's side view from the tip
                            ui.horizontal(|ui| {
                                let form = doc.tools.get(self.cur).map_or(0, |t| t.form.len());
                                if form > 0 {
                                    ui.label(RichText::new(i18n::tf("Drawn profile ({form} points)", &[("form", &form)])).small());
                                    if ui.small_button(i18n::t("Clear")).clicked() {
                                        act = Some(Act::Form(None));
                                    }
                                }
                                let pick = host.canvas.sel.iter().filter_map(|id| doc.find(*id)).find(|s| !s.c.closed);
                                if ui.add_enabled(pick.is_some(), egui::Button::new(if form > 0 { i18n::t("Replace from selection") } else { i18n::t("Profile from selected vector") }).small()).on_hover_text(i18n::t("Form cutter (ogee, cove, …): draw the right half of the bit's side view as an open vector, the tip lowest and the axis at its left end, select it, then press this. The simulation and Moulding then use that shape.")).clicked() {
                                    act = Some(Act::Form(pick.map(|s| gcarve_core::geom::flatten(&s.c, 0.002))));
                                }
                            });
                            ui.add_space(4.0);
                            egui::Grid::new("tool-shape").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                                if self.kind == ToolType::Plasma {
                                    // a torch: the kerf and its heights; none of a router bit's sizes apply
                                    ui.label(unit_label(i18n::t("Kerf width"), doc)).on_hover_text(i18n::t("How wide the cut is. The toolpath runs half of it off the line. From the torch's cut chart, then check with a test cut."));
                                    self.f.ui_sized(ui, "diameter", doc, 100.0, true);
                                    ui.end_row();
                                    ui.label(unit_label(i18n::t("Pierce height"), doc)).on_hover_text(i18n::t("How high above the sheet the torch fires."));
                                    self.f.ui_sized(ui, "pierceHeight", doc, 100.0, true);
                                    ui.end_row();
                                    ui.label(i18n::t("Pierce delay (s)")).on_hover_text(i18n::t("How long it waits there for the arc to go through before moving."));
                                    self.f.ui_sized(ui, "pierceDelay", doc, 100.0, false);
                                    ui.end_row();
                                    ui.label(unit_label(i18n::t("Cut height"), doc)).on_hover_text(i18n::t("How high above the sheet it cuts."));
                                    self.f.ui_sized(ui, "cutHeight", doc, 100.0, true);
                                    ui.end_row();
                                    return;
                                }
                                if self.kind == ToolType::TaperedBall {
                                    ui.label(unit_label(i18n::t("Shank diameter"), doc)).on_hover_text(i18n::t("Where the taper ends, usually the shank (1/4 in or 6 mm)."));
                                } else {
                                    ui.label(unit_label(i18n::t("Diameter"), doc));
                                }
                                self.f.ui_sized(ui, "diameter", doc, 100.0, true);
                                ui.end_row();
                                match self.kind {
                                    ToolType::VBit => {
                                        ui.label(i18n::t("V angle (deg)"));
                                        self.f.ui_sized(ui, "angle", doc, 100.0, false);
                                        ui.end_row();
                                    }
                                    ToolType::TaperedBall => {
                                        ui.label(unit_label(i18n::t("Tip radius"), doc)).on_hover_text(i18n::t("Half the tip ball's diameter: a 0.5 mm tip is 0.25 mm."));
                                        self.f.ui_sized(ui, "radius", doc, 100.0, true);
                                        ui.end_row();
                                        ui.label(i18n::t("Taper per side (deg)")).on_hover_text(i18n::t("The angle of each side from the bit's axis, as makers list it (SpeTool 5.12°). Half the included angle."));
                                        self.f.ui_sized(ui, "angle", doc, 100.0, false);
                                        ui.end_row();
                                    }
                                    ToolType::RoundOver | ToolType::BallNose => {
                                        ui.label(unit_label(if self.kind == ToolType::BallNose { i18n::t("Corner radius") } else { i18n::t("Round radius") }, doc)).on_hover_text(if self.kind == ToolType::BallNose { i18n::t("0 = half the diameter (a ball). Smaller = a bowl / tray bit: flat across the middle, rounded at the corners.") } else { i18n::t("The radius of the round it cuts. 0 = half the diameter (a true point); smaller leaves a flat tip.") });
                                        self.f.ui_sized(ui, "radius", doc, 100.0, true);
                                        ui.end_row();
                                    }
                                    _ => {}
                                }
                                if self.kind != ToolType::VBit {
                                    ui.label(unit_label(i18n::t("Cutting length"), doc)).on_hover_text(i18n::t("How long the flutes are. Export warns when a toolpath cuts deeper. 0 = not known."));
                                    self.f.ui_sized(ui, "cutLength", doc, 100.0, true);
                                    ui.end_row();
                                }
                                ui.label(unit_label(i18n::t("Stick-out"), doc)).on_hover_text(i18n::t("How far the bit sticks out of the collet. Export warns when a toolpath cuts deeper, because the holder would hit the board. 0 = not known."));
                                self.f.ui_sized(ui, "stickOut", doc, 100.0, true);
                                ui.end_row();
                                ui.label(unit_label(i18n::t("Holder width"), doc)).on_hover_text(i18n::t("Width of the collet / holder. With the stick-out, export warns when the holder would reach a clamp or screw (keep-out layer) at the height of a clamp. 0 = not known."));
                                self.f.ui_sized(ui, "holderDia", doc, 100.0, true);
                                ui.end_row();
                                ui.label(i18n::t("Flutes"));
                                ui.add(crate::widgets::field(&mut self.flutes).desired_width(60.0));
                                ui.end_row();
                                ui.label(if slots > 0 { i18n::tf("ATC slot (1–{slots})", &[("slots", &slots)]) } else { i18n::t("Tool changer slot").into() });
                                ui.add(crate::widgets::field(&mut self.slot).desired_width(60.0)).on_hover_text(i18n::t("For machines with a tool changer: the pocket the bit is fetched from. 0 = manual change."));
                                ui.end_row();
                            });
                        });
                        card(ui, &crate::i18n::tf("Cutting in {board}", &[("board", &board)]), 270.0, |ui| {
                            egui::Grid::new("tool-cut").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                                if self.kind == ToolType::Plasma {
                                    ui.label(rate_label(i18n::t("Cut speed"), doc));
                                    self.f.ui_sized(ui, "feedXY", doc, 100.0, false);
                                    ui.end_row();
                                    return;
                                }
                                ui.label(rate_label(i18n::t("Feed XY"), doc));
                                self.f.ui_sized(ui, "feedXY", doc, 100.0, false);
                                ui.end_row();
                                ui.label(rate_label(i18n::t("Plunge Z"), doc));
                                self.f.ui_sized(ui, "feedZ", doc, 100.0, false);
                                ui.end_row();
                                ui.label(unit_label(i18n::t("Pass depth"), doc));
                                self.f.ui_sized(ui, "stepdown", doc, 100.0, true);
                                ui.end_row();
                                ui.label(i18n::t("Spindle RPM"));
                                ui.add(crate::widgets::field(&mut self.rpm).desired_width(100.0));
                                ui.end_row();
                            });
                            if self.kind == ToolType::Plasma {
                                hint(ui, i18n::t("Take the numbers for this metal and thickness from the torch maker's cut chart, save them as a preset below, and make a test cut. A plasma torch only cuts Profile toolpaths, and the job needs a plasma G-code style (Job Setup)."));
                                return;
                            }
                            ui.add_space(4.0);
                            if ui.button(i18n::tf("Suggest for {board}", &[("board", &board)])).tip(i18n::t("Fill feed, plunge, pass depth and RPM from chip-load tables for this bit in the board material")).clicked() {
                                self.f.set_rate("feedXY", base_s.feed_xy);
                                self.f.set_rate("feedZ", base_s.feed_z);
                                self.f.set("stepdown", base_s.stepdown);
                                self.rpm = base_s.rpm.to_string();
                            }
                        });
                    });
                    ui.add_space(4.0);
                    if self.kind != ToolType::Plasma {
                        feed_meter(ui, &base_a, 550.0, crate::units::index(doc) == 2);
                    }
                    ui.add_space(8.0);
                    // ---- feeds that depend on the board material
                    card(ui, i18n::t("Feeds by material"), 550.0, |ui| {
                        hint(ui, &i18n::tf("A preset for {board} wins over the numbers above.", &[("board", &board)]));
                        let presets = doc.tools.get(self.cur).map(|t| t.presets.clone()).unwrap_or_default();
                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width(250.0);
                                egui::ScrollArea::vertical().max_height(150.0).id_salt("presets").show(ui, |ui| {
                                    ui.set_width(250.0);
                                    if presets.is_empty() {
                                        hint(ui, i18n::t("No presets yet."));
                                    }
                                    for p in &presets {
                                        let on = p.material.eq_ignore_ascii_case(&self.p_material);
                                        if ui.selectable_label(on, format!("{}  ·  F {:.0} / {:.0}  ·  {} rpm", p.material, crate::units::rate(doc, p.feed_xy), crate::units::rate(doc, p.feed_z), p.rpm)).clicked() {
                                            self.p_material = p.material.clone();
                                            self.f.set_rate("pFeedXY", p.feed_xy);
                                            self.f.set_rate("pFeedZ", p.feed_z);
                                            self.f.set("pStepdown", p.stepdown);
                                            self.p_rpm = p.rpm.to_string();
                                        }
                                    }
                                });
                            });
                            ui.vertical(|ui| {
                                egui::Grid::new("preset").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                                    ui.label(i18n::t("Material"));
                                    material_combo(ui, "p-mat", &mut self.p_material, 190.0);
                                    ui.end_row();
                                    ui.label(rate_label(i18n::t("Feed XY"), doc));
                                    self.f.ui_sized(ui, "pFeedXY", doc, 100.0, false);
                                    ui.end_row();
                                    ui.label(rate_label(i18n::t("Plunge Z"), doc));
                                    self.f.ui_sized(ui, "pFeedZ", doc, 100.0, false);
                                    ui.end_row();
                                    ui.label(unit_label(i18n::t("Pass depth"), doc));
                                    self.f.ui_sized(ui, "pStepdown", doc, 100.0, true);
                                    ui.end_row();
                                    ui.label(i18n::t("Spindle RPM"));
                                    ui.add(crate::widgets::field(&mut self.p_rpm).desired_width(100.0));
                                    ui.end_row();
                                });
                                ui.horizontal(|ui| {
                                    if ui.add(crate::widgets::Button::new(i18n::t("Save preset")).primary(true)).clicked() {
                                        act = Some(Act::SavePreset);
                                    }
                                    if ui.button(i18n::t("Suggest")).tip(i18n::tf("Fill from chip-load tables for this bit in {p_material}", &[("p_material", &self.p_material)])).clicked() {
                                        self.f.set_rate("pFeedXY", pre_s.feed_xy);
                                        self.f.set_rate("pFeedZ", pre_s.feed_z);
                                        self.f.set("pStepdown", pre_s.stepdown);
                                        self.p_rpm = pre_s.rpm.to_string();
                                    }
                                    if ui.button(i18n::t("Remove")).clicked() {
                                        act = Some(Act::RemovePreset);
                                    }
                                });
                                feed_meter(ui, &pre_a, 270.0, crate::units::index(doc) == 2);
                            });
                        });
                    });
                });
            });
        });
        if let Some(t) = self.browser.ui(ctx) {
            act = Some(Act::AddBit(Box::new(t)));
        }
        // an edit still waiting for a pause goes in before anything else changes the form or the list
        let now = ctx.input(|i| i.time);
        let key = self.edit_key();
        let pending = key != self.loaded_key;
        // the pause counts from the last change, not the first
        if self.typed_since.as_ref().is_none_or(|(_, k)| *k != key) {
            self.typed_since = Some((now, key.clone()));
        }
        let quiet = self.typed_since.as_ref().map_or(0.0, |(t, _)| now - t);
        if pending && (act.is_some() || !open || quiet > TYPING_PAUSE) {
            if self.apply_edit(&mut host.canvas.doc) {
                host.canvas.touch();
                self.dirty_since = Some(now);
            }
            self.loaded_key = key;
        }
        if self.edit_key() == self.loaded_key {
            self.typed_since = None;
        } else {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(TYPING_PAUSE));
        }
        let doc = &mut host.canvas.doc;
        let mut saved = false;
        match act {
            Some(Act::Load(i)) => self.load(doc, i),
            Some(Act::Delete) if doc.tools.len() > 1 => {
                doc.checkpoint();
                let i = self.cur;
                doc.tools.remove(i);
                for op in &mut doc.ops {
                    // the Qt app: toolpaths on the deleted bit fall back to the first; later ones shift down
                    if op.tool as usize == i {
                        op.tool = 0;
                    } else if op.tool as usize > i {
                        op.tool -= 1;
                    }
                    if op.clear_tool as usize == i && op.clear_tool >= 0 {
                        op.clear_tool = -1;
                    } else if op.clear_tool as usize > i && op.clear_tool >= 0 {
                        op.clear_tool -= 1;
                    }
                }
                self.load(doc, i.saturating_sub(1));
                saved = true;
            }
            Some(Act::Form(pts)) => {
                doc.checkpoint();
                let t = &mut doc.tools[self.cur];
                t.form = pts.map(|p| Tool::form_from_profile(&p)).unwrap_or_default();
                if let Some(w) = t.form.last().map(|p| p[0]) {
                    t.diameter = (2.0 * w).max(0.001); // the bit is as wide as its drawn edge
                }
                let i = self.cur;
                self.load(doc, i);
                saved = true;
            }
            Some(Act::Duplicate) => {
                doc.checkpoint();
                let mut t = doc.tools[self.cur].clone();
                t.name = format!("{} copy", t.name);
                t.slot = 0;
                doc.tools.push(t);
                let n = doc.tools.len() - 1;
                let slots = toollib::machine_slots(doc);
                toollib::assign_slots(&mut doc.tools, n, slots);
                self.load(doc, n);
                saved = true;
            }
            Some(Act::SavePreset) => {
                let p = FeedPreset { material: self.p_material.trim().to_string(), feed_xy: self.f.rate_or("pFeedXY", 100.0), feed_z: self.f.rate_or("pFeedZ", 50.0), stepdown: self.f.get_or("pStepdown", doc, 0.25), rpm: self.p_rpm.trim().parse().unwrap_or(18000) };
                if !p.material.is_empty() {
                    doc.checkpoint();
                    let t = &mut doc.tools[self.cur];
                    match t.presets.iter_mut().find(|x| x.material.eq_ignore_ascii_case(&p.material)) {
                        Some(x) => *x = p,
                        None => t.presets.push(p),
                    }
                    saved = true;
                }
            }
            Some(Act::RemovePreset) => {
                doc.checkpoint();
                let m = self.p_material.clone();
                doc.tools[self.cur].presets.retain(|p| !p.material.eq_ignore_ascii_case(&m));
                saved = true;
            }
            Some(Act::AddBit(mut t)) => {
                doc.checkpoint();
                if t.catalog.is_empty() {
                    // a plain bit: no maker numbers, so the suggested ones for this board
                    let s = pipeline::suggest(doc, &t);
                    (t.feed_xy, t.feed_z, t.stepdown, t.rpm) = (s.feed_xy, s.feed_z, s.stepdown, s.rpm);
                }
                doc.tools.push(*t);
                let n = doc.tools.len() - 1;
                let slots = toollib::machine_slots(doc);
                toollib::assign_slots(&mut doc.tools, n, slots);
                self.load(doc, n);
                saved = true;
            }
            Some(Act::Import) => host.files.pick_into(ctx, i18n::t("Bit library (tools.json, .vtdb)"), &["json", "tools", "vtdb"], "tools"),
            Some(Act::Export) => crate::files::save("tools.json", gcarve_core::project::tool_library_to_json(&doc.tools).into_bytes(), host.files.msg_tx.clone()),
            _ => {}
        }
        // a field the person changed goes into the project when typing pauses (above); the library file a little later
        if saved {
            self.dirty_since = None;
            toollib::save(&host.canvas.doc.tools);
            host.canvas.touch();
        } else if let Some(t0) = self.dirty_since {
            if now - t0 > 0.7 || !open {
                self.dirty_since = None;
                toollib::save(&host.canvas.doc.tools);
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(750));
            }
        }
        open
    }
}

/// A Vectric tool database was read (desktop at once, the browser a moment later)
pub fn vtdb_done(r: Result<(Vec<Tool>, usize), String>, host: &mut Host) {
    match r {
        Ok((tools, presets)) => {
            let (added, updated) = merge_into(host, tools);
            *host.message = i18n::tf("Imported Vectric tools: {added} added, {updated} updated, {presets} material presets", &[("added", &added), ("updated", &updated), ("presets", &presets)]);
        }
        Err(e) => *host.message = e,
    }
}

/// The JSON of a picked bit library: the file itself, or the tools.json inside a Fusion 360 .tools file (a zip);
/// anything else is refused in plain words.
fn library_text(bytes: &[u8]) -> Result<String, String> {
    if bytes.starts_with(b"PK") {
        let files = gcarve_core::threemf::zip_entries(bytes, &[".json"])?;
        return files.into_values().next().map(|b| String::from_utf8_lossy(&b).into_owned()).ok_or_else(|| i18n::t("No tools found (for a .tools file, unzip it and pick tools.json)").into());
    }
    let text = String::from_utf8_lossy(bytes).into_owned();
    if !text.trim_start_matches('\u{feff}').trim_start().starts_with(['{', '[']) {
        return Err(i18n::t("This is not a bit library GCarve can read. It reads its own library (.json), Fusion 360 libraries (.tools or tools.json) and Vectric tool databases (.vtdb).").into());
    }
    Ok(text)
}

/// A picked tools.json (GCarve or Fusion): merged into the document's tools and the saved library.
pub fn import_file(ctx: &egui::Context, name: &str, bytes: &[u8], host: &mut Host) {
    // by what is in the file, not its name (error log 2026-11-26: "expected value at line 1 column 1")
    if name.to_ascii_lowercase().ends_with(".vtdb") || bytes.starts_with(b"SQLite format 3") {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = ctx;
            vtdb_done(crate::vtdb::import(bytes), host);
        }
        #[cfg(target_arch = "wasm32")]
        {
            *host.message = crate::i18n::tf("Reading {name}…", &[("name", &name)]);
            crate::vtdb::start(bytes.to_vec(), ctx.clone());
        }
        return;
    }
    match library_text(bytes).and_then(|t| toollib::import(&t)) {
        Ok(tools) => {
            let (added, updated) = merge_into(host, tools);
            *host.message = format!("{name}: {added} tools added, {updated} updated");
        }
        Err(e) => {
            host.cloud.report("bit library", &crate::files::scrub(&e, name));
            *host.message = format!("{name}: {e}");
        }
    }
}

/// Merged by name into the document's tools and the saved library (new bits get free ATC slots).
fn merge_into(host: &mut Host, tools: Vec<Tool>) -> (usize, usize) {
    let doc = &mut host.canvas.doc;
    doc.checkpoint();
    let n = doc.tools.len();
    let r = toollib::merge(&mut doc.tools, tools);
    let slots = toollib::machine_slots(doc);
    toollib::assign_slots(&mut doc.tools, n, slots);
    toollib::save(&doc.tools);
    host.canvas.touch();
    r
}

/// "T3" / "T–" (no slot) for tool lists on tool-changer machines
pub fn slot_text(slot: i32) -> String {
    if slot > 0 { format!("T{slot}") } else { "T–".into() }
}

/// "End mill", "V-bit 90°", "Ball nose", "Round-over"
const NAME_FMT_KEY: &str = "bit-name-format";
const DEFAULT_NAME_FMT: &str = "{diameter} {type} {flutes}F";

/// a bit's name from a pattern: {type} {diameter} (project units) {angle} {flutes} {radius}
fn bit_name(t: &Tool, fmt: &str, doc: &Document) -> String {
    let kind = match t.kind {
        ToolType::EndMill => i18n::t("End Mill"),
        ToolType::VBit => i18n::t("V-Bit"),
        ToolType::BallNose => i18n::t("Ball Nose"),
        ToolType::RoundOver => i18n::t("Round-over"),
        ToolType::TaperedBall => i18n::t("Tapered Ball Nose"),
        ToolType::Plasma => i18n::t("Plasma Torch"),
    };
    let len = |v: f64| crate::units::fmt(doc, v);
    let out = fmt.replace("{type}", kind).replace("{diameter}", &len(t.diameter)).replace("{angle}", &format!("{}°", super::fmt_len(t.angle))).replace("{flutes}", &t.flutes.to_string()).replace("{radius}", &len(if t.radius > 0.0 { t.radius } else { t.diameter / 2.0 }));
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn kind_label(t: &Tool) -> String {
    match t.kind {
        ToolType::EndMill => i18n::t("End mill").into(),
        ToolType::VBit => format!("V-bit {}°", super::fmt_len(t.angle)),
        ToolType::BallNose => i18n::t("Ball nose").into(),
        ToolType::RoundOver => i18n::t("Round-over").into(),
        ToolType::TaperedBall => i18n::tf("Tapered ball {angle}°", &[("angle", &super::fmt_len(t.angle))]),
        ToolType::Plasma => i18n::t("Plasma torch").into(),
    }
}

/// A titled panel of the dialog
fn card(ui: &mut egui::Ui, title: &str, width: f32, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().fill(crate::theme::bg()).corner_radius(6.0).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
        ui.vertical(|ui| {
            ui.set_width(width - 20.0);
            ui.label(RichText::new(title).family(crate::widgets::bold_family()));
            ui.add_space(4.0);
            add(ui);
        });
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_bit_library_is_read_by_its_content_and_other_files_are_refused_in_plain_words() {
        assert!(super::library_text(b"  {\"tools\":[]}").is_ok());
        assert!(super::library_text(b"name,diameter\n1/4,0.25").unwrap_err().contains("not a bit library"));
        assert!(super::library_text(b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap_err().contains("No tools found"), "an empty .tools zip");
    }

    #[test]
    fn a_bit_is_named_from_the_pattern() {
        let doc = Document::default();
        let t = Tool { kind: ToolType::VBit, diameter: 0.5, angle: 60.0, flutes: 2, ..Default::default() };
        assert_eq!(super::bit_name(&t, "{angle} {type} {diameter} {flutes}F", &doc), format!("60° V-Bit {} 2F", crate::units::fmt(&doc, 0.5)));
    }

    use super::*;

    #[test]
    fn an_edited_field_reaches_the_bit_with_one_undo_point() {
        let mut doc = Document::default();
        doc.tools = vec![Tool { name: "A".into(), diameter: 0.25, ..Default::default() }];
        let mut d = ToolsDialog::new(&doc, 0);
        assert_eq!(d.edit_key(), d.loaded_key, "a freshly loaded form is not an edit");
        d.f.set_rate("feedXY", 55.0);
        d.name = "Renamed".into();
        assert_ne!(d.edit_key(), d.loaded_key);
        assert!(d.apply_edit(&mut doc));
        assert_eq!((doc.tools[0].feed_xy, doc.tools[0].name.as_str(), doc.tools[0].diameter), (55.0, "Renamed", 0.25));
        // more typing in the same bit stays one undo step: a single undo gives the original back
        d.f.set_rate("feedZ", 11.0);
        assert!(d.apply_edit(&mut doc));
        assert_eq!(doc.tools[0].feed_z, 11.0);
        assert!(doc.undo());
        assert_eq!((doc.tools[0].feed_xy, doc.tools[0].feed_z, doc.tools[0].name.as_str()), (100.0, 50.0, "A"));
    }

    /// Ticket #55: in a mm project the feed fields said mm/min and took in/min (28 typed came out as F711).
    #[test]
    fn feeds_are_typed_in_mm_per_minute_in_a_mm_project() {
        let mut doc = Document::default();
        doc.bare_unit_in = 1.0 / 25.4;
        doc.tools = vec![Tool { name: "A".into(), diameter: 0.25, feed_xy: 100.0, ..Default::default() }];
        let mut d = ToolsDialog::new(&doc, 0);
        assert_eq!(d.f.text("feedXY"), "2540.0");
        assert_eq!(rate_label("Feed XY", &doc), "Feed XY (mm/min)");
        d.f.map.insert("feedXY".into(), "28".into());
        assert!(d.apply_edit(&mut doc));
        assert!((doc.tools[0].feed_xy * 25.4 - 28.0).abs() < 1e-9);
        assert_eq!(super::super::chip_in_mm("Good: 0.0120 in/tooth is in the 0.011–0.013 range for plywood. Deep pass 2 of 0.5."), "Good: 0.305 in/tooth is in the 0.279–0.330 range for plywood. Deep pass 2 of 0.5.");
        assert_eq!(super::super::chip_in_mm("A bit slow: 0.0020 in/tooth, MDF likes 0.004–0.006."), "A bit slow: 0.051 in/tooth, MDF likes 0.102–0.152.");
        doc.bare_unit_in = 12.0; // feet: still in/min, and the label says so
        assert_eq!(rate_label("Feed XY", &doc), "Feed XY (in/min)");
    }

    /// inbox #279: feeds typed for a bit are what it cuts at; the automatic suggestion used to replace them until a
    /// material preset was saved. A bit nobody typed feeds for keeps the suggestion.
    #[test]
    fn feeds_typed_for_a_bit_are_what_it_cuts_at() {
        use gcarve_core::pipeline;
        let mut doc = Document::default();
        doc.bare_unit_in = 1.0 / 25.4;
        doc.tools = vec![Tool { name: "V".into(), kind: ToolType::VBit, diameter: 0.5, angle: 90.0, feed_xy: 40.0, feed_z: 20.0, rpm: 12000, stepdown: 0.1, ..Default::default() }];
        assert!(doc.material.auto_feeds);
        let auto = pipeline::tool_for_cut(&doc, 0);
        assert!((auto.stepdown - 0.1).abs() > 1e-6 || auto.rpm != 12000, "untyped: the suggestion is used");
        // only the name changes: mm numbers shown rounded and read back are not "typed feeds"
        let mut d = ToolsDialog::new(&doc, 0);
        d.name = "V-bit".into();
        assert!(d.apply_edit(&mut doc) && !doc.tools[0].own_feeds);
        // a pass depth of 3 mm is typed
        let mut d = ToolsDialog::new(&doc, 0);
        d.f.map.insert("stepdown".into(), "3".into());
        assert!(d.apply_edit(&mut doc) && doc.tools[0].own_feeds);
        let own = pipeline::tool_for_cut(&doc, 0);
        assert!((own.stepdown * 25.4 - 3.0).abs() < 1e-9 && own.rpm == 12000 && (own.feed_xy - 40.0).abs() < 0.2, "{own:?}");
        // and it survives a save
        let back = gcarve_core::project::load_project(&gcarve_core::project::save_project(&doc)).unwrap();
        assert!(back.tools[0].own_feeds && (pipeline::tool_for_cut(&back, 0).stepdown * 25.4 - 3.0).abs() < 1e-9);
    }
}
