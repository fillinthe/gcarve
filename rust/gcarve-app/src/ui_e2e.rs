//! End-to-end UI checks: the real app driven through AccessKit (egui_kittest), the way a person uses it.
//! Every menu command is run; in whatever it opens, every field must keep what is typed into it and every checkbox
//! must toggle, and nothing may stop the app. (Owner 2026-11-03, after Properties X / Y / W / H took no typing.)

use eframe::egui;
use eframe::egui::accesskit;
use egui_kittest::kittest::{by, NodeT, Queryable};
use egui_kittest::Harness;
use std::collections::HashSet;

type H = Harness<'static, crate::app::App>;

/// a sandbox: no settings written, no pickers / browsers / downloads, no network, an empty config folder
fn sandbox() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        gcarve_ui::store::freeze();
        let home = std::env::temp_dir().join(format!("gcarve-ui-e2e-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&home);
        // ponytail: process-wide env, set once before any app starts; no other test reads the config folder
        std::env::set_var("HOME", &home);
        std::env::set_var("GCARVE_CLOUD_URL", "http://127.0.0.1:9");
    });
}

fn harness(demo: bool) -> H {
    sandbox();
    // GCARVE_E2E_SIZE=390x780: the same checks in a phone-sized window
    let size = std::env::var("GCARVE_E2E_SIZE").ok().and_then(|v| v.split_once('x').and_then(|(w, h)| Some(egui::vec2(w.parse().ok()?, h.parse().ok()?)))).unwrap_or(egui::vec2(1400.0, 900.0));
    let mut h = Harness::builder().with_size(size).with_max_steps(400).build_eframe(|cc| crate::app::App::new(cc));
    h.run_steps(4);
    if demo {
        // the showcase project (every toolpath type, layers, two sheets), everything selected, in Design
        h.state_mut().test_open("showcase.tlp", include_bytes!("../../../samples/showcase.tlp"));
        h.run_steps(4);
        h.state_mut().test_push("selectall");
        h.run_steps(3);
    }
    h
}

/// every command id in the menu bar: the last string of each `item(…, "id")` call or `(…, "id")` table row in
/// shell.rs `menus` (a few plain words come along; they only give "Unknown command")
fn menu_ids() -> Vec<String> {
    let src = include_str!("shell.rs");
    let body = &src[src.find("pub fn menus").unwrap()..];
    let body = &body[..body[1..].find("\npub fn ").unwrap_or(body.len() - 1)];
    let mut ids: Vec<String> = Vec::new();
    for (end, _) in body.match_indices("\")") {
        let Some(start) = body[..end].rfind('"') else { continue };
        let id = &body[start + 1..end];
        if id.starts_with(|c: char| c.is_ascii_lowercase()) && id.chars().all(|c| c.is_ascii_alphanumeric() || ":._-".contains(c)) && !ids.iter().any(|i| i == id) {
            ids.push(id.to_string());
        }
    }
    // and every "Do it" of Help › How Do I…? (the tasks the app tells people they can do)
    for (_, _, cmd) in crate::dialogs::guide::TOPICS {
        if !cmd.is_empty() && !ids.iter().any(|i| i == cmd) {
            ids.push(cmd.to_string());
        }
    }
    ids
}

#[derive(Clone)]
struct Seen {
    id: String,
    role: accesskit::Role,
    label: String,
    value: String,
    toggled: Option<bool>,
}

fn nodes(h: &H) -> Vec<Seen> {
    h.root()
        .query_all(by())
        .map(|n| {
            let a = n.accesskit_node();
            Seen { id: format!("{:?}", a.id()), role: a.role(), label: a.label().unwrap_or_default(), value: a.value().unwrap_or_default(), toggled: a.toggled().map(|t| t == accesskit::Toggled::True) }
        })
        .collect()
}

fn find(h: &H, id: &str) -> Option<Seen> {
    nodes(h).into_iter().find(|n| n.id == id)
}

/// like a person: scrolled into view, then clicked with the pointer (by AccessKit where the click can't land);
/// false when the node is gone or sits under another window (a floating dialog over the side panel)
fn click(h: &mut H, id: &str) -> bool {
    let Some(node) = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == id) else { return false };
    node.scroll_to_me();
    h.run_steps(12); // the scroll animates: click once it has settled
    for _ in 0..2 {
        let Some(node) = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == id) else { return false };
        let r = node.rect();
        // its own window, if any; any other window over its middle hides it
        let mut own = None;
        let mut p = node.accesskit_node().parent();
        while let Some(a) = p {
            if a.role() == accesskit::Role::Window {
                own = Some(a.id());
                break;
            }
            p = a.parent();
        }
        if h.root().query_all(by()).any(|w| w.accesskit_node().role() == accesskit::Role::Window && Some(w.accesskit_node().id()) != own && w.rect().contains(r.center())) {
            return false;
        }
        // only partly shown (the bottom edge of a scrolled list, under the dialog's OK / Cancel row): scroll on a bit
        if r.height() < 18.0 && h.ctx.content_rect().contains(r.center()) {
            h.event(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -60.0), modifiers: egui::Modifiers::NONE, phase: egui::TouchPhase::Move });
            h.run_steps(8);
            continue;
        }
        // wider than the screen (a phone): tap the part that shows, as a person would
        let shows = r.intersect(h.ctx.content_rect());
        if h.ctx.content_rect().contains_rect(r) {
            node.click();
        } else if shows.width() >= 12.0 && shows.height() >= 12.0 {
            let at = shows.center();
            h.event(egui::Event::PointerMoved(at));
            for pressed in [true, false] {
                h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
                h.run_steps(1);
            }
        } else {
            node.click_accesskit();
        }
        return true;
    }
    false
}

/// type into every field and toggle every checkbox among the nodes not in `before`; problems go to `bad`
fn exercise(h: &mut H, what: &str, before: &HashSet<String>, bad: &mut Vec<String>) {
    use accesskit::Role;
    let fresh: Vec<Seen> = nodes(h).into_iter().filter(|n| !before.contains(&n.id)).collect();
    if std::env::var("GCARVE_E2E_VERBOSE").is_ok() {
        let count = |r: &[Role]| fresh.iter().filter(|n| r.contains(&n.role)).count();
        eprintln!("{what}: {} fields, {} checkboxes, {} drop-downs, {} buttons", count(&[Role::TextInput, Role::MultilineTextInput]), count(&[Role::CheckBox]), count(&[Role::ComboBox]), count(&[Role::Button]));
    }
    for f in fresh.iter().filter(|n| n.role == Role::TextInput || n.role == Role::MultilineTextInput) {
        let Some(node) = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == f.id) else { continue };
        if node.accesskit_node().is_disabled() {
            continue;
        }
        if !click(h, &f.id) {
            continue; // gone, or under another window
        }
        h.run_steps(2);
        let focused = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == f.id).is_some_and(|n| n.is_focused());
        let hit = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == f.id).map(|n| n.rect());
        if !focused && std::env::var("GCARVE_E2E_VERBOSE").is_ok() {
            let p = hit.map(|r| r.center()).unwrap_or_default();
            let over: Vec<String> = h.root().query_all(by()).filter(|n| n.accesskit_node().bounding_box().is_some() && n.rect().contains(p)).map(|n| format!("{:?} {:?} {:?}", n.accesskit_node().role(), n.accesskit_node().label(), n.rect())).collect();
            eprintln!("{what}: click at {p:?} found {over:#?}");
        }
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run_steps(1);
        let Some(node) = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == f.id) else { continue };
        node.type_text("7");
        h.run_steps(3);
        match find(h, &f.id) {
            Some(n) if n.value.contains('7') => {}
            Some(n) => bad.push(format!("{what}: field {:?} (was {:?}) did not keep typing: shows {:?} (focused after the click: {focused}, at {hit:?})", f.label, f.value, n.value)),
            None => {} // typing changed the dialog (a search filtered it): fine
        }
        h.key_press(egui::Key::Tab);
        h.run_steps(2);
    }
    for f in fresh.iter().filter(|n| n.role == Role::ComboBox) {
        let Some(node) = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == f.id) else { continue };
        if node.accesskit_node().is_disabled() {
            continue;
        }
        let was = node.accesskit_node().value().unwrap_or_default();
        if was == "English" {
            continue; // the language list: another language would stay set for the rest of the run
        }
        node.scroll_to_me();
        h.run_steps(12);
        let Some(node) = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == f.id) else { continue };
        let shown: HashSet<String> = nodes(h).into_iter().map(|n| n.id).collect();
        let at = node.rect();
        node.click_accesskit();
        h.run_steps(3);
        // the list's choices: new buttons, the last one that isn't the current value
        let choice = h
            .root()
            .query_all(by())
            .filter(|n| {
                let a = n.accesskit_node();
                !shown.contains(&format!("{:?}", a.id())) && a.role() == Role::Button && a.label().is_some_and(|l| !l.is_empty() && l != was) && n.rect().min.x < at.max.x && n.rect().max.x > at.min.x
            })
            .map(|n| Seen { id: format!("{:?}", n.accesskit_node().id()), role: Role::Button, label: n.accesskit_node().label().unwrap_or_default(), value: String::new(), toggled: None })
            .collect::<Vec<_>>();
        // a menu (3D view's View / Mouse) runs commands and keeps its title: only lists that offer the current value
        // are choices; a choice that is the current value with a note ("✓ same size") is no change
        let listed = nodes(h).into_iter().any(|n| !shown.contains(&n.id) && n.label == was);
        if std::env::var("GCARVE_E2E_DUMP").is_ok() {
            eprintln!("{was:?} at {at:?}: {} candidates {:?}, listed {listed}", choice.len(), choice.iter().map(|c| c.label.clone()).collect::<Vec<_>>());
            eprintln!("{was:?} opened: {:?}", nodes(h).into_iter().filter(|n| !shown.contains(&n.id)).map(|n| format!("{:?} {:?} {:?}", n.role, n.label, n.value)).collect::<Vec<_>>());
        }
        let choice = if listed { choice.into_iter().rfind(|c| !c.label.starts_with(&was)) } else { None };
        let Some(choice) = choice else {
            if std::env::var("GCARVE_E2E_VERBOSE").is_ok() {
                eprintln!("{what}: drop-down {was:?} showed no other choice");
            }
            if nodes(h).into_iter().any(|n| !shown.contains(&n.id)) {
                h.key_press(egui::Key::Escape); // close what opened
                h.run_steps(2);
            }
            continue;
        };
        // the list floats over everything: AccessKit click (the window check in `click` would think it hidden)
        if let Some(c) = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == choice.id) {
            c.click_accesskit();
        }
        h.run_steps(3);
        if find(h, &choice.id).is_some() {
            h.key_press(egui::Key::Escape); // the list is still open (the choice was scrolled away): close it
            h.run_steps(2);
        }
        if std::env::var("GCARVE_E2E_VERBOSE").is_ok() {
            eprintln!("{what}: drop-down {was:?} → picked {:?} → shows {:?}", choice.label, find(h, &f.id).map(|n| n.value));
        }
        if let Some(n) = find(h, &f.id) {
            if n.value == was {
                bad.push(format!("{what}: drop-down showing {was:?} did not change when {:?} was picked", choice.label));
            }
        }
    }
    for f in fresh.iter().filter(|n| n.role == Role::CheckBox) {
        let Some(node) = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == f.id) else { continue };
        if node.accesskit_node().is_disabled() {
            continue;
        }
        let was = node.accesskit_node().toggled().map(|t| t == accesskit::Toggled::True);
        if !click(h, &f.id) {
            continue;
        }
        h.run_steps(3);
        if let Some(n) = find(h, &f.id) {
            if n.toggled == was {
                let r = h.root().query_all(by()).find(|x| format!("{:?}", x.accesskit_node().id()) == f.id).map(|x| x.rect());
                let p = r.map(|r| r.center()).unwrap_or_default();
                let over: Vec<String> = h.root().query_all(by()).filter(|n| n.accesskit_node().bounding_box().is_some() && n.rect().contains(p)).map(|n| format!("{:?} {:?}", n.accesskit_node().role(), n.accesskit_node().label())).collect();
                bad.push(format!("{what}: checkbox {:?} did not toggle (at {r:?}, under {over:?})", f.label));
            }
        }
    }
}

fn run_command(demo: bool, id: &str, bad: &mut Vec<String>) {
    let id = id.to_string();
    let mut problems = Vec::new();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut h = harness(demo);
        let before: HashSet<_> = nodes(&h).into_iter().map(|n| n.id).collect();
        h.state_mut().test_push(&id);
        h.run_steps(6);
        exercise(&mut h, &format!("{id} ({})", if demo { "showcase" } else { "empty drawing" }), &before, &mut problems);
    }));
    bad.extend(problems);
    if let Err(e) = r {
        let msg = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
        bad.push(format!("{id} ({}): the app stopped: {msg}", if demo { "showcase" } else { "empty drawing" }));
    }
}

/// Slow in a debug build: `cargo test --release -p gcarve-app ui_e2e -- --ignored` (before every release)
#[test]
#[ignore]
fn every_menu_command_opens_and_its_fields_take_typing() {
    let ids = menu_ids();
    assert!(ids.len() > 80, "menu ids not found: {ids:?}");
    if std::env::var("GCARVE_E2E_VERBOSE").is_ok() {
        eprintln!("{} commands: {ids:?}", ids.len());
    }
    let only = std::env::var("GCARVE_E2E_ONLY").ok();
    let mut bad = Vec::new();
    for id in &ids {
        if matches!(id.as_str(), "quit" | "closetab") || only.as_deref().is_some_and(|o| !o.split(',').any(|o| id == o)) {
            continue;
        }
        run_command(true, id, &mut bad); // the showcase project, everything selected
        if id != "mcp" {
            run_command(false, id, &mut bad); // a new empty drawing (MCP: the first run holds port 47110, and says so)
        }
    }
    assert!(bad.is_empty(), "{} problems:\n{}", bad.len(), bad.join("\n"));
}

/// the side panel with the demo selected: Properties (X / Y / W / H: user report #16), Layers, Toolpaths
/// while drawing on the desktop the previews come from the second thread: frames keep running meanwhile, and what
/// arrives is what a full run gives
#[test]
fn previews_arrive_from_the_second_thread_while_frames_keep_running() {
    let mut h = harness(true);
    h.state_mut().test_bg_gen();
    h.run_steps(1);
    assert_eq!(h.state().test_gen_matches(), None, "the frame did not wait for the toolpaths");
    let mut got = None;
    for _ in 0..600 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        h.run_steps(1);
        got = h.state().test_gen_matches();
        if got.is_some() {
            break;
        }
    }
    assert_eq!(got, Some(true));
}

#[test]
fn the_side_panel_fields_take_typing() {
    let mut bad = Vec::new();
    let mut h = harness(true);
    if h.ctx.content_rect().width() < 760.0 {
        h.state_mut().test_push("panels"); // narrow windows start with the side panel folded
        h.run_steps(4);
    }
    exercise(&mut h, "side panel › Properties", &HashSet::new(), &mut bad);
    for tab in ["Layers", "Toolpaths"] {
        let before: HashSet<_> = nodes(&h).into_iter().map(|n| n.id).collect();
        let id = nodes(&h).into_iter().find(|n| n.label == tab).map(|n| n.id).unwrap_or_else(|| panic!("no {tab} tab"));
        click(&mut h, &id);
        h.run_steps(4);
        exercise(&mut h, &format!("side panel › {tab}"), &before, &mut bad);
    }
    assert!(bad.is_empty(), "{} problems:\n{}", bad.len(), bad.join("\n"));
}

/// a value typed into a Properties field (it changes the drawing at once) comes back off with one Undo
#[test]
#[ignore]
fn typing_in_the_properties_panel_can_be_undone() {
    let mut bad = Vec::new();
    let harness = |demo| {
        let mut h = harness(demo);
        if h.ctx.content_rect().width() < 760.0 {
            h.state_mut().test_push("panels"); // folded at start on a narrow window: open it, as a person would
            h.run_steps(4);
        }
        h
    };
    let fields: Vec<Seen> = nodes(&harness(true)).into_iter().filter(|n| n.role == accesskit::Role::TextInput).collect();
    let mut tried = 0;
    for f in &fields {
        let mut h = harness(true);
        let was = gcarve_core::project::save_project(&h.state_mut().test_doc());
        if !click(&mut h, &f.id) {
            continue;
        }
        h.run_steps(2);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        if let Some(node) = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == f.id) {
            node.type_text("3");
        }
        h.key_press(egui::Key::Enter);
        h.run_steps(4);
        if gcarve_core::project::save_project(&h.state_mut().test_doc()) == was {
            continue; // not a drawing field (search, zoom)
        }
        tried += 1;
        undo_redo(&mut h, &was, &format!("Properties field {:?}", f.label), &mut bad);
    }
    assert!(tried >= 4, "only {tried} of {} fields changed the drawing", fields.len());
    assert!(bad.is_empty(), "{} problems:\n{}", bad.len(), bad.join("\n"));
}

/// Every button in whatever each menu command opens is pressed, one per fresh app, and the app must keep going (and
/// still save a project that loads). Slow in a debug build: `cargo test --release -p gcarve-app ui_e2e -- --ignored`.
#[test]
#[ignore]
fn every_button_in_every_dialog_can_be_pressed() {
    let only = std::env::var("GCARVE_E2E_ONLY").ok();
    let mut bad = Vec::new();
    let mut pressed = 0;
    for id in menu_ids() {
        if matches!(id.as_str(), "quit" | "closetab") || only.as_deref().is_some_and(|o| !o.split(',').any(|o| id == o)) {
            continue;
        }
        let open = |id: &str| {
            let mut h = harness(true);
            let before: HashSet<_> = nodes(&h).into_iter().map(|n| n.id).collect();
            h.state_mut().test_push(id);
            h.run_steps(6);
            let buttons: Vec<Seen> = nodes(&h).into_iter().filter(|n| !before.contains(&n.id) && n.role == accesskit::Role::Button).collect();
            (h, buttons)
        };
        let Ok((_, buttons)) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| open(&id))) else {
            bad.push(format!("{id}: the app stopped opening it"));
            continue;
        };
        for b in &buttons {
            pressed += 1;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (mut h, _) = open(&id);
                if let Some(node) = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == b.id) {
                    if !node.accesskit_node().is_disabled() {
                        node.click_accesskit();
                    }
                }
                h.run_steps(8);
                let doc = gcarve_core::project::save_project(&h.state_mut().test_doc());
                gcarve_core::project::load_project(&doc).map(|_| ())
            }));
            match r {
                Ok(Ok(())) => {}
                Ok(Err(e)) => bad.push(format!("{id} › {:?}: the project no longer loads: {e}", b.label)),
                Err(e) => {
                    let msg = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                    bad.push(format!("{id} › {:?}: the app stopped: {msg}", b.label));
                }
            }
        }
    }
    eprintln!("{pressed} buttons pressed");
    assert!(bad.is_empty(), "{} problems:\n{}", bad.len(), bad.join("\n"));
}

/// press the OK (or Add / Import) of whatever opened since `before`; false when there is none
fn press_ok(h: &mut H, before: &HashSet<String>) -> bool {
    let Some(ok) = nodes(h).into_iter().find(|n| !before.contains(&n.id) && n.role == accesskit::Role::Button && matches!(n.label.as_str(), "OK" | "Add" | "Import")) else {
        if std::env::var("GCARVE_E2E_VERBOSE").is_ok() {
            eprintln!("no OK among: {:?} / windows {:?}", nodes(h).into_iter().filter(|n| !before.contains(&n.id)).map(|n| (n.role, n.label)).collect::<Vec<_>>(), nodes(h).into_iter().filter(|n| n.role == accesskit::Role::Window).map(|n| n.label).collect::<Vec<_>>());
        }
        return false;
    };
    let hit = click(h, &ok.id);
    h.run_steps(10);
    hit
}

/// run a command and press OK in what it opens
fn command_ok(h: &mut H, id: &str) -> bool {
    let before: HashSet<_> = nodes(h).into_iter().map(|n| n.id).collect();
    h.state_mut().test_push(id);
    h.run_steps(std::env::var("GCARVE_E2E_STEPS").ok().and_then(|v| v.parse().ok()).unwrap_or(6));
    press_ok(h, &before)
}

/// the job as File › Export writes it: some files, no safety findings, no toolpath warnings (`foreign`: a file made
/// elsewhere may carry its own, and cut a little into the spoilboard on purpose)
fn exports_cleanly_from(h: &mut H, what: &str, foreign: bool, bad: &mut Vec<String>) {
    let doc = h.state_mut().test_doc();
    let (r, warnings) = h.state_mut().test_export();
    let Some(r) = r else { return bad.push(format!("{what}: nothing to export")) };
    if r.files.is_empty() || r.files.iter().any(|f| !f.text.contains("G1") && !f.text.contains("G01")) {
        bad.push(format!("{what}: {} files, some without cuts ({} toolpaths)", r.files.len(), doc.ops.len()));
    }
    // saved and opened again, the project must give the same files (nothing lost in the save)
    let gcode = |d: &gcarve_core::document::Document| {
        use gcarve_core::pipeline;
        let post = pipeline::active_post(d, &|_| None);
        pipeline::export(d, &pipeline::regenerate(d), "p", "", 0.0, &post).files.into_iter().map(|f| (f.filename, f.text)).collect::<Vec<_>>()
    };
    match gcarve_core::project::load_project(&gcarve_core::project::save_project(&doc)) {
        Ok(back) if gcode(&back) != gcode(&doc) => bad.push(format!("{what}: saved and opened again, it exports different G-code")),
        Ok(_) => {}
        Err(e) => bad.push(format!("{what}: the saved project does not open: {e}")),
    }
    let safety: Vec<&String> = r.safety.iter().filter(|f| !(foreign && f.contains("into the spoilboard"))).collect();
    if !safety.is_empty() {
        bad.push(format!("{what}: export safety: {safety:?}"));
    }
    if !warnings.is_empty() && !foreign {
        bad.push(format!("{what}: toolpath warnings: {warnings:?}"));
    }
}

/// pick a drawing tool and click the middle of the canvas; type `words` into the box that opens; press OK / Add
fn draw_by_click(h: &mut H, tool: &str, words: Option<&str>) -> bool {
    let before: HashSet<_> = nodes(h).into_iter().map(|n| n.id).collect();
    h.state_mut().test_push(tool);
    h.run_steps(4);
    // the Text tool opens its box at once; the shape tools wait for a click
    if !nodes(h).iter().any(|n| !before.contains(&n.id) && n.role == accesskit::Role::Button && n.label == "OK") {
        let at = h.ctx.content_rect().center();
        h.event(egui::Event::PointerMoved(at));
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
            h.run_steps(2);
        }
        h.run_steps(4);
    }
    if let Some(words) = words {
        let Some(f) = nodes(h).into_iter().find(|n| !before.contains(&n.id) && matches!(n.role, accesskit::Role::TextInput | accesskit::Role::MultilineTextInput)) else { return false };
        click(h, &f.id);
        h.run_steps(2);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        if let Some(node) = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == f.id) {
            node.type_text(words);
        }
        h.run_steps(3);
    }
    press_ok(h, &before)
}

fn exports_cleanly(h: &mut H, what: &str, bad: &mut Vec<String>) {
    exports_cleanly_from(h, what, false, bad)
}

/// Undo must give back `was` exactly, Redo what was there before the Undo
/// (id counters such as "nextText" may stay ahead: they only keep ids unique)
fn undo_redo(h: &mut H, was: &str, what: &str, bad: &mut Vec<String>) {
    let plain = |t: &str| t.lines().filter(|l| !l.trim_start().starts_with("\"next")).collect::<Vec<_>>().join("\n");
    let was = plain(was);
    let save = |h: &mut H| plain(&gcarve_core::project::save_project(&h.state_mut().test_doc()));
    let after = save(h);
    h.state_mut().test_push("undo");
    h.run_steps(3);
    let undone = save(h);
    if undone != was {
        bad.push(format!("{what}: Undo did not give the drawing back ({})", first_difference(&was, &undone)));
    }
    h.state_mut().test_push("redo");
    h.run_steps(3);
    let redone = save(h);
    if redone != after {
        bad.push(format!("{what}: Redo did not bring the change back ({})", first_difference(&after, &redone)));
    }
}

/// where two project texts part: a little of each, for the message
fn first_difference(a: &str, b: &str) -> String {
    let i = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    let i = (0..=i).rev().find(|&k| a.is_char_boundary(k) && b.is_char_boundary(k)).unwrap_or(0);
    let s = i.saturating_sub(60);
    let s = (0..=s).rev().find(|&k| a.is_char_boundary(k) && b.is_char_boundary(k)).unwrap_or(0);
    let cut = |t: &str| t[s..].chars().take(140).collect::<String>();
    format!("expected …{:?}, got …{:?}", cut(a), cut(b))
}

/// select everything, make each toolpath kind with its dialog's defaults, then the export must be clean
fn toolpaths_then_export(h: &mut H, kinds: &[&str], what: &str, bad: &mut Vec<String>) {
    for k in kinds {
        let n = h.state_mut().test_doc().ops.len();
        h.state_mut().test_push("selectall");
        h.run_steps(3);
        let was = gcarve_core::project::save_project(&h.state_mut().test_doc());
        if !command_ok(h, k) || h.state_mut().test_doc().ops.len() <= n {
            return bad.push(format!("{what}: {k}: no toolpath after OK"));
        }
        undo_redo(h, &was, &format!("{what}: {k}"), bad);
    }
    exports_cleanly(h, what, bad);
}

/// The tasks the app offers, done through the UI from start to G-code: each wizard with its own defaults and OK,
/// and a rectangle drawn with the mouse and cut out with a Profile. (`cargo test --release … -- --ignored`)
#[test]
#[ignore]
fn the_tasks_the_app_offers_end_in_clean_g_code() {
    let mut bad = Vec::new();
    // new-project wizards: OK must give a whole job
    for id in ["sign", "clock", "spoilboard", "doors", "cutplan", "cabinet", "tray"] {
        let mut h = harness(false);
        if !command_ok(&mut h, id) {
            bad.push(format!("{id}: no OK button"));
            continue;
        }
        if h.state_mut().test_doc().ops.is_empty() {
            bad.push(format!("{id}: OK made no toolpaths"));
            continue;
        }
        exports_cleanly(&mut h, id, &mut bad);
    }
    // drawing generators on an empty drawing: OK must add vectors
    for id in ["qr", "puzzle", "boxmaker", "hinge", "joinery"] {
        let mut h = harness(false);
        let n = h.state_mut().test_doc().shapes.len();
        if !command_ok(&mut h, id) {
            bad.push(format!("{id}: no OK button"));
        } else if h.state_mut().test_doc().shapes.len() <= n {
            bad.push(format!("{id}: OK added no vectors"));
        }
    }
    // plain jobs: a rectangle by a click with the Rectangle tool, then toolpaths on it, then Export
    for (kinds, what) in [(&["kind:0"][..], "rectangle + profile"), (&["kind:1"][..], "rectangle + pocket"), (&["inlay"][..], "rectangle + Inlay Wizard"),
        (&["kind:8"][..], "rectangle + chamfer"), (&["kind:9"][..], "rectangle + prism"),
        (&["kind:10"][..], "rectangle + texture"), (&["kind:6"][..], "rectangle + flute"), (&["kind:4"][..], "circle + bore")] {
        let mut h = harness(false);
        let tool = if what.starts_with("circle") { "tool:ellipse" } else { "tool:rect" };
        if !draw_by_click(&mut h, tool, None) || h.state_mut().test_doc().shapes.is_empty() {
            bad.push(format!("{tool} by a click: no size box, or no shape"));
            continue;
        }
        toolpaths_then_export(&mut h, kinds, what, &mut bad);
    }
    // words: the Text tool, a click, type them, OK, then V-carve them
    let mut h = harness(false);
    if !draw_by_click(&mut h, "tool:text", Some("OAK")) || h.state_mut().test_doc().texts.is_empty() {
        bad.push("text by a click: no text dialog, or no text".into());
    } else {
        toolpaths_then_export(&mut h, &["kind:3"], "text + V-carve", &mut bad);
    }
    // files opened as File › Open does: drawings get a Profile; projects, Carbide Create and G-code export as they are
    let files: [(&str, &[u8]); 5] = [
        ("demo.svg", include_bytes!("../../../samples/demo.svg")),
        ("demo.dxf", include_bytes!("../../../samples/demo.dxf")),
        ("cabinet.tlp", include_bytes!("../../../samples/cabinet.tlp")),
        ("small.c2d", include_bytes!("../../testdata/c2d/small.c2d")),
        ("01_V90.tap", include_bytes!("../../../reference/01_V90.tap")),
    ];
    for (name, bytes) in files {
        let mut h = harness(false);
        let before: HashSet<_> = nodes(&h).into_iter().map(|n| n.id).collect();
        h.state_mut().test_open(name, bytes);
        h.run_steps(6);
        press_ok(&mut h, &before); // G-code opens the import box first
        if h.state_mut().test_doc().shapes.is_empty() && h.state_mut().test_doc().ops.is_empty() {
            bad.push(format!("{name}: opened nothing"));
        } else if h.state_mut().test_doc().ops.is_empty() {
            toolpaths_then_export(&mut h, &["kind:0"], &format!("{name} + profile"), &mut bad);
        } else {
            exports_cleanly_from(&mut h, name, true, &mut bad);
        }
    }
    // the vector tools on a drawing (a rectangle and the word OAK, all selected): OK must change it
    // (Align acts from its own buttons: the button sweep presses those)
    for id in ["offset", "dogbone", "vtexture", "plates", "shelfpins", "stencil", "array", "nest"] {
        let mut h = harness(false);
        let words = if id == "plates" { "{1}" } else { "OAK" }; // a plate's text names a field of the list
        if !draw_by_click(&mut h, "tool:rect", None) || !draw_by_click(&mut h, "tool:text", Some(words)) {
            bad.push(format!("{id}: could not draw the rectangle and text"));
            continue;
        }
        h.state_mut().test_push("selectall");
        h.run_steps(3);
        let was = gcarve_core::project::save_project(&h.state_mut().test_doc());
        if !command_ok(&mut h, id) {
            bad.push(format!("{id}: no OK button"));
        } else if gcarve_core::project::save_project(&h.state_mut().test_doc()) == was {
            bad.push(format!("{id}: OK left the drawing as it was"));
        } else {
            undo_redo(&mut h, &was, id, &mut bad);
        }
    }
    assert!(bad.is_empty(), "{} problems:\n{}", bad.len(), bad.join("\n"));
}


/// ticket #43: Tab into a number field selects it, so typing replaces the value; a click still just places the cursor
#[test]
fn tab_into_a_field_selects_its_text() {
    let mut texts = vec!["0.750".to_string(), "0.125".to_string()];
    let mut h = Harness::builder().with_size(egui::vec2(300.0, 120.0)).build_ui_state(
        |ui, t: &mut Vec<String>| {
            for (i, s) in t.iter_mut().enumerate() {
                ui.add(egui::TextEdit::singleline(s).id(egui::Id::new(("f", i))));
            }
            crate::widgets::select_on_tab(ui.ctx());
        },
        std::mem::take(&mut texts),
    );
    h.ctx.memory_mut(|m| m.request_focus(egui::Id::new(("f", 0))));
    h.run();
    h.key_press(egui::Key::Tab);
    h.run();
    h.event(egui::Event::Text("0.5".into())); // typed into the field Tab went to
    h.run();
    assert_eq!(h.state()[1], "0.5", "typing after Tab replaces the value");
    assert_eq!(h.state()[0], "0.750");
    // focus that didn't come from Tab (a click) leaves the text alone
    h.ctx.memory_mut(|m| m.request_focus(egui::Id::new(("f", 0))));
    h.run();
    h.run();
    h.event(egui::Event::Text("1".into()));
    h.run();
    assert_ne!(h.state()[0], "1", "no select-all without Tab");
}

/// a toolpath form open on one drawing closes when another tab comes up (error log 2026-11-30: editing toolpath 7,
/// File › New Tray opened a new tab, and OK wrote toolpath 7 of an empty list: the app stopped)
#[test]
fn an_open_toolpath_form_closes_when_another_drawing_comes_up() {
    let mut h = harness(true);
    h.state_mut().test_edit_op(6);
    h.run_steps(2);
    assert!(h.state().test_op_open());
    h.state_mut().test_new_tab();
    h.run_steps(3);
    assert!(!h.state().test_op_open(), "the form followed the new drawing");
}

/// owner 2026-12-02: "if I am saving I should not be able to quit"
#[test]
fn a_quit_asked_for_during_a_save_waits_for_the_save() {
    let mut h = harness(false);
    // a server that takes the upload and never answers
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let ctx = h.ctx.clone();
    h.state_mut().test_cloud_save(&ctx, &base);
    let close = |h: &mut H| h.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
    close(&mut h);
    h.run_steps(3);
    assert!(h.state().test_quit_waiting(), "the quit is held while the save is on its way");
    drop(server); // the save is answered (here: the line drops)
    let t = std::time::Instant::now();
    while h.state().test_quit_waiting() && t.elapsed().as_secs() < 20 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        h.run_steps(1);
    }
    assert!(!h.state().test_quit_waiting(), "and goes on once it has landed");
}

/// inbox #236: a 3D model can be cut free (the board round it cleared to its lowest point) and turned a quarter turn
/// from the 3D Models dialog; both survive a save and load.
#[test]
fn a_model_is_cut_free_and_turned_from_the_3d_models_dialog() {
    let mut h = harness(false);
    h.state_mut().test_open("pyramid.stl", include_bytes!("../../../samples/pyramid.stl"));
    h.run_steps(6);
    assert_eq!(h.state_mut().test_doc().reliefs.len(), 1, "the model came in");
    assert!(h.state_mut().test_doc().reliefs[0].tris.is_some(), "its triangles are kept for turning");
    h.state_mut().test_push("reliefs");
    h.run_steps(4);
    for label in ["Cut the part free", "Turn 90°"] {
        let n = nodes(&h).into_iter().find(|n| n.label == label).unwrap_or_else(|| panic!("no {label:?} in 3D Models"));
        assert!(click(&mut h, &n.id));
        h.run_steps(4);
    }
    let doc = h.state_mut().test_doc();
    assert!(doc.reliefs[0].free && doc.reliefs[0].spin == 1, "free {} spin {}", doc.reliefs[0].free, doc.reliefs[0].spin);
    let back = gcarve_core::project::load_project(&gcarve_core::project::save_project(&doc)).expect("loads");
    assert!(back.reliefs[0].free && back.reliefs[0].spin == 1, "kept in the project");
}

/// inbox #236 (the rest of the list): a model is picked by clicking it on the drawing, Properties shows it with its
/// steps (cut it out with tabs, view in 3D), and the 3D toolpath takes laps following the outline over only where the
/// model stands; all of it survives a save.
#[test]
fn a_model_picked_on_the_drawing_is_cut_out_viewed_in_3d_and_finished_with_laps() {
    let mut h = harness(false);
    h.state_mut().test_open("pyramid.stl", include_bytes!("../../../samples/pyramid.stl"));
    h.run_steps(6);
    // import opens the 3D Models dialog: close it to reach the drawing
    let close = nodes(&h).into_iter().find(|n| n.label == "Close" && n.role == accesskit::Role::Button).expect("3D Models is open");
    assert!(click(&mut h, &close.id));
    h.run_steps(4);
    let r = h.state_mut().test_doc().reliefs[0].clone();
    let at = h.state_mut().test_to_screen(r.x + r.w / 2.0, r.y + r.h / 2.0).expect("the drawing is on screen");
    h.event(egui::Event::PointerMoved(at));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.run_steps(2);
    }
    h.run_steps(4);
    let has = |h: &H, label: &str| nodes(h).into_iter().find(|n| n.label == label || n.label.starts_with(label));
    assert!(h.state_mut().test_relief_pick() > 0 && has(&h, "Settings…").is_some(), "Properties shows the picked model");
    let b = has(&h, "Cut it out with tabs").expect("its cut-out button");
    assert!(click(&mut h, &b.id));
    h.run_steps(4);
    let doc = h.state_mut().test_doc();
    let cut = doc.ops.last().expect("a cut-out toolpath");
    assert!(cut.kind == gcarve_core::document::OpType::Profile && cut.tabs && cut.tab_count == 4 && !cut.shape_ids.is_empty(), "a Profile with tabs round the outline");
    // ticket #236 follow-up ("tabs can't be placed, I can't tell where they are"): the cut-out's form opens with its
    // four tabs shown on the drawing and ready to edit; a click on the outline adds a fifth
    let (placed, auto) = h.state_mut().test_tab_marks();
    assert!(h.state_mut().test_op_open() && placed.is_empty() && auto.len() == 4, "the form shows the 4 tabs: {placed:?} {auto:?}");
    let outline = doc.find(cut.shape_ids[0]).expect("the outline").c.clone();
    let far = outline.nodes.iter().map(|n| n.p).max_by(|a, b| {
        let d = |p: &gcarve_core::geom::Pt| auto.iter().map(|m| (m[0] - p.x).hypot(m[1] - p.y)).fold(f64::MAX, f64::min);
        d(a).total_cmp(&d(b))
    }).unwrap();
    let at = h.state_mut().test_to_screen(far.x, far.y).expect("on screen");
    h.event(egui::Event::PointerMoved(at));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.run_steps(2);
    }
    h.run_steps(4);
    assert_eq!(h.state_mut().test_tab_marks().0.len(), 5, "the click on the outline added a tab to the four");
    let ok = nodes(&h).into_iter().find(|n| n.role == accesskit::Role::Button && n.label == "OK").expect("OK");
    assert!(click(&mut h, &ok.id));
    h.run_steps(6);
    assert_eq!(h.state_mut().test_doc().ops.last().unwrap().tab_points.len(), 5, "kept by the toolpath");
    // the cut-out selects the new outline; the sheet bar's 3D button shows the models in 3D
    let b = nodes(&h).into_iter().find(|n| n.label == "3D" && n.role == accesskit::Role::Button).expect("the 3D view button");
    assert!(click(&mut h, &b.id));
    h.run_steps(6);
    assert!(h.state_mut().test_design3d(), "Design shows the models in 3D");
    h.state_mut().test_push("design3d");
    h.run_steps(4);
    // the 3D toolpath: laps following the outline, only where the model stands (Esc lets go of the outline first)
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    h.state_mut().test_push("kind:7");
    h.run_steps(4);
    for (combo, choice) in [("Rows", "Laps following the outline"), ("The model's box", "Only where the model stands")] {
        let c = nodes(&h).into_iter().find(|n| n.role == accesskit::Role::ComboBox && n.value == combo).unwrap_or_else(|| panic!("no {combo:?} drop-down"));
        if let Some(node) = h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == c.id) {
            node.scroll_to_me();
        }
        h.run_steps(6);
        let shown: HashSet<String> = nodes(&h).into_iter().map(|n| n.id).collect();
        assert!(click(&mut h, &c.id));
        h.run_steps(3);
        let o = nodes(&h).into_iter().find(|n| !shown.contains(&n.id) && n.label == choice).unwrap_or_else(|| panic!("no {choice:?} choice"));
        h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == o.id).expect("the choice").click_accesskit();
        h.run_steps(3);
    }
    assert!(h.state_mut().test_op_open(), "the 3D toolpath dialog is open");
    let ok = nodes(&h).into_iter().find(|n| n.role == accesskit::Role::Button && n.label == "OK").expect("OK");
    assert!(click(&mut h, &ok.id));
    h.run_steps(10);
    assert!(!h.state_mut().test_op_open(), "OK closed it: {:?}", nodes(&h).into_iter().filter(|n| n.role == accesskit::Role::Window).map(|n| n.label).collect::<Vec<_>>());
    let doc = h.state_mut().test_doc();
    let op = doc.ops.iter().find(|o| o.kind == gcarve_core::document::OpType::Relief).expect("the 3D toolpath");
    assert_eq!((op.relief_way, op.relief_area), (2, 1));
    let back = gcarve_core::project::load_project(&gcarve_core::project::save_project(&doc)).expect("loads");
    let op = back.ops.iter().find(|o| o.kind == gcarve_core::document::OpType::Relief).unwrap();
    assert_eq!((op.relief_way, op.relief_area), (2, 1), "kept in the project");
    // in Simulate the sheet bar's 3D button turns the carved board (it did nothing there)
    h.state_mut().test_push("mode:Simulate");
    h.run_steps(8);
    let b = nodes(&h).into_iter().find(|n| n.label == "3D" && n.role == accesskit::Role::Button).expect("the 3D button");
    assert!(click(&mut h, &b.id));
    h.run_steps(6);
    assert!(h.state_mut().test_view_3d() && !h.state_mut().test_design3d(), "Simulate shows the carved board in 3D");
}

/// inbox #236: typing a bit's speed into the Tool Library reworked the toolpaths on every key (12000 = five times on a
/// 3D model). The edit now goes into the project once typing pauses, and still in one piece.
#[test]
fn a_bit_edit_goes_in_once_typing_pauses() {
    let mut h = harness(true);
    h.state_mut().test_push("tools");
    h.run_steps(4);
    let rpm0 = h.state_mut().test_doc().tools[0].rpm;
    let field = nodes(&h).into_iter().find(|n| n.role == accesskit::Role::TextInput && n.value == rpm0.to_string()).expect("the RPM field");
    assert!(click(&mut h, &field.id));
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    for d in ["1", "2", "0", "0", "0"] {
        h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == field.id).expect("the field").type_text(d);
        h.run_steps(1);
        assert_eq!(h.state_mut().test_doc().tools[0].rpm, rpm0, "nothing goes in while typing");
    }
    h.run_steps(60); // a second of frames: the pause has passed
    assert_eq!(h.state_mut().test_doc().tools[0].rpm, 12000, "the typed speed went in after the pause");
}

/// inbox #246: a drawn circle shows a Diameter box under Properties; a typed size keeps it round. A rectangle has none.
#[test]
fn a_circle_takes_a_new_diameter_from_its_box_and_a_rectangle_has_no_such_box() {
    let start = |tool: &str| {
        let mut h = harness(false);
        assert!(draw_by_click(&mut h, tool, None), "{tool}: drawn by a click");
        if h.ctx.content_rect().width() < 760.0 {
            h.state_mut().test_push("panels"); // after drawing: on a phone the open panel covers the board
            h.run_steps(4);
        }
        h.state_mut().test_push("selectall");
        h.run_steps(4);
        h
    };
    let field = |h: &H| nodes(h).into_iter().find(|n| n.role == accesskit::Role::TextInput && n.label == "Diameter");
    assert!(field(&start("tool:rect")).is_none(), "a rectangle has no Diameter box");
    let mut h = start("tool:ellipse");
    let f = field(&h).expect("a circle shows the Diameter box");
    assert!(click(&mut h, &f.id));
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == f.id).expect("the box").type_text("5.127");
    h.key_press(egui::Key::Enter);
    h.run_steps(4);
    let doc = h.state_mut().test_doc();
    let b = gcarve_core::geom::bounds(&doc.shapes[0].c);
    assert!(((b.x1 - b.x0) - 5.127).abs() < 1e-6 && ((b.y1 - b.y0) - 5.127).abs() < 1e-6, "the circle is 5.127 across both ways: {b:?}");
    assert!(field(&h).is_some_and(|n| n.value.starts_with("5.127")), "and the box shows it");
    // the sender's follow-up: a value typed and then left without Enter (a phone keyboard's Done, Tab, a click
    // elsewhere) fell back to the old one. Leaving the box applies it; Esc gives it up.
    let width = |h: &mut H| {
        let b = gcarve_core::geom::bounds(&h.state_mut().test_doc().shapes[0].c);
        b.x1 - b.x0
    };
    for (text, leave, want) in [("6.25", egui::Key::Tab, 6.25), ("9", egui::Key::Escape, 6.25)] {
        let f = field(&h).expect("the Diameter box");
        assert!(click(&mut h, &f.id));
        h.run_steps(2);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == f.id).expect("the box").type_text(text);
        h.run_steps(1);
        h.key_press(leave);
        h.run_steps(4);
        assert!((width(&mut h) - want).abs() < 1e-6, "typed {text}, left with {leave:?}: the circle is {} across, not {want}", width(&mut h));
        if leave == egui::Key::Tab {
            assert!(field(&h).is_some_and(|n| n.value.starts_with("6.25")), "the box shows the new size, not {:?}", field(&h).map(|n| n.value));
        } // Esc also lets go of the circle, so the box is gone
    }
}

/// owner 2026-12-03: the side panel's tabs drag into another order, a click still picks a tab, and View › Reset
/// Layout puts the stock order back
#[test]
fn the_side_tabs_are_dragged_into_another_order_and_reset_layout_puts_them_back() {
    let mut h = harness(true);
    if h.ctx.content_rect().width() < 760.0 {
        h.state_mut().test_push("panels");
        h.run_steps(4);
    }
    let tabs = |h: &H| {
        let mut v: Vec<(String, egui::Rect)> = h.root().query_all(by()).filter_map(|n| n.accesskit_node().label().filter(|l| ["Properties", "Layers"].contains(&l.as_str()) || l.starts_with("Toolpaths")).map(|l| (l, n.rect()))).filter(|(_, r)| r.height() > 30.0).collect();
        v.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
        v
    };
    let order = |h: &H| tabs(h).into_iter().map(|(l, _)| l.chars().take(4).collect::<String>()).collect::<Vec<_>>();
    assert_eq!(order(&h), ["Prop", "Laye", "Tool"], "the stock order");
    // Properties, pressed and dragged past the middle of the last tab, let go
    let t = tabs(&h);
    let (from, to) = (t[0].1.center(), egui::pos2(t[2].1.right() - 4.0, t[2].1.center().y));
    h.event(egui::Event::PointerMoved(from));
    h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.run_steps(1);
    for k in 1..=6 {
        h.event(egui::Event::PointerMoved(from + (to - from) * (k as f32 / 6.0)));
        h.run_steps(1);
    }
    h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(4);
    assert_eq!(order(&h), ["Laye", "Tool", "Prop"], "Properties is the last tab now");
    // a plain click still picks a tab: the layer list shows
    let layers = tabs(&h)[0].1.center();
    h.event(egui::Event::PointerMoved(layers));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton { pos: layers, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.run_steps(2);
    }
    assert!(nodes(&h).iter().any(|n| n.label == "Reorder layer"), "the Layers page opened on a click");
    assert_eq!(order(&h), ["Laye", "Tool", "Prop"], "a click moves nothing");
    h.state_mut().test_push("resetlayout");
    h.run_steps(3);
    assert_eq!(order(&h), ["Prop", "Laye", "Tool"], "Reset Layout puts the tabs back");
}

/// the drawing tools of the rail are dragged into another order; a click still picks a tool; Reset Layout undoes it
#[test]
fn a_rail_tool_is_dragged_to_another_place_and_reset_layout_puts_it_back() {
    let mut h = harness(true);
    if h.ctx.content_rect().width() < 760.0 {
        return; // phone size: the rail is folded
    }
    let names = ["Select", "Nodes", "Rect"];
    let tools = |h: &H| {
        let mut v: Vec<(String, egui::Rect)> = h.root().query_all(by()).filter_map(|n| n.accesskit_node().label().filter(|l| names.contains(&l.as_str())).map(|l| (l, n.rect()))).filter(|(_, r)| r.left() < 60.0).collect();
        v.sort_by(|a, b| a.1.top().total_cmp(&b.1.top()));
        v
    };
    let order = |h: &H| tools(h).into_iter().map(|(l, _)| l).collect::<Vec<_>>();
    assert_eq!(order(&h), names, "the stock order");
    let t = tools(&h);
    let (from, to) = (t[0].1.center(), t[2].1.center());
    h.event(egui::Event::PointerMoved(from));
    h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.run_steps(1);
    for k in 1..=6 {
        h.event(egui::Event::PointerMoved(from + (to - from) * (k as f32 / 6.0)));
        h.run_steps(1);
    }
    h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(4);
    assert_eq!(order(&h), ["Nodes", "Rect", "Select"], "Select sits where Rectangle was");
    // a plain click still picks a tool and moves nothing
    let rect = tools(&h)[1].1.center();
    h.event(egui::Event::PointerMoved(rect));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton { pos: rect, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.run_steps(2);
    }
    assert_eq!(h.state().test_tool(), "tool:rect", "the click picked the Rect tool");
    assert_eq!(order(&h), ["Nodes", "Rect", "Select"]);
    h.state_mut().test_push("resetlayout");
    h.run_steps(3);
    assert_eq!(order(&h), names, "Reset Layout puts the tools back");
}

/// inbox #236: layers are put in order by dragging, and a right-click on one offers the rest
#[test]
fn a_layer_is_dragged_to_a_new_place_and_right_click_moves_it_back() {
    let mut h = harness(true);
    if h.ctx.content_rect().width() < 760.0 {
        h.state_mut().test_push("panels");
        h.run_steps(4);
    }
    let tab = nodes(&h).into_iter().find(|n| n.label == "Layers").expect("the Layers tab");
    assert!(click(&mut h, &tab.id));
    h.run_steps(4);
    let names = |h: &mut H| h.state_mut().test_doc().layers.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
    let was = names(&mut h);
    assert!(was.len() >= 3, "the showcase has layers: {was:?}");
    let grips: Vec<egui::Rect> = h.root().query_all(by()).filter(|n| n.accesskit_node().label().as_deref() == Some("Reorder layer")).map(|n| n.rect()).collect();
    assert_eq!(grips.len(), was.len(), "a grip per layer");
    // the first layer's grip, pressed, dragged below the last row, let go
    let (from, to) = (grips[0].center(), grips[grips.len() - 1].center() + egui::vec2(0.0, 12.0));
    h.event(egui::Event::PointerMoved(from));
    h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.run_steps(1);
    for k in 1..=4 {
        h.event(egui::Event::PointerMoved(from + (to - from) * (k as f32 / 4.0)));
        h.run_steps(1);
    }
    h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(4);
    let mut want = was.clone();
    let first = want.remove(0);
    want.push(first);
    assert_eq!(names(&mut h), want, "the dragged layer is last now");
    // right-click it where it landed › Move to Top
    let row = grips[grips.len() - 1].center() + egui::vec2(0.0, -12.0);
    h.event(egui::Event::PointerMoved(row));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton { pos: row, button: egui::PointerButton::Secondary, pressed, modifiers: egui::Modifiers::NONE });
        h.run_steps(2);
    }
    for item in ["Rename", "Duplicate Layer", "Move Up", "Show Only This Layer", "Lock the Other Layers", "Merge into the Layer Above", "Delete Layer and Its Vectors"] {
        assert!(nodes(&h).iter().any(|n| n.label == item), "the layer menu offers {item:?}");
    }
    let top = nodes(&h).into_iter().find(|n| n.label == "Move to Top").expect("Move to Top");
    assert!(click(&mut h, &top.id));
    h.run_steps(4);
    assert_eq!(names(&mut h), was, "and it is back on top");
    h.state_mut().test_push("undo");
    h.run_steps(3);
    assert_eq!(names(&mut h), want, "one Undo takes the menu move back");
}

/// Ticket #269: deleting the last toolpath of a folder kept the folder only while it had toolpaths; it stays now.
#[test]
fn a_folder_stays_when_its_last_toolpath_is_deleted() {
    let mut h = harness(true);
    if h.ctx.content_rect().width() < 760.0 {
        h.state_mut().test_push("panels");
        h.run_steps(4);
    }
    h.state_mut().test_op_folder(0, "Roughing 269");
    h.run_steps(3);
    // the side panel's tab (the one after Layers; the menu bar has a Toolpaths too)
    let all = nodes(&h);
    let layers = all.iter().position(|n| n.label == "Layers").expect("the Layers tab");
    let tab = all[layers..].iter().find(|n| n.label == "Toolpaths").expect("the Toolpaths tab").clone();
    assert!(click(&mut h, &tab.id));
    h.run_steps(4);
    let shown = |h: &H| nodes(h).iter().any(|n| n.label.contains("Roughing 269"));
    assert!(shown(&h), "the folder is listed");
    let ops = h.state_mut().test_doc().ops.len();
    h.state_mut().test_push("opdelete:0");
    h.run_steps(6);
    assert_eq!(h.state_mut().test_doc().ops.len(), ops - 1, "the toolpath went");
    assert!(shown(&h), "its folder is still listed");
}

/// Ticket #236 follow-up: the user's own steps on any model, saved to look at in the real app.
/// `GCARVE_MODEL_IN=part.stl GCARVE_MODEL_OUT=x.tlp cargo test -p gcarve-app a_model_job_for_a_look -- --ignored`
#[test]
#[ignore]
fn a_model_job_for_a_look() {
    let (Ok(src), Ok(out)) = (std::env::var("GCARVE_MODEL_IN"), std::env::var("GCARVE_MODEL_OUT")) else { return };
    let mut h = harness(false);
    h.state_mut().test_open(&src, &std::fs::read(&src).unwrap());
    h.run_steps(6);
    // GCARVE_MODEL_FLAT=1: lay it flat first; a board thick enough for it either way
    if std::env::var("GCARVE_MODEL_FLAT").is_ok() {
        let b = nodes(&h).into_iter().find(|n| n.role == accesskit::Role::Button && n.label == "Lay flat on its biggest face").expect("Lay flat");
        assert!(click(&mut h, &b.id));
        h.run_steps(6);
    }
    let deep = h.state_mut().test_doc().reliefs[0].depth;
    if deep > h.state_mut().test_doc().material.t {
        h.state_mut().test_board_thickness((deep * 8.0).ceil() / 8.0);
        h.run_steps(4);
    }
    let close = nodes(&h).into_iter().find(|n| n.label == "Close" && n.role == accesskit::Role::Button).expect("3D Models is open");
    assert!(click(&mut h, &close.id));
    h.run_steps(4);
    h.state_mut().test_push("kind:7");
    h.run_steps(4);
    let ok = nodes(&h).into_iter().find(|n| n.role == accesskit::Role::Button && n.label == "OK").expect("OK");
    assert!(click(&mut h, &ok.id));
    h.run_steps(10);
    h.state_mut().test_cut_out();
    h.run_steps(6);
    let doc = h.state_mut().test_doc();
    let r = &doc.reliefs[0];
    eprintln!("model {} x {} x {} in at {}, {}; board {} x {} x {}", r.w, r.h, r.depth, r.x, r.y, doc.material.w, doc.material.h, doc.material.t);
    for o in &doc.ops {
        eprintln!("op {:?} {} depth {} tabs {} x{} shapes {}", o.kind, o.name, o.depth, o.tabs, o.tab_count, o.shape_ids.len());
    }
    std::fs::write(out, gcarve_core::project::save_project(&doc)).unwrap();
    // the carved board against the model: how far below it anything cuts, how much is left standing on it
    let g = gcarve_core::pipeline::regenerate(&doc);
    eprintln!("warnings: {:?}", g.warnings);
    let eff: Vec<_> = (0..doc.tools.len()).map(|i| gcarve_core::pipeline::tool_for_cut(&doc, i)).collect();
    let sp: Vec<_> = doc.ops.iter().zip(&g.paths).flat_map(|(op, ps)| ps.iter().map(move |tp| (tp, if tp.tool >= 0 { tp.tool } else { op.tool } as usize))).map(|(tp, ti)| (tp, &eff[ti])).collect();
    let hf = gcarve_core::sim::simulate(&sp, &doc.material, 1_500_000);
    let (mut gouge, mut left, mut n) = (0.0_f64, 0.0_f64, 0);
    let mut y = r.y + 0.2;
    while y < r.y + r.h - 0.2 {
        let mut x = r.x + 0.2;
        while x < r.x + r.w - 0.2 {
            let (want, got) = (-r.surface_at(x, y), hf.sample(x, y) as f64);
            (gouge, left, n) = (gouge.max(got - want), left.max(want - got), n + 1);
            x += 0.02;
        }
        y += 0.02;
    }
    eprintln!("simulated: {n} points on the model, cut too deep by at most {gouge:.4} in, left standing at most {left:.4} in, {} toolpaths, {:.0} min", sp.len(), g.minutes.iter().sum::<f64>());
}

/// Ticket #236 follow-up, steps 2 and 3 on any model through the 3D Models dialog: the unit choice, a typed width
/// with Keep proportions, True size, and Lay flat. Prints what the model is after each.
/// `GCARVE_MODEL_IN=part.stl cargo test -p gcarve-app a_real_model_through_the_3d_models_dialog -- --ignored --nocapture`
#[test]
#[ignore]
fn a_real_model_through_the_3d_models_dialog() {
    let Ok(src) = std::env::var("GCARVE_MODEL_IN") else { return };
    let mut h = harness(false);
    h.state_mut().test_open(&src, &std::fs::read(&src).unwrap());
    h.run_steps(6);
    let size = |h: &mut H| { let r = h.state_mut().test_doc().reliefs[0].clone(); (r.w, r.h, r.depth, r.unit) };
    let say = |what: &str, s: (f64, f64, f64, f64)| eprintln!("{what}: {:.3} x {:.3} x {:.3} in (unit {:.5})", s.0, s.1, s.2, s.3);
    let first = size(&mut h);
    say("imported", first);
    let pick = |h: &mut H, from: &str, to: &str| {
        let c = nodes(h).into_iter().find(|n| n.role == accesskit::Role::ComboBox && n.value == from).unwrap_or_else(|| panic!("no {from:?} drop-down"));
        let choice = |h: &H| nodes(h).into_iter().find(|n| n.id != c.id && n.role != accesskit::Role::ComboBox && n.label == to);
        // the list opens on a click; a second click when the first only closed the list of the choice before
        for _ in 0..2 {
            if choice(h).is_none() {
                assert!(click(h, &c.id));
                h.run_steps(4);
            }
        }
        let o = choice(h).unwrap_or_else(|| panic!("no {to:?} choice"));
        h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == o.id).expect("the choice").click_accesskit();
        h.run_steps(4);
    };
    pick(&mut h, "Millimetres", "Inches");
    let inch = size(&mut h);
    say("read as inches", inch);
    assert!((inch.0 / first.0 - 25.4).abs() < 1e-6 && (inch.2 / first.2 - 25.4).abs() < 1e-6, "all three sizes 25.4 times bigger");
    pick(&mut h, "Inches", "Millimetres");
    let back = size(&mut h);
    say("read as mm again", back);
    assert!((back.0 - first.0).abs() < 1e-9 && (back.2 - first.2).abs() < 1e-9);
    // half the width typed, Tab: height and depth halve too
    let want = format!("{:.3}", first.0);
    let f = nodes(&h).into_iter().find(|n| n.value == want).unwrap_or_else(|| panic!("no width box showing {want}"));
    assert!(click(&mut h, &f.id));
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.root().query_all(by()).find(|n| format!("{:?}", n.accesskit_node().id()) == f.id).expect("the box").type_text(&format!("{:.4}", first.0 / 2.0));
    h.key_press(egui::Key::Tab);
    h.run_steps(6);
    let half = size(&mut h);
    say("width halved", half);
    assert!((half.1 / first.1 - 0.5).abs() < 1e-3 && (half.2 / first.2 - 0.5).abs() < 1e-3, "height and depth follow the width");
    let press = |h: &mut H, label: &str| {
        let b = nodes(h).into_iter().find(|n| n.role == accesskit::Role::Button && n.label == label).unwrap_or_else(|| panic!("no {label:?} button"));
        assert!(click(h, &b.id));
        h.run_steps(6);
    };
    press(&mut h, "True size");
    let t = size(&mut h);
    say("True size", t);
    assert!((t.0 - first.0).abs() < 1e-9 && (t.2 - first.2).abs() < 1e-9);
    press(&mut h, "Lay flat on its biggest face");
    let flat = size(&mut h);
    say("laid flat", flat);
    let (mut a, mut b) = ([first.0, first.1, first.2], [flat.0, flat.1, flat.2]);
    a.sort_by(f64::total_cmp);
    b.sort_by(f64::total_cmp);
    assert!(a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 0.02), "the same three sizes, another one down: {a:?} {b:?}");
    assert!(flat.2 <= flat.0.min(flat.1) + 1e-6, "flat: the depth is its smallest size");
}

/// Ticket #236 follow-up, the tabs step on any model with real pointer events: lay it flat, click it, "Cut it out
/// with tabs", then drag a tab, add one on the outline and take one away, OK.
/// `GCARVE_MODEL_IN=part.stl cargo test -p gcarve-app tabs_on_a_real_model -- --ignored --nocapture`
#[test]
#[ignore]
fn tabs_on_a_real_model_are_dragged_added_and_removed() {
    let Ok(src) = std::env::var("GCARVE_MODEL_IN") else { return };
    let mut h = harness(false);
    h.state_mut().test_open(&src, &std::fs::read(&src).unwrap());
    h.run_steps(6);
    let press = |h: &mut H, label: &str| {
        let b = nodes(h).into_iter().find(|n| n.role == accesskit::Role::Button && (n.label == label || n.label.starts_with(label))).unwrap_or_else(|| panic!("no {label:?} button"));
        assert!(click(h, &b.id));
        h.run_steps(6);
    };
    press(&mut h, "Lay flat on its biggest face");
    let deep = h.state_mut().test_doc().reliefs[0].depth;
    h.state_mut().test_board_thickness((deep * 8.0).ceil() / 8.0);
    h.run_steps(4);
    press(&mut h, "Close");
    let r = h.state_mut().test_doc().reliefs[0].clone();
    let mouse = |h: &mut H, x: f64, y: f64, pressed: Option<bool>| {
        let at = h.state_mut().test_to_screen(x, y).expect("on screen");
        h.event(egui::Event::PointerMoved(at));
        if let Some(pressed) = pressed {
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        }
        h.run_steps(2);
    };
    let tap = |h: &mut H, x: f64, y: f64| {
        mouse(h, x, y, Some(true));
        mouse(h, x, y, Some(false));
        h.run_steps(4);
    };
    // the middle of its top face (the box's middle may be the open notch of this part: any point of the box picks it)
    tap(&mut h, r.x + r.w / 2.0, r.y + r.h * 0.8);
    assert!(h.state_mut().test_relief_pick() > 0, "the click picked the model");
    press(&mut h, "Cut it out with tabs");
    let (placed, auto) = h.state_mut().test_tab_marks();
    eprintln!("after the cut-out: form open {}, {} placed, {} evenly spaced at {:?}", h.state_mut().test_op_open(), placed.len(), auto.len(), auto.iter().map(|p| format!("{:.2},{:.2}", p[0] - r.x, p[1] - r.y)).collect::<Vec<_>>());
    assert!(h.state_mut().test_op_open() && auto.len() == 4, "the form shows the 4 tabs");
    // drag the first tab 0.6 in along X: it stays on the outline
    let a = auto[0];
    mouse(&mut h, a[0], a[1], Some(true));
    for k in 1..=6 {
        mouse(&mut h, a[0] + 0.1 * k as f64, a[1], None);
    }
    mouse(&mut h, a[0] + 0.6, a[1], Some(false));
    h.run_steps(4);
    let (placed, _) = h.state_mut().test_tab_marks();
    eprintln!("after dragging one: {} tabs at {:?}", placed.len(), placed.iter().map(|p| format!("{:.2},{:.2}", p[0] - r.x, p[1] - r.y)).collect::<Vec<_>>());
    assert!(placed.len() == 4 && !placed.iter().any(|p| (p[0] - a[0]).hypot(p[1] - a[1]) < 0.05), "the dragged tab moved, the part's four are now placed by hand");
    let doc = h.state_mut().test_doc();
    let outline = doc.find(doc.ops.last().unwrap().shape_ids[0]).unwrap().c.clone();
    let on_line = |p: &[f64; 2]| gcarve_core::geom::nearest(&outline, gcarve_core::geom::pt(p[0], p[1])).d;
    assert!(placed.iter().all(|p| on_line(p) < 0.01), "every tab sits on the outline");
    // add one where no tab is near, then take it away again
    let far = outline.nodes.iter().map(|n| n.p).max_by(|x, y| {
        let d = |p: &gcarve_core::geom::Pt| placed.iter().map(|m| (m[0] - p.x).hypot(m[1] - p.y)).fold(f64::MAX, f64::min);
        d(x).total_cmp(&d(y))
    }).unwrap();
    tap(&mut h, far.x, far.y);
    assert_eq!(h.state_mut().test_tab_marks().0.len(), 5, "a click on the outline added a tab");
    tap(&mut h, far.x, far.y);
    assert_eq!(h.state_mut().test_tab_marks().0.len(), 4, "a click on that tab took it away");
    tap(&mut h, far.x, far.y);
    press(&mut h, "OK");
    let doc = h.state_mut().test_doc();
    let cut = doc.ops.last().unwrap();
    eprintln!("kept by the toolpath: {} tabs, {} x {} in, depth {}", cut.tab_points.len(), cut.tab_width, cut.tab_height, cut.depth);
    assert_eq!(cut.tab_points.len(), 5);
    // and they are in the cut: the cut-out's path rises over each tab
    let g = gcarve_core::pipeline::regenerate(&doc);
    let tp = g.paths.last().unwrap();
    let floor = -cut.depth;
    let over: usize = cut.tab_points.iter().filter(|p| {
        let (mut x, mut y, mut z) = (0.0, 0.0, 0.0);
        tp.iter().flat_map(|t| &t.moves).any(|m| {
            (x, y, z) = (m.x.unwrap_or(x), m.y.unwrap_or(y), m.z.unwrap_or(z));
            (x - p[0]).hypot(y - p[1]) < 0.4 && z > floor + 0.05 && z < 0.0
        })
    }).count();
    eprintln!("tabs left standing in the G-code path: {over} of {}", cut.tab_points.len());
    assert_eq!(over, cut.tab_points.len(), "the cut lifts over every tab");
}

/// inbox #285: with a vector picked, the Properties panel keeps its width while the pointer moves, also when it
/// was dragged narrower than what Properties shows for a selection (the panel grew until it covered the drawing)
#[test]
fn the_properties_panel_keeps_its_width_while_the_pointer_moves() {
    let svg = "<svg width=\"400\" height=\"400\"><circle cx=\"200\" cy=\"200\" r=\"100\"/></svg>";
    for narrow in [false, true] {
        let mut h = harness(false);
        h.state_mut().test_open("a.svg", svg.as_bytes());
        h.run_steps(3);
        if narrow {
            let x = h.state_mut().test_canvas_rect().right();
            h.drag_at(egui::pos2(x + 1.0, 500.0));
            h.run_steps(2);
            h.hover_at(egui::pos2(x + 200.0, 500.0));
            h.run_steps(2);
            h.drop_at(egui::pos2(x + 200.0, 500.0));
            h.run_steps(4);
        }
        let empty = h.state_mut().test_canvas_rect().width();
        h.state_mut().test_push("selectall");
        h.run_steps(6);
        assert!(nodes(&h).iter().any(|n| n.label == "Diameter"), "the circle is picked");
        for i in 0..60 {
            h.hover_at(egui::pos2(200.0 + (i % 7) as f32 * 9.0, 200.0 + (i % 5) as f32 * 7.0));
            h.run_steps(1);
        }
        let picked = h.state_mut().test_canvas_rect().width();
        assert!((empty - picked).abs() < 0.5, "narrow {narrow}: the drawing area went from {empty} to {picked} px wide");
        assert!(!narrow || empty > 1100.0, "the panel can be dragged narrow: {empty}");
    }
}

/// GWorkshop app standard, top bar: the mode bar carries the shared account button (signed out: "Sign in", which opens
/// the account box) and, while a newer release is out, the shared "Update GCarve" button
#[test]
fn the_mode_bar_has_the_account_button_and_the_update_button_when_one_is_out() {
    let id = |h: &H, label: &str| nodes(h).into_iter().find(|n| n.role == accesskit::Role::Button && n.label == label).map(|n| n.id);
    let mut h = harness(false);
    h.run_steps(3);
    let sign_in = id(&h, "Sign in").expect("signed out, the bar says Sign in");
    assert!(id(&h, "Update GCarve").is_none(), "no update, no button");
    assert!(click(&mut h, &sign_in));
    h.run_steps(4);
    assert!(nodes(&h).iter().any(|n| n.label == "Sign in with your browser"), "the account box opened");
    gcarve_ui::help::pretend_newest("99.0.0", "https://example.com/");
    h.run_steps(2);
    let there = id(&h, "Update GCarve").is_some();
    gcarve_ui::help::pretend_newest("0.0.0", "");
    assert!(there, "a newer release shows the update button");
}

/// Edit › Change Keyboard Shortcuts…: a tool gets a new key (the old one stops working), a key in use is refused until
/// "Use it here instead", and Reset all to defaults gives every key back
#[test]
fn a_shortcut_is_changed_taken_over_and_reset_all_gives_the_defaults_back() {
    let mut h = harness(true);
    let tap = |h: &mut H, key: egui::Key| {
        for pressed in [true, false] {
            h.event(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE });
            h.run_steps(2);
        }
    };
    let open = |h: &mut H| {
        h.state_mut().test_push("keymap");
        h.run_steps(4);
    };
    let shut = |h: &mut H| {
        h.get_all_by_label("Close").last().unwrap().click(); // the footer button (the first is the corner cross)
        h.run_steps(3);
        assert!(h.query_by_label("Reset all to defaults").is_none(), "the page closed");
    };
    // the Ellipse tool (E) and the Nodes tool (N): keys no other test presses
    tap(&mut h, egui::Key::E);
    assert_eq!(h.state().test_tool(), "tool:ellipse", "the stock key");
    open(&mut h);
    h.get_by_label("Ellipse: E").click();
    h.run_steps(2);
    tap(&mut h, egui::Key::F9);
    assert!(h.query_by_label("Ellipse: F9").is_some(), "the row shows the new key");
    assert_eq!(h.state().test_tool(), "tool:ellipse", "nothing ran while the page waited for the key");
    // F9 is taken now: the Nodes tool is refused until it is taken over
    h.get_by_label("Nodes: N").click();
    h.run_steps(2);
    tap(&mut h, egui::Key::F9);
    assert!(h.query_by_label("Nodes: N").is_some(), "refused: Nodes keeps its key");
    h.get_by_label("Use it here instead").click();
    h.run_steps(3);
    assert!(h.query_by_label("Nodes: F9").is_some() && h.query_by_label("Ellipse: None").is_some(), "taken over: Ellipse has no key");
    shut(&mut h);
    tap(&mut h, egui::Key::V);
    tap(&mut h, egui::Key::E);
    assert_eq!(h.state().test_tool(), "tool:select", "the old key does nothing");
    tap(&mut h, egui::Key::F9);
    assert_eq!(h.state().test_tool(), "tool:nodes", "the new key picks the tool");
    open(&mut h);
    h.get_by_label("Reset all to defaults").click();
    h.run_steps(3);
    assert!(h.query_by_label("Ellipse: E").is_some() && h.query_by_label("Nodes: N").is_some(), "the defaults are back");
    shut(&mut h);
    tap(&mut h, egui::Key::E);
    assert_eq!(h.state().test_tool(), "tool:ellipse");
}
