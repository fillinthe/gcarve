//! The right-hand inspector of the "modes" layout (Main.qml): Properties / Layers / Toolpaths tabs, scrolling
//! sections, pinned Edit / Delete at the bottom. Commands go through `Shell::cmds` like the rest of the shell.

#[allow(unused_imports)] // a file may only use it under one cfg
use gcarve_ui::i18n;
use crate::canvas::{hex, kind_color, Canvas};
use crate::widgets::TipExt;
use crate::icons::{self, IconButton};
use crate::shell::{self, Shell};
use crate::theme;
use eframe::egui::{self, Color32, RichText};
use gcarve_core::document::OpType;
use gcarve_core::pipeline::Generated;

pub const KIND_TYPES: [OpType; 12] = [OpType::Profile, OpType::Pocket, OpType::Drill, OpType::VCarve, OpType::Bore, OpType::Inlay, OpType::Flute, OpType::Relief, OpType::Chamfer, OpType::Prism, OpType::Texture, OpType::Photo];

pub fn inspector(ui: &mut egui::Ui, sh: &mut Shell, canvas: &mut Canvas, gen: Option<&Generated>) {
    let warnings: &[String] = gen.map_or(&[], |g| &g.warnings);
    // tab bar + collapse chevron
    ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
    ui.horizontal(|ui| {
        let tabs = [i18n::t("Properties"), i18n::t("Layers"), if warnings.is_empty() { i18n::t("Toolpaths") } else { i18n::t("Toolpaths ⚠") }];
        let accents = [theme::mode_design(), theme::group_setup(), theme::mode_toolpaths()];
        // the tabs can be dragged sideways into another order. The drag is followed by page: the tab widget's own
        // id comes from its place in the row, so egui would drop the drag the moment the tab changes places.
        let mut rects = [egui::Rect::NOTHING; 3];
        for (k, i) in sh.tab_order.into_iter().enumerate() {
            let tab = theme::tab(ui, sh.side_tab == i, tabs[i], accents[i]);
            rects[k] = tab.rect;
            let grip = ui.interact(tab.rect, ui.id().with(("side-tab", i)), egui::Sense::click_and_drag());
            if tab.clicked() || grip.clicked() {
                sh.side_tab = i;
            }
            if grip.drag_started() {
                sh.tab_drag = Some(i);
            }
            if sh.tab_drag == Some(i) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            } else if grip.hovered() {
                grip.on_hover_text(i18n::t("Drag to put the tabs in another order"));
            }
        }
        if let Some(page) = sh.tab_drag {
            let from = sh.tab_order.iter().position(|&p| p == page).unwrap_or(0);
            if let Some(x) = ui.input(|i| i.pointer.primary_down().then(|| i.pointer.latest_pos()).flatten()).map(|p| p.x) {
                // past the middle of a neighbour, in the direction of the drag: the tabs change places
                if let Some(to) = (0..3).find(|&k| (k > from && x > rects[k].center().x) || (k < from && x < rects[k].center().x)) {
                    sh.tab_order = shell::tab_moved(sh.tab_order, from, to);
                }
            } else {
                sh.tab_drag = None;
                crate::store::save("taborder", &sh.tab_order.map(|p| p.to_string()).join(","));
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if crate::shell::collapse_button(ui, false, true, i18n::t("the side panel"), "⇧⌘P") {
                sh.push("fold:right");
            }
        });
    });
    theme::hline(ui);
    // pinned bottom: warnings + Edit / Delete
    egui::Panel::bottom("insp-actions").frame(egui::Frame::new().inner_margin(10)).show(ui, |ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        if !warnings.is_empty() {
            ui.add(egui::Label::new(RichText::new(format!("⚠ {}", warnings.iter().map(|w| i18n::msg(w)).collect::<Vec<_>>().join("\n"))).size(12.0).color(theme::warning())).wrap());
        }
        ui.horizontal(|ui| {
            let on = sh.op_sel.is_some_and(|i| i < canvas.doc.ops.len());
            if ui.add_enabled_ui(on, |ui| IconButton::new("edit").text(i18n::t("Edit")).show(ui)).inner.clicked() {
                sh.push(format!("opedit:{}", sh.op_sel.unwrap_or(0)));
            }
            if ui.add_enabled_ui(on, |ui| IconButton::new("delete").text(i18n::t("Delete")).show(ui)).inner.clicked() {
                sh.push(format!("opdelete:{}", sh.op_sel.unwrap_or(0)));
            }
            if IconButton::new("save").size(16.0).padding(4.0).tip(i18n::t("Save as template… / apply a template: toolpaths, bits and variables, re-applied by layer name")).show(ui).clicked() {
                sh.push("templates");
            }
        });
    });
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        egui::Frame::new().inner_margin(10).show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 8.0);
            match sh.side_tab {
                0 => properties(ui, sh, canvas),
                1 => layers(ui, sh, canvas),
                _ => toolpaths(ui, sh, canvas, gen),
            }
        });
    });
}

/// Measure tool: the measured segment in full (points, distance, ΔX / ΔY, angle, midpoint)
fn measure_panel(ui: &mut egui::Ui, canvas: &Canvas) {
    ui.label(RichText::new(i18n::t("Measure")).family(crate::widgets::bold_family()).color(theme::text_strong()));
    let Some((a, b)) = canvas.measure_seg else {
        ui.add(egui::Label::new(RichText::new(i18n::t("Click two points on the drawing. It snaps to corners, midpoints, centers and edges, also with Snap off.")).color(theme::text_dim())).wrap());
        return;
    };
    let d = &canvas.doc;
    let f = |v: f64| crate::units::fmt(d, v);
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let mut ang = dy.atan2(dx).to_degrees();
    if ang < 0.0 {
        ang += 360.0;
    }
    let done = canvas.measure.len() >= 2;
    egui::Grid::new("measure").num_columns(2).spacing([14.0, 5.0]).show(ui, |ui| {
        let mut row = |k: &str, v: String, strong: bool| {
            ui.label(RichText::new(k).color(theme::text_dim()));
            ui.label(if strong { RichText::new(v).size(15.0).family(crate::widgets::bold_family()).color(theme::text_strong()) } else { RichText::new(v) });
            ui.end_row();
        };
        row(i18n::t("Distance"), f(dx.hypot(dy)), true);
        row("ΔX", format!("{}{}", if dx < -1e-9 { "−" } else { "" }, f(dx.abs())), false);
        row("ΔY", format!("{}{}", if dy < -1e-9 { "−" } else { "" }, f(dy.abs())), false);
        row("Angle", format!("{ang:.2}° from +X"), false);
        row(crate::i18n::t("Start"), format!("X {}  Y {}", f(a.x), f(a.y)), false);
        row(if done { i18n::t("End") } else { i18n::t("Pointer") }, format!("X {}  Y {}", f(b.x), f(b.y)), false);
        row(crate::i18n::t("Midpoint"), format!("X {}  Y {}", f((a.x + b.x) / 2.0), f((a.y + b.y) / 2.0)), false);
    });
    ui.add(egui::Label::new(RichText::new(if done { i18n::t("Click again to start a new measurement · Esc clears it") } else { i18n::t("Click the second point") }).small().color(theme::text_dim())).wrap());
}

/// A 3D model picked on the drawing (inbox #236): its size and the common steps, without the 3D Models dialog
fn model_card(ui: &mut egui::Ui, sh: &mut Shell, canvas: &mut Canvas) {
    let Some(i) = canvas.doc.reliefs.iter().position(|r| r.id == canvas.relief_pick) else { return };
    let (uname, u, dec) = shell::unit(&canvas.doc);
    let r = canvas.doc.reliefs[i].clone();
    ui.label(RichText::new(i18n::tf("3D model: {name}", &[("name", &r.name)])).family(crate::widgets::bold_family()).color(theme::text_strong()));
    ui.label(RichText::new(format!("{:.dec$} × {:.dec$} {uname}, {} {:.dec$} {uname}", r.w * u, r.h * u, i18n::t("depth"), r.depth * u)).color(theme::text_dim()));
    ui.label(RichText::new(format!("X {:.dec$}  Y {:.dec$}", r.x * u, r.y * u)).color(theme::text_dim()));
    ui.add_space(4.0);
    let mut free = r.free;
    if crate::widgets::checkbox(ui, &mut free, i18n::t("Cut the part free")).on_hover_text(i18n::t("Clears the board round the model down to its lowest point, so the bit reaches sides that taper to the bottom")).changed() {
        canvas.doc.checkpoint();
        canvas.doc.reliefs[i].free = free;
        canvas.touch();
    }
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        if ui.button(i18n::t("Settings…")).on_hover_text(i18n::t("Size, depth, which side faces up, tilt (or double-click the model)")).clicked() {
            sh.push(format!("relief:{}", r.id));
        }
        if ui.button(i18n::t("3D toolpath")).clicked() {
            sh.push("kind:7");
        }
        if ui.button(i18n::t("Cut it out with tabs")).clicked() {
            canvas.cut_out_models();
        }
        if ui.button(i18n::t("View in 3D")).clicked() {
            sh.push("design3d");
        }
    });
    ui.add(egui::Label::new(RichText::new(i18n::t("Drag the model to move it. Click empty board to let go of it.")).small().color(theme::text_dim())).wrap());
}

fn properties(ui: &mut egui::Ui, sh: &mut Shell, canvas: &mut Canvas) {
    if canvas.tool == crate::canvas::Tool::Measure {
        measure_panel(ui, canvas);
        ui.add_space(8.0);
        theme::hline(ui);
        ui.add_space(4.0);
    }
    let sel = canvas.selection_count();
    let (uname, u, dec) = shell::unit(&canvas.doc);
    if sel == 0 && canvas.doc.reliefs.iter().any(|r| r.id == canvas.relief_pick) {
        model_card(ui, sh, canvas);
        return;
    }
    ui.label(RichText::new(if sel > 0 { format!("{sel} selected") } else { i18n::t("Nothing selected").into() }).family(crate::widgets::bold_family()).color(theme::text_strong()));
    // X Y / W H fields with the unit badge
    let bounds = canvas.selection_size();
    let focused = sh.edit_focus;
    if let Some(b) = bounds {
        if sh.edit_for != canvas.selected() || !focused {
            let bound = canvas.selection_bindings(); // a bound field shows its expression
            let (fx, fy) = gcarve_core::document::anchor_frac(canvas.selection_anchor()); // X / Y read at the Grows from point (VCarve's anchor)
            sh.edit = [("x", b.x0 + fx * b.w()), ("y", b.y0 + fy * b.h()), ("w", b.w()), ("h", b.h())].map(|(k, v)| bound.get(k).cloned().unwrap_or_else(|| format!("{:.dec$}", v * u)));
            sh.edit_for = canvas.selected();
            sh.edit_was = sh.edit.clone();
        }
    } else {
        sh.edit = Default::default();
        sh.edit_was = Default::default();
        sh.edit_for = None;
    }
    // A typed value is applied on Enter, and also when the field is left with new text in it (Tab, a click elsewhere,
    // a phone keyboard's Done, which sends no Enter): inbox #246, a typed diameter "fell back". Esc gives it up.
    let left_changed = |ui: &egui::Ui, r: &egui::Response, now: &str, was: &str| r.lost_focus() && (ui.input(|i| i.key_pressed(egui::Key::Enter)) || (now != was && !ui.input(|i| i.key_pressed(egui::Key::Escape))));
    let (mut commit, mut diameter) = (None, false);
    sh.edit_focus = false;
    if sel == 0 {
        next_step(ui, sh, canvas);
    }
    ui.add_enabled_ui(sel > 0, |ui| {
        if sel == 0 {
            return; // nothing to size: the fields come back with a selection
        }
        ui.spacing_mut().interact_size.y = theme::CONTROL_HEIGHT - 2.0; // 28 px field rows, 6 apart (Qt GridLayout)
        let fw = (ui.available_width() - 2.0 * 14.0 - 3.0 * 6.0) / 2.0;
        for row in [[0usize, 1], [2, 3]] {
            ui.horizontal(|ui| {
                for i in row {
                    let (label, key) = [("X", "x"), ("Y", "y"), ("W", "w"), ("H", "h")][i];
                    ui.add_sized([14.0, 20.0], egui::Label::new(RichText::new(label).color(if sel > 0 { theme::text() } else { theme::text_disabled() })));
                    let id = ui.id().with(key);
                    let r = ui.push_id(id, |ui| theme::unit_field(ui, &mut sh.edit[i], uname, fw)).inner;
                    let picked = crate::units::suggest_variables(ui, &r, &mut sh.edit[i], &canvas.doc);
                    let listing = ui.data(|d| d.get_temp::<(egui::Rect, usize)>(r.id.with("var-suggest")).is_some());
                    sh.edit_focus |= r.has_focus() || listing || picked;
                    if left_changed(ui, &r, &sh.edit[i], &sh.edit_was[i]) && !listing && !picked {
                        commit = Some(i);
                    }
                }
            });
        }
        // a circle: its diameter by name (it is the W box, with H always following)
        if canvas.selected_circle() {
            ui.horizontal(|ui| {
                let label = ui.add(egui::Label::new(RichText::new(i18n::t("Diameter")).color(theme::text())));
                let w = ui.available_width() - 6.0;
                let r = ui.push_id("diameter", |ui| theme::unit_field(ui, &mut sh.edit[2], uname, w)).inner.labelled_by(label.id);
                sh.edit_focus |= r.has_focus();
                if left_changed(ui, &r, &sh.edit[2], &sh.edit_was[2]) {
                    diameter = true;
                }
            });
        }
    });
    if sh.edit_for != canvas.selected() {
        // the selection changed under the field (a click on another shape took the focus): the text was for the old one
    } else if diameter {
        canvas.set_selection_field("w", &sh.edit[2].clone(), true);
        sh.edit_for = None;
    } else if let Some(i) = commit {
        canvas.set_selection_field(["x", "y", "w", "h"][i], &sh.edit[i].clone(), sh.lock_aspect); // a variable binds, a value unbinds (params.rs)
        sh.edit_for = None;
    }
    // selected text: wording / font at a glance, edit or convert (double-click on the canvas edits too)
    let t = canvas.selected_text();
    if let Some(ti) = canvas.doc.texts.iter().find(|x| x.id == t) {
        ui.horizontal(|ui| {
            icons::paint(ui, "text", egui::Rect::from_min_size(ui.cursor().min + egui::vec2(0.0, 2.0), egui::vec2(16.0, 16.0)), 16.0, theme::text().gamma_multiply(0.7));
            ui.add_space(20.0);
            let style = format!("{}{}", if ti.bold { i18n::t(" Bold") } else { "" }, if ti.italic { i18n::t(" Italic") } else { "" });
            let line = format!("{}   {}{style} · {}", ti.text.replace('\n', " "), ti.family, crate::units::fmt(&canvas.doc, ti.height));
            let w = (ui.available_width() - 56.0).max(40.0);
            ui.allocate_ui(egui::vec2(w, 20.0), |ui| ui.add(egui::Label::new(RichText::new(line).size(12.0)).truncate()));
            if IconButton::new("pen").size(15.0).padding(3.0).tip(i18n::t("Convert text to curves (plain vectors)")).show(ui).clicked() {
                sh.push("text:curves");
            }
            if IconButton::new("edit").size(15.0).padding(3.0).tip(i18n::t("Edit the text (wording, font, size)")).show(ui).clicked() {
                sh.push("text:edit");
            }
        });
    }
    if sel > 0 {
        // wraps in a narrow panel: this row is the widest in Properties
        ui.horizontal_wrapped(|ui| {
            theme::checkbox(ui, &mut sh.lock_aspect, i18n::t("Keep proportions")).tip(i18n::t("Changing W also scales H (and the reverse)"));
            ui.add_space(8.0);
            ui.label(RichText::new(i18n::t("Grows from")).color(theme::text_dim())).on_hover_text(i18n::t("Where a size change holds still: type a new W or H, or change a variable, and the shape grows away from this point. X and Y are read at this point too."));
            let mut a = canvas.selection_anchor();
            if anchor_picker(ui, &mut a) {
                canvas.set_selection_anchor(a);
            }
        });
    }
    // exact rotation around the pivot (the frame's crosshair: drag it to turn around another point)
    if sel > 0 {
        ui.horizontal(|ui| {
            ui.add_sized([44.0, 20.0], egui::Label::new(RichText::new(i18n::t("Rotate")).color(if sel > 0 { theme::text() } else { theme::text_disabled() })));
            let r = theme::unit_field(ui, &mut sh.rot_text, "°", 70.0).tip(i18n::t("Angle in degrees; Enter turns counter-clockwise. Drag the round handle above the selection to rotate by hand (Shift = 15° steps)."));
            let deg = sh.rot_text.trim().trim_end_matches('°').trim().parse::<f64>().ok().filter(|d| d.is_finite());
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let ccw = ui.add_enabled(deg.is_some(), egui::Button::new("↺")).tip(i18n::t("Rotate counter-clockwise by this angle around the pivot")).clicked();
            let cw = ui.add_enabled(deg.is_some(), egui::Button::new("↻")).tip(i18n::t("Rotate clockwise by this angle around the pivot")).clicked();
            if let Some(d) = deg {
                if enter || ccw {
                    canvas.rotate_selection(d);
                } else if cw {
                    canvas.rotate_selection(-d);
                }
            }
        });
    }
    // ARRANGE / BOOLEAN command grids (CommandGroup.qml)
    let ops = canvas.doc.ops.len();
    let (cu, cr) = (canvas.doc.can_undo(), canvas.doc.can_redo());
    for (label, ids, color) in [("ARRANGE", &shell::ARRANGE, theme::group_arrange()), ("BOOLEAN", &shell::BOOLEAN, theme::group_boolean())] {
        let tiles: Vec<Tile> = ids.iter().map(|id| {
            let (icon, text, tip) = shell::def(id);
            Tile { id: id.to_string(), icon, text, tip: tip.to_string(), tint: color, on: shell::enabled(id, sel, ops, cu, cr), why: "" }
        }).collect();
        if !tiles.iter().any(|t| t.on) {
            continue; // a grid of greyed-out commands says nothing: shown again once something is selected
        }
        ui.add_space(6.0);
        section(ui, label, color);
        tile_grid(ui, sh, &tiles);
    }
    ui.add_space(6.0);
    theme::hline(ui);
    ui.add_space(2.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(i18n::t("Board")).family(crate::widgets::bold_family()).color(theme::text_strong()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if IconButton::new("edit").tip(i18n::t("Board / job setup")).show(ui).clicked() {
                sh.push("board");
            }
        });
    });
    ui.add(egui::Label::new(RichText::new(shell::board_summary(&canvas.doc)).size(12.0)).wrap());
    let binds = board_bindings(&canvas.doc);
    if !binds.is_empty() {
        ui.add(egui::Label::new(RichText::new(binds).size(11.0).italics().color(theme::accent())).wrap());
    }
    let feeds = shell::feeds_summary(&canvas.doc);
    if !feeds.is_empty() {
        ui.add(egui::Label::new(RichText::new(feeds).size(11.0).color(theme::text().gamma_multiply(0.65))).wrap());
    }
}

/// Nothing selected: what to do next for this job, with the buttons for it
fn next_step(ui: &mut egui::Ui, sh: &mut Shell, canvas: &Canvas) {
    let doc = &canvas.doc;
    if sh.start_card {
        return; // the start card in the middle already offers all of it
    }
    if sh.tour.active(doc) {
        tour_card(ui, sh, doc);
        return;
    }
    let (text, buttons): (&str, &[(&str, &str)]) = if doc.shapes.is_empty() {
        (i18n::t("Draw with the tools on the left, or open a VCarve project (.crv) or an SVG, DXF, PDF, image or G-code file."), &[(i18n::t("Import…"), "import"), (i18n::t("Board…"), "board")])
    } else if doc.ops.is_empty() {
        (i18n::t("Click shapes to select them (drag a box for several), then add a toolpath."), &[(i18n::t("Select all"), "selectall"), (i18n::t("Add toolpath"), "tab:toolpaths")])
    } else {
        (i18n::t("Toolpaths are set: watch the cut, then export the G-code."), &[(i18n::t("Simulate"), "mode:Simulate"), (i18n::t("Export…"), "export")])
    };
    egui::Frame::new().fill(theme::field()).corner_radius(6).inner_margin(10).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(i18n::t("Next")).size(10.0).family(crate::widgets::bold_family()).color(theme::accent()));
        ui.add(egui::Label::new(RichText::new(text).size(12.0)).wrap());
        ui.horizontal(|ui| {
            for (label, cmd) in buttons {
                if ui.button(*label).clicked() {
                    sh.push(*cmd);
                }
            }
        });
        // a blank board stops most first visitors: a finished project to change is an easier start
        if doc.shapes.is_empty() && !sh.start_card {
            ui.add_space(6.0);
            ui.label(RichText::new(i18n::t("Or start from a ready project:")).size(12.0).color(theme::text_dim()));
            starter_buttons(ui, sh);
        }
    });
}

/// The first-time guide (onboarding.rs): five steps, ticked as the job moves; the first open step has the button.
fn tour_card(ui: &mut egui::Ui, sh: &mut Shell, doc: &gcarve_core::document::Document) {
    let steps = sh.tour.steps(doc);
    let first = steps.iter().position(|s| !s.4);
    egui::Frame::new().fill(theme::field()).corner_radius(6).inner_margin(10).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(i18n::tf("GETTING STARTED  {n} / 5", &[("n", &steps.iter().filter(|s| s.4).count())])).size(10.0).family(crate::widgets::bold_family()).color(theme::accent()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // at the top where people look first; stays hidden for good (tour.json), Help › Getting Started brings it back
                if ui.small_button(i18n::t("Skip the guide")).on_hover_text(i18n::t("Hides it for good. Help › Getting Started Guide shows it again")).clicked() {
                    sh.push("tour:hide");
                }
            });
        });
        for (i, (title, hint, cmd, button, done)) in steps.iter().enumerate() {
            ui.add_space(4.0);
            let (mark, color) = if *done { ("✓", theme::accent()) } else { ("○", theme::text_dim()) };
            ui.horizontal(|ui| {
                ui.label(RichText::new(mark).color(color));
                ui.label(RichText::new(*title).size(13.0).color(if *done { theme::text_dim() } else { theme::text() }));
            });
            if first == Some(i) {
                ui.add(egui::Label::new(RichText::new(*hint).size(12.0).color(theme::text_dim())).wrap());
                ui.horizontal(|ui| {
                    if ui.button(*button).clicked() {
                        sh.push(*cmd);
                    }
                    if i == 0 && ui.button(i18n::t("Import…")).clicked() {
                        sh.push("import");
                    }
                });
                if i == 0 && !sh.start_card {
                    ui.label(RichText::new(i18n::t("Or start from a ready project:")).size(12.0).color(theme::text_dim()));
                    starter_buttons(ui, sh);
                }
            }
        }
    });
}

/// starter projects posted by GCarve on the community site (gworkshop.app/projects), by slug
// ponytail: fixed list; read them from /api/community when there are more than a handful
const STARTERS: &[(&str, &str)] = &[ // i18n
    ("Welcome sign", "welcome-sign-24-8-in-1h40s"),
    ("House number", "house-number-sign-umuha"),
    ("Coasters", "star-coasters-set-of-4-eu0so"),
    ("Cutting board", "cutting-board-with-juice-groove-zniyj"),
];

/// one button per starter project (the start card and the empty board's Next card)
pub(crate) fn starter_buttons(ui: &mut egui::Ui, sh: &mut Shell) {
    ui.horizontal_wrapped(|ui| {
        for (label, slug) in STARTERS {
            if ui.button(i18n::tr(label)).on_hover_text(i18n::t("Opens with its toolpaths set: change the text or size, check it in Simulate, export")).clicked() {
                sh.push(format!("sample:{slug}"));
            }
        }
    });
}

/// CommandGroup.qml section label: small bold caps in the group colour
fn section(ui: &mut egui::Ui, label: &str, color: Color32) {
    ui.label(RichText::new(label).size(10.0).family(crate::widgets::bold_family()).color(color.gamma_multiply(0.85)));
}

/// One tile of a command grid: command id, icon, label, tooltip, colour, enabled, tooltip while disabled
struct Tile {
    id: String,
    icon: &'static str,
    text: &'static str,
    tip: String,
    tint: Color32,
    on: bool,
    why: &'static str,
}

/// CommandGroup.qml Flow: labelled icon tiles, as many per row as fit (4 at 310 px), 2 px apart
fn tile_grid(ui: &mut egui::Ui, sh: &mut Shell, tiles: &[Tile]) {
    let per_row = ((ui.available_width() + 2.0) / 60.0).max(1.0) as usize;
    ui.spacing_mut().item_spacing.y = 2.0;
    for row in tiles.chunks(per_row) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
            for t in row {
                let r = ui.add_enabled_ui(t.on, |ui| IconButton::new(t.icon).text(t.text).tip(&t.tip).label_below().size(20.0).font(10.0).tint(t.tint).width(58.0).show(ui)).inner;
                let r = if t.why.is_empty() { r } else { r.disabled_tip(t.why) };
                if r.clicked() {
                    sh.push(t.id.as_str());
                }
            }
        });
    }
    ui.spacing_mut().item_spacing.y = 6.0;
}

fn layers(ui: &mut egui::Ui, sh: &mut Shell, canvas: &mut Canvas) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(i18n::t("Layers")).family(crate::widgets::bold_family()).color(theme::text_strong()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add_enabled_ui(canvas.doc.layers.len() > 1, |ui| IconButton::new("remove").tip(i18n::t("Remove active layer")).show(ui)).inner.clicked() {
                sh.push("layer:remove");
            }
            if IconButton::new("add").tip(i18n::t("Add layer")).show(ui).clicked() {
                sh.push("layer:add");
            }
        });
    });
    let active = canvas.doc.active_layer;
    let counts: Vec<usize> = (0..canvas.doc.layers.len()).map(|i| canvas.doc.shapes.iter().filter(|s| s.layer as usize == i).count()).collect();
    enum Act {
        Active(usize),
        Select(usize),
        Rename(usize, String),
        Color(usize, String, bool),
        Visible(usize),
        Locked(usize),
        KeepOut(usize),
        ClampHeight(usize, f64),
        Move(usize, usize),
        Duplicate(usize),
        Merge(usize, usize),
        Delete(usize, bool),
        Solo(usize),
        LockOthers(usize, bool),
        MoveSel(usize),
    }
    /// The row being dragged to another place in the list.
    #[derive(Clone, Copy)]
    struct LayerDrag(usize);
    // right-click a row (or its name): everything a layer can do
    fn menu(ui: &mut egui::Ui, sh: &mut Shell, acts: &mut Vec<Act>, layers: &[gcarve_core::document::Layer], i: usize, has_sel: bool, name_field: egui::Id) {
        use crate::widgets::{menu_check, menu_item, menu_separator, submenu};
        let (l, n) = (&layers[i], layers.len());
        let mut item = |ui: &mut egui::Ui, on: bool, text: &str, act: Act| {
            if ui.add_enabled_ui(on, |ui| menu_item(ui, text, "")).inner.clicked() {
                acts.push(act);
                ui.close();
            }
        };
        if menu_item(ui, i18n::t("Rename"), "").clicked() {
            ui.memory_mut(|m| m.request_focus(name_field));
            ui.close();
        }
        item(ui, true, i18n::t("Duplicate Layer"), Act::Duplicate(i));
        item(ui, true, i18n::t("Select Its Vectors"), Act::Select(i));
        item(ui, has_sel, i18n::t("Move the Selection to This Layer"), Act::MoveSel(i));
        menu_separator(ui);
        item(ui, i > 0, i18n::t("Move Up"), Act::Move(i, i.saturating_sub(1)));
        item(ui, i + 1 < n, i18n::t("Move Down"), Act::Move(i, i + 1));
        item(ui, i > 0, i18n::t("Move to Top"), Act::Move(i, 0));
        item(ui, i + 1 < n, i18n::t("Move to Bottom"), Act::Move(i, n - 1));
        menu_separator(ui);
        item(ui, true, if l.visible { i18n::t("Hide") } else { i18n::t("Show") }, Act::Visible(i));
        let only = layers.iter().enumerate().all(|(j, x)| x.visible == (j == i));
        item(ui, n > 1, if only { i18n::t("Show All Layers") } else { i18n::t("Show Only This Layer") }, Act::Solo(i));
        item(ui, true, if l.locked { i18n::t("Unlock") } else { i18n::t("Lock") }, Act::Locked(i));
        let others_locked = n > 1 && layers.iter().enumerate().all(|(j, x)| j == i || x.locked);
        item(ui, n > 1, if others_locked { i18n::t("Unlock the Other Layers") } else { i18n::t("Lock the Other Layers") }, Act::LockOthers(i, !others_locked));
        menu_separator(ui);
        let mut ko = l.keep_out;
        if menu_check(ui, i18n::t("Keep out (clamps, screws)"), "", &mut ko).on_hover_text(i18n::t("Shapes on this layer mark hold-downs: export warns when a toolpath comes down near one")).clicked() {
            acts.push(Act::KeepOut(i));
            ui.close();
        }
        submenu(ui, i18n::t("Toolpath for the whole layer"), |ui| {
            for (k, kind) in KIND_TYPES.iter().enumerate() {
                if *kind != OpType::Relief && menu_item(ui, i18n::t(shell::KINDS[k].0), "").clicked() {
                    sh.push(format!("layerop:{i}:{k}"));
                    ui.close();
                }
            }
        });
        menu_separator(ui);
        let mut item = |ui: &mut egui::Ui, on: bool, text: &str, tip: &str, act: Act| {
            if ui.add_enabled_ui(on, |ui| menu_item(ui, text, "").on_hover_text(tip)).inner.clicked() {
                acts.push(act);
                ui.close();
            }
        };
        item(ui, i > 0, i18n::t("Merge into the Layer Above"), i18n::t("Its vectors and whole-layer toolpaths join the layer above, then this layer goes"), Act::Merge(i, i.saturating_sub(1)));
        item(ui, n > 1, i18n::t("Delete Layer, Keep Its Vectors"), i18n::t("The vectors go to the first layer; toolpaths keep cutting them"), Act::Delete(i, false));
        item(ui, n > 1, i18n::t("Delete Layer and Its Vectors"), i18n::t("Everything on this layer, on every sheet, goes with it"), Act::Delete(i, true));
    }
    let mut acts = Vec::new();
    let w = ui.available_width();
    let has_sel = canvas.selection_count() > 0;
    let mut rows = Vec::new();
    ui.spacing_mut().item_spacing.y = 0.0;
    for (i, l) in canvas.doc.layers.iter().enumerate() {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 28.0), egui::Sense::click_and_drag());
        rows.push(rect);
        resp.dnd_set_drag_payload(LayerDrag(i));
        let on = active == i as i32;
        let fill = if on { theme::accent() } else if resp.hovered() { theme::row_hover() } else { Color32::TRANSPARENT };
        ui.painter().rect_filled(rect, 4.0, fill);
        if resp.double_clicked() {
            acts.push(Act::Select(i)); // Qt selectLayerShapes
        } else if resp.clicked() {
            acts.push(Act::Active(i));
        }
        let mut row = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(egui::vec2(6.0, 2.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
        row.spacing_mut().item_spacing.x = 4.0;
        // grip: drag it (or any free part of the row) up or down to reorder
        let (grip, gresp) = row.allocate_exact_size(egui::vec2(8.0, 16.0), egui::Sense::drag());
        let gresp = gresp.on_hover_cursor(egui::CursorIcon::Grab).tip(i18n::t("Drag to reorder · right-click the layer for more"));
        gresp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Other, true, "Reorder layer"));
        gresp.dnd_set_drag_payload(LayerDrag(i));
        let dots = if on { theme::ON_ACCENT } else { theme::text().gamma_multiply(0.45) };
        for k in 0..6 {
            row.painter().circle_filled(grip.center() + egui::vec2((k % 2) as f32 * 4.0 - 2.0, (k / 2) as f32 * 4.0 - 4.0), 1.0, dots);
        }
        // colour swatch = picker; ponytail: the press that starts a pick records the undo step, drags inside the
        // picker recolour live without more steps
        let mut col = hex(&l.color);
        row.spacing_mut().interact_size = egui::vec2(14.0, 14.0);
        if egui::color_picker::color_edit_button_srgba(&mut row, &mut col, egui::color_picker::Alpha::Opaque).tip(i18n::t("Layer color")).changed() {
            acts.push(Act::Color(i, format!("#{:02x}{:02x}{:02x}", col.r(), col.g(), col.b()), row.input(|inp| inp.pointer.any_pressed())));
        }
        // name: edited in a buffer, renamed (one undo step) when the field loses focus
        let id = row.id().with(("layer-name", i));
        let mut name = row.data(|d| d.get_temp::<String>(id)).unwrap_or_else(|| l.name.clone());
        let r = row.add(egui::TextEdit::singleline(&mut name).id(id.with("edit")).frame(egui::Frame::NONE).font(theme::font(12.0)).desired_width(w - 202.0).text_color(if on { Color32::WHITE } else { theme::text() }));
        if r.gained_focus() {
            acts.push(Act::Active(i));
        }
        resp.context_menu(|ui| menu(ui, sh, &mut acts, &canvas.doc.layers, i, has_sel, id.with("edit")));
        r.context_menu(|ui| menu(ui, sh, &mut acts, &canvas.doc.layers, i, has_sel, id.with("edit")));
        if r.has_focus() {
            row.data_mut(|d| d.insert_temp(id, name));
        } else {
            if r.lost_focus() {
                acts.push(Act::Rename(i, name));
            }
            row.data_mut(|d| d.remove::<String>(id));
        }
        row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |row| {
            if IconButton::new(if l.locked { "lock" } else { "unlock" }).size(15.0).padding(3.0).tip(i18n::t("Lock / unlock")).show(row).clicked() {
                acts.push(Act::Locked(i));
            }
            if IconButton::new(if l.visible { "eye" } else { "eye-off" }).size(15.0).padding(3.0).tip(i18n::t("Show / hide")).show(row).clicked() {
                acts.push(Act::Visible(i));
            }
            // a toolpath for the whole layer (new shapes on it join), and select everything on it
            let add = IconButton::new("add").size(15.0).padding(3.0).tip(i18n::t("Add a toolpath for everything on this layer")).show(row);
            egui::Popup::menu(&add).show(|ui| {
                let mut ko = l.keep_out;
                if crate::widgets::menu_check(ui, i18n::t("Keep out (clamps, screws)"), "", &mut ko).on_hover_text(i18n::t("Shapes on this layer mark hold-downs: export warns when a toolpath comes down near one")).clicked() {
                    acts.push(Act::KeepOut(i));
                    ui.close();
                }
                if l.keep_out {
                    ui.label(RichText::new(i18n::t("How tall the clamps are")).small().color(theme::text_dim()));
                    for h in [0.5, 1.0, 2.0, 3.0] {
                        let mut on = (if l.clamp_height > 0.0 { l.clamp_height } else { 1.0 } - h).abs() < 1e-6;
                        if crate::widgets::menu_check(ui, &format!("{h} in above the board"), "", &mut on).on_hover_text(i18n::t("The export check counts the bit holder's width, not just the bit, below this height")).clicked() {
                            acts.push(Act::ClampHeight(i, h));
                            ui.close();
                        }
                    }
                }
                crate::widgets::menu_separator(ui);
                ui.label(RichText::new(i18n::t("Toolpath for the whole layer")).small().color(theme::text_dim()));
                for (k, kind) in KIND_TYPES.iter().enumerate() {
                    if *kind == OpType::Relief {
                        continue;
                    }
                    if crate::widgets::menu_item(ui, i18n::t(shell::KINDS[k].0), "").clicked() {
                        sh.push(format!("layerop:{i}:{k}"));
                        ui.close();
                    }
                }
            });
            if IconButton::new("select").size(15.0).padding(3.0).tip(i18n::t("Select every vector on this layer (or double-click the row)")).show(row).clicked() {
                sh.push(format!("layersel:{i}"));
            }
            if l.keep_out {
                row.label(RichText::new(i18n::t("keep out")).size(11.0).color(theme::danger())).tip(i18n::t("Clamps / screws: export warns when a toolpath comes down near these shapes"));
            }
            let tps = canvas.doc.ops.iter().filter(|o| o.layer_scope == i as i32).count();
            if tps > 0 {
                row.label(RichText::new(format!("{tps} tp")).size(11.0).color(theme::mode_toolpaths())).tip(format!("{tps} toolpath(s) cover this whole layer"));
            }
            row.label(RichText::new(counts[i].to_string()).size(11.0).color(theme::text().gamma_multiply(0.5)));
        });
    }
    // a row on its way: a line shows where it lands, letting go puts it there
    if let (Some(from), Some(pos)) = (egui::DragAndDrop::payload::<LayerDrag>(ui.ctx()).map(|p| p.0), ui.ctx().pointer_interact_pos()) {
        let slot = rows.iter().filter(|r| r.center().y < pos.y).count();
        let y = if slot < rows.len() { rows[slot].top() } else { rows.last().map_or(0.0, |r| r.bottom()) };
        if slot != from && slot != from + 1 {
            ui.painter().hline(rows[0].x_range(), y, egui::Stroke::new(2.0, theme::accent()));
            if ui.input(|i| i.pointer.any_released()) {
                acts.push(Act::Move(from, if slot > from { slot - 1 } else { slot }));
            }
        }
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    ui.spacing_mut().item_spacing.y = 8.0;
    if canvas.selection_count() > 0 && canvas.doc.layers.len() > 1 {
        ui.add_space(6.0);
        if ui.button(i18n::t("Move selection to active layer")).clicked() {
            canvas.move_selection_to_layer(canvas.doc.active_layer);
        }
    }
    for a in acts {
        if matches!(a, Act::Move(..) | Act::Duplicate(_) | Act::Merge(..) | Act::Delete(..)) {
            sh.tp_layer = -1; // ponytail: the toolpath list's layer filter holds a row number, so it resets
        }
        match a {
            Act::Active(i) => canvas.doc.active_layer = i as i32,
            Act::Select(i) => canvas.select_layer_shapes(i as i32),
            Act::Move(a, b) => canvas.move_layer(a as i32, b as i32),
            Act::Duplicate(i) => canvas.duplicate_layer(i as i32),
            Act::Merge(a, b) => canvas.merge_layer(a as i32, b as i32),
            Act::Delete(i, true) => canvas.remove_layer_with_vectors(i as i32),
            Act::Delete(i, false) => canvas.remove_layer(i as i32),
            Act::Solo(i) => canvas.solo_layer(i as i32),
            Act::LockOthers(i, on) => canvas.lock_other_layers(i as i32, on),
            Act::MoveSel(i) => canvas.move_selection_to_layer(i as i32),
            Act::Rename(i, n) => canvas.rename_layer(i, &n),
            Act::Color(i, c, undo) => canvas.set_layer_color(i, &c, undo),
            Act::Visible(i) => {
                canvas.doc.layers[i].visible ^= true; // view state: not an undo step (Qt)
                canvas.mutated();
            }
            Act::Locked(i) => {
                canvas.doc.layers[i].locked ^= true;
                canvas.mutated();
            }
            Act::ClampHeight(i, h) => {
                canvas.doc.checkpoint();
                canvas.doc.layers[i].clamp_height = h;
                canvas.mutated();
            }
            Act::KeepOut(i) => {
                canvas.doc.checkpoint(); // changes what export checks: an undo step
                canvas.doc.layers[i].keep_out ^= true;
                canvas.mutated();
            }
        }
    }
}

fn toolpaths(ui: &mut egui::Ui, sh: &mut Shell, canvas: &mut Canvas, gen: Option<&Generated>) {
    let w = ui.available_width();
    let doc = &canvas.doc;
    let mut acts = Vec::new();
    // NEW TOOLPATH / SETUP tiles (Main.qml, same CommandGroup grid as ARRANGE / BOOLEAN; was the Toolpaths-mode rail)
    section(ui, i18n::t("NEW TOOLPATH"), theme::mode_toolpaths());
    let kinds: Vec<Tile> = shell::KINDS.iter().take(KIND_TYPES.len()).enumerate().map(|(i, (name, icon, tip))| {
        let relief = i == 7;
        // nothing selected: the dialog asks for shapes; a drawing of only a 3D model can take its outline (inbox #236)
        let on = if relief { !doc.reliefs.is_empty() } else { !doc.shapes.is_empty() || !doc.reliefs.is_empty() };
        Tile { id: format!("kind:{i}"), icon, text: i18n::t(name), tip: i18n::t(tip).to_string(), tint: kind_color(KIND_TYPES[i]), on, why: if relief { i18n::t("Import a 3D model first") } else { i18n::t("Draw or import shapes first") } }
    }).collect();
    tile_grid(ui, sh, &kinds);
    ui.add_space(6.0);
    section(ui, i18n::t("SETUP"), theme::group_setup());
    let setup: Vec<Tile> = ["tools", "machine", "posts", "board"].iter().map(|id| {
        let (icon, text, tip) = shell::def(id);
        Tile { id: id.to_string(), icon, text, tip: tip.to_string(), tint: theme::group_setup(), on: true, why: "" }
    }).collect();
    tile_grid(ui, sh, &setup);
    ui.add_space(6.0);
    section(ui, i18n::t("TOOLPATHS"), theme::text_dim());
    let old = canvas.paths_old;
    if doc.ops.is_empty() {
        ui.add_space(20.0);
        ui.vertical_centered(|ui| {
            ui.add(egui::Label::new(RichText::new(i18n::t("Select shapes, then pick a toolpath type above.")).color(theme::text().gamma_multiply(0.6))).wrap());
        });
    }
    // what each toolpath cuts on every sheet, and on which layers (worked out again only when the document changes)
    let nsheets = doc.sheets.len().max(1);
    if sh.tp_usage.0 != canvas.rev || sh.tp_usage.1.len() != doc.ops.len() || sh.tp_usage.1.first().is_some_and(|u| u.0.len() != nsheets) {
        sh.tp_usage = (canvas.rev, usage(doc));
    }
    let used = sh.tp_usage.1.clone();
    let active = doc.active_sheet.max(0) as usize;
    // one row of dropdowns: view (your folders / a folder per sheet / bits), which sheet, which layer; + new folder
    // two drop-downs to a row, each half the panel (three in one row read "Fold…", "All s…"): with several sheets the
    // view gets its own row
    let half = ((ui.available_width() - 4.0) / 2.0).floor() - 2.0;
    let view = |ui: &mut egui::Ui, sh: &mut Shell| {
        let views = [(VIEW_FOLDERS, i18n::t("Folders")), (VIEW_SHEETS, i18n::t("By sheet")), (VIEW_BITS, i18n::t("By bit"))];
        let current = views.iter().find(|v| v.0 == sh.tp_group).map_or(i18n::t("Folders"), |v| v.1);
        crate::widgets::combo_box("tp-view").selected_text(current).width(half).show_ui(ui, |ui| {
            for (g, name) in views {
                ui.selectable_value(&mut sh.tp_group, g, name);
            }
        }).response.tip(i18n::t("Folders: yours, drag toolpaths in. By sheet: a heading per sheet with the toolpaths that cut there. By bit: one G-code file per bit"));
    };
    if nsheets > 1 {
        ui.horizontal(|ui| view(ui, sh));
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let cw = half;
        if nsheets <= 1 {
            view(ui, sh);
        }
        if nsheets > 1 {
            let label = if sh.tp_this_sheet { crate::shell::sheet_name(doc, active) } else { i18n::t("All sheets").to_string() };
            crate::widgets::combo_box("tp-sheet").selected_text(label).width(cw).show_ui(ui, |ui| {
                ui.selectable_value(&mut sh.tp_this_sheet, false, i18n::t("All sheets"));
                ui.selectable_value(&mut sh.tp_this_sheet, true, i18n::tf("{sheet} (this one)", &[("sheet", &crate::shell::sheet_name(doc, active))]));
            }).response.tip(i18n::t("Every toolpath (the ones with nothing on this sheet grayed), or only the ones that cut on this sheet"));
        }
        let layers: Vec<(i32, String)> = std::iter::once((-1, i18n::t("All layers").to_string())).chain(doc.layers.iter().enumerate().map(|(i, l)| (i as i32, l.name.clone()))).collect();
        let current = layers.iter().find(|l| l.0 == sh.tp_layer).map_or(i18n::t("All layers").to_string(), |l| l.1.clone());
        crate::widgets::combo_box("tp-layer").selected_text(current).width(cw).show_ui(ui, |ui| {
            for (i, n) in &layers {
                ui.selectable_value(&mut sh.tp_layer, *i, n);
            }
        }).response.tip(i18n::t("Only the toolpaths that cut vectors on this layer"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if sh.tp_group == VIEW_BITS && !doc.ops.is_empty() && ui.small_button(i18n::t("Number")).tip(i18n::t("Give each bit here without a tool-changer number the lowest free one (T1, T2…)")).clicked() {
                acts.push(TpAct::AutoSlots);
            }
        });
    });
    // a new folder's name (+ Folder, or Group… for the picked toolpaths)
    if let Some(mut name) = sh.new_folder.take() {
        let mut keep = true;
        ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut name).hint_text(i18n::t("Folder name")).desired_width(150.0));
            r.request_focus();
            let ok = !name.trim().is_empty();
            if ok && (ui.small_button(i18n::t("Make")).clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))) {
                if sh.op_multi.is_empty() {
                    sh.empty_folders.insert(name.trim().to_string());
                    keep = false;
                } else {
                    acts.push(TpAct::GroupMany(sh.op_multi.iter().copied().collect(), name.trim().to_string()));
                }
            } else if ui.small_button(i18n::t("Cancel")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                keep = false;
            }
        });
        if keep {
            sh.new_folder = Some(name);
        }
    }
    // several toolpaths picked (⌘ / Shift-click): put them in a folder, new or existing
    sh.op_multi.retain(|&i| i < doc.ops.len());
    let names: Vec<String> = {
        let mut n: Vec<String> = group_ops(doc, |o| o.op_group.clone()).into_iter().map(|(k, _)| k).filter(|k| !k.is_empty()).collect();
        n.extend(sh.empty_folders.iter().filter(|f| !n.contains(f)).cloned().collect::<Vec<_>>());
        n
    };
    if !sh.op_multi.is_empty() && sh.new_folder.is_none() {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{} picked", sh.op_multi.len())).size(11.0).color(theme::text_dim()));
            if ui.small_button(i18n::t("Group…")).tip(i18n::t("Put the picked toolpaths in a new folder")).clicked() {
                sh.new_folder = Some(String::new());
            }
            if !names.is_empty() {
                ui.menu_button(i18n::t("Move to ▾"), |ui| {
                    for g in names.iter().map(String::as_str).chain([""]) {
                        if ui.button(if g.is_empty() { i18n::t("No folder") } else { g }).clicked() {
                            acts.push(TpAct::GroupMany(sh.op_multi.iter().copied().collect(), g.into()));
                            ui.close();
                        }
                    }
                });
            }
            if ui.small_button(i18n::t("Clear")).clicked() {
                sh.op_multi.clear();
            }
        });
    }
    // the headings and their toolpaths, filtered
    let shown = |i: usize| (!sh.tp_this_sheet || used[i].0.get(active).is_some_and(|&n| n > 0)) && (sh.tp_layer < 0 || used[i].1.contains(&sh.tp_layer));
    let mut heads: Vec<(Head, Vec<usize>)> = match sh.tp_group {
        VIEW_BITS => group_ops(doc, |o| o.tool.to_string()).into_iter().map(|(k, v)| (Head::Bit(k.parse().unwrap_or(0)), v)).collect(),
        VIEW_SHEETS => {
            let mut h: Vec<(Head, Vec<usize>)> = (0..nsheets).map(|j| (Head::Sheet(j), (0..doc.ops.len()).filter(|&i| used[i].0[j] > 0).collect())).collect();
            let idle: Vec<usize> = (0..doc.ops.len()).filter(|&i| used[i].0.iter().all(|&n| n == 0)).collect();
            if !idle.is_empty() {
                h.push((Head::Idle, idle));
            }
            h
        }
        _ => {
            let mut h: Vec<(Head, Vec<usize>)> = names.iter().map(|n| (Head::Folder(n.clone()), (0..doc.ops.len()).filter(|&i| doc.ops[i].op_group == *n).collect())).collect();
            let loose: Vec<usize> = (0..doc.ops.len()).filter(|&i| doc.ops[i].op_group.is_empty()).collect();
            if !loose.is_empty() {
                h.push((Head::Folder(String::new()), loose));
            }
            h
        }
    };
    for h in &mut heads {
        h.1.retain(|&i| shown(i));
    }
    let filtered = sh.tp_this_sheet || sh.tp_layer >= 0;
    if filtered && heads.iter().all(|h| h.1.is_empty()) && !doc.ops.is_empty() {
        ui.add_space(8.0);
        ui.label(RichText::new(i18n::t("No toolpath matches these filters.")).color(theme::text_dim()));
    }
    ui.spacing_mut().item_spacing.y = 0.0;
    for (head, ops) in &heads {
        // empty headings only for your own folders (somewhere to drop toolpaths), not while filtering
        if ops.is_empty() && !(matches!(head, Head::Folder(n) if !n.is_empty()) && !filtered) {
            continue;
        }
        if let Head::Bit(t) = head {
            if let Some(tool) = doc.tools.get(*t) {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&tool.name).size(11.0).family(crate::widgets::bold_family()).color(theme::text()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut v = tool.slot;
                        let r = ui.add(egui::DragValue::new(&mut v).range(0..=99).prefix("T").custom_formatter(|n, _| if n < 1.0 { "–".into() } else { format!("{n:.0}") }))
                            .tip(i18n::t("Tool-changer number for this bit (T in the G-code); – = numbered in cutting order"));
                        if v != tool.slot {
                            acts.push(TpAct::Slot(*t, v, r.drag_started() || !r.dragged()));
                        }
                    });
                });
            }
        } else if !(names.is_empty() && matches!(head, Head::Folder(n) if n.is_empty())) {
            // (no folders at all: the list needs no "Not in a folder" heading)
            ui.add_space(6.0);
            // heading: open / shut, name, count, eye for all; folders: export just these, rename, drop rows on it
            let key = match head {
                Head::Folder(n) => format!("f:{n}"),
                Head::Sheet(j) => format!("s:{j}"),
                _ => "idle".into(),
            };
            let shut = sh.folded.contains(&key);
            let (hr, hresp) = ui.allocate_exact_size(egui::vec2(w, 24.0), egui::Sense::click());
            let folder = if let Head::Folder(n) = head { Some(n.clone()) } else { None };
            let drop_here = folder.is_some() && hresp.dnd_hover_payload::<usize>().is_some();
            let here = matches!(head, Head::Sheet(j) if *j == active);
            let p = ui.painter();
            p.rect_filled(hr, 4.0, if drop_here { theme::accent().gamma_multiply(0.35) } else if hresp.hovered() { theme::row_hover() } else { Color32::TRANSPARENT });
            icons::paint(ui, if shut { "chevron-right" } else { "chevron-down" }, egui::Rect::from_min_size(hr.left_top() + egui::vec2(4.0, 5.0), egui::vec2(14.0, 14.0)), 14.0, theme::text_dim());
            let title = match head {
                Head::Folder(n) if n.is_empty() => i18n::t("Not in a folder").to_string(),
                Head::Folder(n) => n.clone(),
                Head::Sheet(j) => format!("{}{}", crate::shell::sheet_name(doc, *j), if here { i18n::t("  ·  this sheet") } else { "" }),
                _ => i18n::t("Cutting nothing yet").into(),
            };
            ui.painter().text(hr.left_center() + egui::vec2(22.0, 0.0), egui::Align2::LEFT_CENTER, format!("{title}  ({})", ops.len()), theme::font(12.0), if here { theme::accent() } else { theme::text() });
            // painted text: screen readers (and the UI tests) get the heading from here
            hresp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::CollapsingHeader, ui.is_enabled(), format!("{title} ({})", ops.len())));
            if let (Some(f), Some(i)) = (&folder, hresp.dnd_release_payload::<usize>()) {
                acts.push(TpAct::Group(*i, f.clone()));
            }
            if hresp.clicked() {
                if shut { sh.folded.remove(&key); } else { sh.folded.insert(key.clone()); }
            }
            let all_on = !ops.is_empty() && ops.iter().all(|&i| doc.ops[i].visible);
            let br = egui::Rect::from_min_max(egui::pos2(hr.right() - 56.0, hr.top()), hr.right_bottom());
            let mut b = ui.new_child(egui::UiBuilder::new().max_rect(br).layout(egui::Layout::right_to_left(egui::Align::Center)));
            if !ops.is_empty() && IconButton::new(if all_on { "eye" } else { "eye-off" }).size(14.0).padding(3.0).tip(if all_on { i18n::t("Hide every toolpath here") } else { i18n::t("Show every toolpath here") }).show(&mut b).clicked() {
                acts.push(TpAct::Show(ops.clone(), !all_on));
            }
            if let Some(f) = folder.as_ref().filter(|f| !f.is_empty()) {
                if !ops.is_empty() && IconButton::new("export").size(14.0).padding(3.0).tip(i18n::t("Export only this folder's toolpaths")).show(&mut b).clicked() {
                    sh.push(format!("exportgroup:{f}"));
                }
                let f = f.clone();
                hresp.tip(i18n::t("Click to open or shut · drag toolpaths here · right-click to rename")).context_menu(|ui| {
                    let id = ui.id().with(("rename-op-group", &f));
                    let mut name = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_else(|| f.clone());
                    ui.label(i18n::t("Rename folder"));
                    let e = ui.text_edit_singleline(&mut name);
                    if e.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !name.trim().is_empty() {
                        acts.push(TpAct::Rename(f.clone(), name.trim().into()));
                        ui.close();
                    }
                    ui.data_mut(|d| d.insert_temp(id, name));
                    if crate::widgets::menu_item(ui, i18n::t("Remove the folder (its toolpaths stay)"), "").clicked() {
                        acts.push(TpAct::Rename(f.clone(), String::new()));
                        sh.empty_folders.remove(&f);
                        ui.close();
                    }
                });
            }
            if shut {
                continue;
            }
        }
        for &i in ops {
            if let Some(from) = op_row(ui, sh, doc, i, w, &names, &mut acts, gen.and_then(|g| g.minutes.get(i)).copied().unwrap_or(0.0), old, &used[i].0, active) {
                // a row dropped on a row: into that row's folder
                if let (Head::Folder(f), true) = (head, from != i) {
                    acts.push(TpAct::Group(from, f.clone()));
                }
            }
        }
    }
    // the job's time and, with a board price or shop rate (Job Setup), its cost
    if let Some(g) = gen.filter(|_| !doc.ops.is_empty()) {
        let mins: f64 = g.minutes.iter().sum();
        let t = if mins < 90.0 { format!("{mins:.0} min") } else { format!("{:.1} h", mins / 60.0) };
        let line = match doc.material.cost(mins) {
            Some(c) => i18n::tf("This sheet: about {t} · ${c}", &[("t", &t), ("c", &format!("{:.2}", c))]),
            None => i18n::tf("This sheet: about {t}", &[("t", &t)]),
        };
        ui.add_space(4.0);
        ui.label(RichText::new(line).size(11.0).color(theme::text_dim())).tip(i18n::t("Machine time estimate. Set a board price and shop rate in Job Setup to see the cost."));
    }
    // a new folder at the end of the folder list (the dropdown row has no room)
    if sh.tp_group == VIEW_FOLDERS && !doc.ops.is_empty() && sh.new_folder.is_none() {
        ui.add_space(6.0);
        if ui.add(egui::Label::new(RichText::new(i18n::t("+ New folder")).size(12.0).color(theme::accent())).sense(egui::Sense::click())).tip(i18n::t("A new, empty folder: then drag toolpaths onto it")).clicked() {
            sh.new_folder = Some(String::new());
            sh.op_multi.clear();
        }
    }
    for a in acts {
        match a {
            TpAct::Toggle(i) => {
                canvas.doc.ops[i].visible = !canvas.doc.ops[i].visible;
                canvas.rev += 1; // preview only; the document itself is unchanged
            }
            TpAct::Edit(i) => sh.push(format!("opedit:{i}")),
            TpAct::Move(i, d) => {
                let j = i as i64 + d as i64;
                if j >= 0 && (j as usize) < canvas.doc.ops.len() {
                    canvas.doc.checkpoint();
                    canvas.doc.ops.swap(i, j as usize);
                    sh.op_sel = Some(j as usize);
                    canvas.touch();
                }
            }
            TpAct::Duplicate(i) => {
                canvas.doc.checkpoint();
                let mut op = canvas.doc.ops[i].clone();
                op.name += " copy";
                canvas.doc.ops.insert(i + 1, op);
                sh.op_sel = Some(i + 1);
                canvas.touch();
            }
            TpAct::Group(i, g) => {
                canvas.doc.checkpoint();
                canvas.doc.ops[i].op_group = g;
                canvas.touch();
            }
            TpAct::GroupMany(is, g) => {
                canvas.doc.checkpoint();
                for i in is {
                    if let Some(o) = canvas.doc.ops.get_mut(i) {
                        o.op_group = g.clone();
                    }
                }
                sh.op_multi.clear();
                sh.new_folder = None;
                sh.tp_group = VIEW_FOLDERS; // show the folders
                canvas.touch();
            }
            TpAct::SheetScope(i, sc) => {
                canvas.doc.checkpoint();
                canvas.doc.ops[i].sheet_scope = sc;
                canvas.touch();
            }
            TpAct::LayerEverywhere(i, l) => {
                canvas.doc.checkpoint();
                let op = &mut canvas.doc.ops[i];
                (op.layer_scope, op.group_scope, op.all_vectors, op.sheet_scope) = (l, 0, false, -1);
                op.shape_ids.clear();
                canvas.touch();
            }
            TpAct::Show(is, on) => {
                for i in is {
                    canvas.doc.ops[i].visible = on;
                }
                canvas.rev += 1; // preview only
            }
            TpAct::Rename(old, new) => {
                canvas.doc.checkpoint();
                canvas.doc.ops.iter_mut().filter(|o| o.op_group == old).for_each(|o| o.op_group = new.clone());
                canvas.touch();
            }
            TpAct::Slot(t, v, undo) => {
                if undo {
                    canvas.doc.checkpoint();
                }
                canvas.doc.tools[t].slot = v;
                canvas.touch();
            }
            TpAct::AutoSlots => {
                canvas.doc.checkpoint();
                let used: Vec<usize> = group_ops(&canvas.doc, |o| o.tool.to_string()).iter().filter_map(|(k, _)| k.parse().ok()).collect();
                for t in used {
                    if canvas.doc.tools.get(t).is_some_and(|x| x.slot == 0) {
                        let taken: Vec<i32> = canvas.doc.tools.iter().map(|x| x.slot).collect();
                        canvas.doc.tools[t].slot = (1..).find(|s| !taken.contains(s)).unwrap_or(1);
                    }
                }
                canvas.touch();
            }
        }
    }
}

enum TpAct {
    Toggle(usize),
    /// show (true) or hide the previews of these toolpaths
    Show(Vec<usize>, bool),
    /// these toolpaths into this folder ("" = none)
    GroupMany(Vec<usize>, String),
    /// the sheet a toolpath cuts on (-1 = all)
    SheetScope(usize, i32),
    /// a toolpath on picked vectors cuts their layer on every sheet instead
    LayerEverywhere(usize, i32),
    Edit(usize),
    Group(usize, String),
    /// op index, -1 up / +1 down in the cutting order
    Move(usize, i32),
    Duplicate(usize),
    Rename(String, String),
    /// tool index, new slot, start of an edit (= undo step)
    Slot(usize, i32, bool),
    AutoSlots,
}

/// The toolpath list's views (`Shell::tp_group`)
pub const VIEW_FOLDERS: u8 = 0;
pub const VIEW_BITS: u8 = 1;
pub const VIEW_SHEETS: u8 = 2;

enum Head {
    Folder(String),
    Sheet(usize),
    /// toolpaths with no vectors on any sheet
    Idle,
    Bit(usize),
}

/// vectors cut per sheet, and the layers they are on
pub type OpUsage = (Vec<usize>, std::collections::BTreeSet<i32>);

/// Per toolpath: how many vectors it cuts on each sheet, and the layers they are on (`Document::op_shape_ids_on`,
/// done with an id map so a big job stays quick).
pub fn usage(doc: &gcarve_core::document::Document) -> Vec<OpUsage> {
    let n = doc.sheets.len().max(1);
    let at: std::collections::HashMap<i32, (i32, i32)> = doc.shapes.iter().map(|s| (s.id, (s.sheet, s.layer))).collect();
    let keep_out = |l: i32| usize::try_from(l).ok().and_then(|i| doc.layers.get(i)).is_some_and(|l| l.keep_out);
    doc.ops.iter().map(|op| {
        let mut counts = vec![0usize; n];
        let mut layers = std::collections::BTreeSet::new();
        let mut add = |sheet: i32, layer: i32| {
            if (op.sheet_scope < 0 || op.sheet_scope == sheet) && (0..n as i32).contains(&sheet) {
                counts[sheet as usize] += 1;
                layers.insert(layer);
            }
        };
        if op.layer_scope < 0 && op.group_scope == 0 && !op.all_vectors {
            for id in &op.shape_ids {
                if let Some(&(s, l)) = at.get(id) {
                    add(s, l);
                }
            }
        } else {
            for s in &doc.shapes {
                let hit = if op.all_vectors { !keep_out(s.layer) } else { (op.layer_scope >= 0 && s.layer == op.layer_scope) || (op.group_scope > 0 && s.group == op.group_scope) };
                if hit {
                    add(s.sheet, s.layer);
                }
            }
        }
        (counts, layers)
    }).collect()
}

/// Toolpath indices grouped by `key`, groups in order of first use
fn group_ops(doc: &gcarve_core::document::Document, key: impl Fn(&gcarve_core::document::Op) -> String) -> Vec<(String, Vec<usize>)> {
    let mut out: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, op) in doc.ops.iter().enumerate() {
        let k = key(op);
        match out.iter_mut().find(|(g, _)| *g == k) {
            Some((_, v)) => v.push(i),
            None => out.push((k, vec![i])),
        }
    }
    out
}

/// One toolpath row: kind icon, name · side, bit · summary, the sheets it cuts on, eye; right-click = where it cuts
/// and its folder. Returns the toolpath dragged onto it, if one was dropped here. `used`: vectors it cuts on each
/// sheet; `active`: the sheet on screen (rows with nothing there are greyed).
#[allow(clippy::too_many_arguments)]
fn op_row(ui: &mut egui::Ui, sh: &mut Shell, doc: &gcarve_core::document::Document, i: usize, w: f32, groups: &[String], acts: &mut Vec<TpAct>, minutes: f64, old: bool, used: &[usize], active: usize) -> Option<usize> {
    let op = &doc.ops[i];
    let k = shell::kind_index(op.kind);
    let col = kind_color(op.kind);
    let (side, info) = shell::op_summary(doc, op);
    let tool = doc.tools.get(op.tool as usize).map(|t| t.name.as_str()).unwrap_or("?");
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, 36.0), egui::Sense::click_and_drag());
    resp.dnd_set_drag_payload(i); // drag a row onto a folder (or a row in one) to move it there
    let dropped = resp.dnd_release_payload::<usize>().map(|p| *p);
    let on = sh.op_sel == Some(i) || sh.op_multi.contains(&i);
    let fill = if on { theme::accent() } else if resp.hovered() { theme::row_hover() } else { Color32::TRANSPARENT };
    let p = ui.painter();
    p.rect_filled(rect, 4.0, fill);
    p.rect_filled(egui::Rect::from_min_max(rect.left_top() + egui::vec2(3.0, 3.0), egui::pos2(rect.left() + 6.0, rect.bottom() - 3.0)), 1.5, col);
    let here = used.get(active).is_some_and(|&n| n > 0);
    let alpha = if !here { 0.4 } else if op.visible { 1.0 } else { 0.55 };
    let icon_col = if on { Color32::WHITE } else { col };
    icons::paint(ui, shell::KINDS[k].1, egui::Rect::from_min_size(rect.left_top() + egui::vec2(12.0, 10.0), egui::vec2(16.0, 16.0)), 16.0, icon_col.gamma_multiply(alpha));
    let tc = if on { Color32::WHITE } else { theme::text() }.gamma_multiply(alpha);
    let tx = rect.left() + 34.0;
    let p = ui.painter_at(egui::Rect::from_min_max(rect.left_top(), egui::pos2(rect.right() - 30.0, rect.bottom())));
    p.text(egui::pos2(tx, rect.top() + 4.0), egui::Align2::LEFT_TOP, format!("{}  ·  {side}", op.name), theme::font(12.0), tc);
    if minutes > 0.0 {
        // rough cutting time, right-aligned on the name line
        let t = if minutes < 1.0 { i18n::t("<1 min").to_string() } else if minutes < 90.0 { format!("{minutes:.0} min") } else { format!("{:.1} h", minutes / 60.0) };
        // from before the last edit: faded until the toolpaths are worked out again
        let g = p.layout_no_wrap(t, theme::font(11.0), tc.gamma_multiply(if old { 0.3 } else { 0.6 }));
        let at = egui::pos2(rect.right() - 34.0 - g.size().x, rect.top() + 5.0);
        p.rect_filled(egui::Rect::from_min_size(at - egui::vec2(6.0, 1.0), g.size() + egui::vec2(6.0, 2.0)), 0.0, if on { theme::accent() } else if resp.hovered() { theme::row_hover() } else { theme::panel() });
        p.galley(at, g, tc);
    }
    // where it cuts, when that is not simply its picked shapes on every sheet
    let place = match (op.sheet_scope, op.all_vectors) {
        (s, true) if s >= 0 => format!("all vectors, sheet {}  ·  ", s + 1),
        (_, true) => i18n::t("all vectors  ·  ").to_string(),
        (s, _) if s >= 0 => i18n::tf("{sheet} only  ·  ", &[("sheet", &crate::shell::sheet_name(doc, s as usize))]),
        _ => String::new(),
    };
    // the depth before the bit: a long bit name cut it off (UX review 2026-11-27)
    let info = if here || used.len() < 2 { format!("{place}{info}  ·  {tool}") } else { format!("not on this sheet  ·  {place}{tool}") };
    let mut info_right = rect.right() - 34.0;
    // sheet column: the sheets it cuts on, this one in the accent colour ("all" when every sheet)
    if used.len() > 1 {
        let on: Vec<usize> = (0..used.len()).filter(|&j| used[j] > 0).collect();
        let font = theme::font(10.0);
        let mut job = egui::text::LayoutJob::default();
        let fmt = |c: Color32| egui::TextFormat { font_id: font.clone(), color: c, ..Default::default() };
        if on.is_empty() {
            job.append(i18n::t("no sheet"), 0.0, fmt(theme::orange()));
        } else if on.len() == used.len() && on.len() > 3 {
            job.append(&format!("all {}", on.len()), 0.0, fmt(if sh.op_sel == Some(i) { Color32::WHITE } else { theme::accent() }));
        } else {
            for (k, j) in on.iter().enumerate() {
                let c = if *j == active { if sh.op_sel == Some(i) { Color32::WHITE } else { theme::accent() } } else { tc.gamma_multiply(0.6) };
                let word = if k > 0 { " " } else if on.len() == 1 { i18n::t("sheet ") } else { i18n::t("sheets ") }; // a bare "1" read as a count
                job.append(&format!("{word}{}", j + 1), 0.0, fmt(c));
            }
        }
        let g = ui.painter().layout_job(job);
        let at = egui::pos2(rect.right() - 34.0 - g.size().x, rect.top() + 20.0);
        let bg = if sh.op_sel == Some(i) || sh.op_multi.contains(&i) { theme::accent() } else if resp.hovered() { theme::row_hover() } else { theme::panel() };
        ui.painter().rect_filled(egui::Rect::from_min_size(at - egui::vec2(6.0, 1.0), g.size() + egui::vec2(6.0, 2.0)), 0.0, bg);
        ui.painter().galley(at, g, tc);
        info_right = at.x - 10.0;
    }
    // the second line ends in "…" where the sheet numbers start, not cut through a word
    let mut job = egui::text::LayoutJob::simple_singleline(info, theme::font(11.0), tc.gamma_multiply(0.75));
    job.wrap = egui::text::TextWrapping::truncate_at_width((info_right - tx).max(20.0));
    let g = ui.painter().layout_job(job);
    ui.painter().galley(egui::pos2(tx, rect.top() + 19.0), g, tc);
    let eye = egui::Rect::from_center_size(egui::pos2(rect.right() - 14.0, rect.center().y), egui::vec2(21.0, 21.0));
    let mut e = ui.new_child(egui::UiBuilder::new().max_rect(eye).layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight))); // new_child: `put` would advance the row cursor
    let er = IconButton::new(if op.visible { "eye" } else { "eye-off" }).size(15.0).padding(3.0).tip(if op.visible { i18n::t("Hide this toolpath's preview") } else { i18n::t("Show this toolpath's preview") }).show(&mut e);
    if er.clicked() {
        acts.push(TpAct::Toggle(i));
    } else if resp.double_clicked() {
        acts.push(TpAct::Edit(i));
    } else if resp.clicked() {
        if ui.input(|inp| inp.modifiers.command || inp.modifiers.shift) {
            // pick several (for Group…); the first click keeps the row that was selected
            if let Some(s) = sh.op_sel.take() {
                sh.op_multi.insert(s);
            }
            if !sh.op_multi.remove(&i) {
                sh.op_multi.insert(i);
            }
        } else {
            sh.op_multi.clear();
            sh.op_sel = Some(i);
            sh.push(format!("opselect:{i}")); // every shape of the toolpath (layer / group scope too), Qt selectOpShapes
        }
    }
    resp.context_menu(|ui| {
        // the list order is the cutting order (per bit): pockets and carving before the cut-out
        for (label, act) in [(i18n::t("Edit…"), TpAct::Edit(i)), (i18n::t("Duplicate"), TpAct::Duplicate(i)), (i18n::t("Cut Earlier (move up)"), TpAct::Move(i, -1)), (i18n::t("Cut Later (move down)"), TpAct::Move(i, 1))] {
            if crate::widgets::menu_item(ui, label, "").clicked() {
                acts.push(act);
                ui.close();
            }
        }
        // where it cuts: every sheet / this sheet only / its layer everywhere (VCarve makes moving a toolpath to every
        // sheet hard)
        if doc.sheets.len() > 1 {
            crate::widgets::menu_separator(ui);
            if op.sheet_scope >= 0 && crate::widgets::menu_item(ui, i18n::t("Cut on all sheets"), "").clicked() {
                acts.push(TpAct::SheetScope(i, -1));
                ui.close();
            }
            if op.sheet_scope != doc.active_sheet && crate::widgets::menu_item(ui, &i18n::tf("Cut on {doc} only", &[("doc", &(crate::shell::sheet_name(doc, doc.active_sheet.max(0) as usize)))]), "").clicked() {
                acts.push(TpAct::SheetScope(i, doc.active_sheet));
                ui.close();
            }
        }
        let own_layers: std::collections::BTreeSet<i32> = op.shape_ids.iter().filter_map(|id| doc.find(*id)).map(|s| s.layer).collect();
        if op.layer_scope < 0 && !op.all_vectors && op.group_scope == 0 && own_layers.len() == 1 {
            let l = *own_layers.iter().next().unwrap_or(&0);
            let name = doc.layers.get(l as usize).map_or(String::new(), |x| x.name.clone());
            if crate::widgets::menu_item(ui, &i18n::tf("Cut layer “{name}” on every sheet", &[("name", &name)]), "").on_hover_text(i18n::t("Instead of its picked vectors: everything on that layer, on every sheet, including vectors added later")).clicked() {
                acts.push(TpAct::LayerEverywhere(i, l));
                ui.close();
            }
        }
        crate::widgets::menu_separator(ui);
        ui.label(RichText::new(i18n::t("Folder")).small().color(theme::text_dim()));
        for g in groups.iter().map(String::as_str).chain([""]) {
            let label = if g.is_empty() { i18n::t("No folder") } else { g };
            if ui.radio(op.op_group == g, label).clicked() {
                acts.push(TpAct::Group(i, g.into()));
                ui.close();
            }
        }
        let id = ui.id().with("new-op-group");
        let mut name = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_default();
        let r = ui.add(egui::TextEdit::singleline(&mut name).hint_text(i18n::t("New folder…")).desired_width(160.0));
        if r.lost_focus() && ui.input(|inp| inp.key_pressed(egui::Key::Enter)) && !name.trim().is_empty() {
            acts.push(TpAct::Group(i, name.trim().into()));
            name.clear();
            ui.close();
        }
        ui.data_mut(|d| d.insert_temp(id, name));
    });
    dropped
}

/// Board fields driven by variables (Qt Canvas::boardBindings): "W = board-w  ·  Thickness = t2"
pub fn board_bindings(doc: &gcarve_core::document::Document) -> String {
    [("w", "W"), ("h", "H"), ("t", i18n::t("Thickness")), ("safeZ", i18n::t("Safe Z")), ("retractZ", i18n::t("Retract Z"))]
        .iter()
        .filter_map(|(k, label)| doc.material.bind.get(*k).map(|e| format!("{label} = {e}")))
        .collect::<Vec<_>>()
        .join("  ·  ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn board_bindings_line() {
        let mut d = gcarve_core::document::Document::default();
        assert_eq!(super::board_bindings(&d), "");
        d.material.bind.insert("t".into(), "ply".into());
        d.material.bind.insert("w".into(), "2 * side".into());
        assert_eq!(super::board_bindings(&d), "W = 2 * side  ·  Thickness = ply");
    }
}

#[cfg(test)]
mod usage_tests {
    use gcarve_core::document::{Document, Op};
    use gcarve_core::geom::make_rect;

    #[test]
    fn usage_counts_each_sheet_and_layer() {
        let mut d = Document::default();
        d.sheets = vec![d.material.clone(), d.material.clone()];
        let a = d.add(make_rect(0.0, 0.0, 1.0, 1.0), None);
        d.set_active_sheet(1);
        let b = d.add(make_rect(0.0, 0.0, 1.0, 1.0), None);
        let _c = d.add(make_rect(2.0, 0.0, 3.0, 1.0), None);
        d.ops = vec![
            Op { shape_ids: vec![a, b], ..Default::default() },
            Op { all_vectors: true, sheet_scope: 1, ..Default::default() },
            Op { layer_scope: 0, ..Default::default() },
        ];
        let u = super::usage(&d);
        assert_eq!(u[0].0, vec![1, 1], "picked vectors on both sheets");
        assert_eq!(u[1].0, vec![0, 2], "all vectors, sheet 2 only");
        assert_eq!(u[2].0, vec![1, 2], "a layer on every sheet");
        assert!(u[2].1.contains(&0));
    }
}

/// A 3 × 3 dot picker for a shape's anchor (`Shape::anchor`): 0 bottom-left … 8 top-right. True when clicked.
fn anchor_picker(ui: &mut egui::Ui, value: &mut i32) -> bool {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect(rect.shrink(4.0), 3.0, theme::field(), egui::Stroke::new(1.0, theme::border_strong()), egui::StrokeKind::Inside);
    let mut changed = false;
    for a in 0..9 {
        let (fx, fy) = gcarve_core::document::anchor_frac(a);
        let c = egui::pos2(rect.left() + 8.0 + fx as f32 * (rect.width() - 16.0), rect.bottom() - 8.0 - fy as f32 * (rect.height() - 16.0));
        let r = ui.interact(egui::Rect::from_center_size(c, egui::vec2(13.0, 13.0)), ui.id().with(("anchor", a)), egui::Sense::click()).on_hover_text(format!("Grow from the {}", gcarve_core::document::ANCHOR_NAMES[a as usize]));
        let on = *value == a;
        p.circle_filled(c, if on { 4.5 } else { 2.5 }, if on { theme::accent() } else if r.hovered() { theme::text() } else { theme::text_dim() });
        if r.clicked() {
            *value = a;
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod field_tests {
    use super::*;

    /// owner's user report 2026-11-03: the X / Y / W / H fields looked editable but took no typing (the text was
    /// refilled from the shape every frame)
    #[test]
    fn a_typed_x_moves_the_selection() {
        let mut c = Canvas::default();
        let id = c.doc.add(gcarve_core::geom::make_rect(1.0, 1.0, 3.0, 2.0), None);
        c.sel = [id].into_iter().collect();
        c.sel_changed();
        let mut sh = Shell::new();
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 400.0));
        let frame = |c: &mut Canvas, sh: &mut Shell, events: Vec<egui::Event>| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                egui::CentralPanel::default().show(ui, |ui| properties(ui, sh, c));
            });
            out.textures_delta.clear();
        };
        let key = |key, pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Default::default() };
        frame(&mut c, &mut sh, vec![]);
        frame(&mut c, &mut sh, vec![key(egui::Key::Tab, true), key(egui::Key::Tab, false)]);
        frame(&mut c, &mut sh, vec![key(egui::Key::A, true)]); // let the focus settle
        let mut select_all = key(egui::Key::A, true);
        if let egui::Event::Key { modifiers, .. } = &mut select_all {
            *modifiers = egui::Modifiers::COMMAND;
        }
        frame(&mut c, &mut sh, vec![select_all]);
        frame(&mut c, &mut sh, vec![egui::Event::Text("5".into())]);
        frame(&mut c, &mut sh, vec![]);
        frame(&mut c, &mut sh, vec![key(egui::Key::Enter, true), key(egui::Key::Enter, false)]);
        let b = c.selection_size().unwrap();
        assert!((b.x0 - 5.0).abs() < 1e-6, "x is {} (field text {:?})", b.x0, sh.edit[0]);
    }
}
