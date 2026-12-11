//! Keyboard shortcuts the user can change (app standard §9), shared by GCarve, GBurn and GSketch.
//!
//! The app hands over its commands once (`set_commands`: id, name, menu group, default key written Mac-style, "⇧⌘Z",
//! "L", "Space") and each frame runs the ids `pressed` returns. Menus and tooltips ask `shown` / `current` for the key
//! to print; every string that goes through `theme::keys` has changed keys swapped in by `remap`. Only the keys that
//! differ from the defaults are stored (store `keys.json`, by command id; "" = no key), so a broken or unknown entry
//! is just the default again. `Page` is the Settings page: search, click a row and press the new keys, Clear, Reset
//! per row, Reset all, and a slot for the app's own Mouse rows.
use crate::{i18n, store, theme, widgets};
use eframe::egui::{self, Key, RichText, Ui};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// One command that has, or could have, a key.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cmd {
    /// what the app runs; never shown, never translated (it is what the stored keys hang on)
    pub id: String,
    pub name: String,
    /// the menu it sits in, for the page's headings
    pub group: String,
    /// Mac-style ("⇧⌘Z", "V"); "" = none
    pub default: String,
    /// also runs while a text field has the keyboard or a dialog is up (Save, Open…); plain editing keys never should
    pub global: bool,
}

/// A parsed key: ⌃ (the Mac's Control key), ⌥, ⇧, ⌘ (Ctrl on a PC) and the key itself.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Combo {
    ctrl: bool,
    alt: bool,
    shift: bool,
    cmd: bool,
    key: Key,
}

const GLYPHS: [char; 4] = ['⌃', '⌥', '⇧', '⌘'];

fn key_text(k: Key) -> &'static str {
    match k {
        Key::Comma => ",",
        Key::Period => ".",
        Key::Plus => "+",
        Key::Minus => "−",
        Key::Equals => "=",
        Key::Slash => "/",
        Key::Backslash => "\\",
        Key::Semicolon => ";",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::Backtick => "`",
        Key::Quote => "'",
        k => k.name(),
    }
}

fn parse(s: &str) -> Option<Combo> {
    let rest = s.trim().trim_start_matches(GLYPHS);
    let mods = &s.trim()[..s.trim().len() - rest.len()];
    Some(Combo { ctrl: mods.contains('⌃'), alt: mods.contains('⌥'), shift: mods.contains('⇧'), cmd: mods.contains('⌘'), key: Key::from_name(rest)? })
}

fn text(c: Combo) -> String {
    let mut s = String::new();
    for (on, g) in [(c.ctrl, '⌃'), (c.alt, '⌥'), (c.shift, '⇧'), (c.cmd, '⌘')] {
        if on {
            s.push(g);
        }
    }
    s + key_text(c.key)
}

/// The one spelling of a key ("⌘⇧z" and "⇧⌘Z" are the same); "" for none or nonsense.
pub fn norm(s: &str) -> String {
    parse(s).map(text).unwrap_or_default()
}

/// + and = are one key on most keyboards, and + needs Shift there: either key, Shift not counted.
fn plus(k: Key) -> bool {
    matches!(k, Key::Plus | Key::Equals)
}

fn hit(p: Combo, key: Key, m: egui::Modifiers) -> bool {
    let mac = cfg!(target_os = "macos");
    (p.key == key || plus(p.key) && plus(key))
        && m.command == p.cmd
        && m.alt == p.alt
        && (plus(p.key) || m.shift == p.shift)
        && if mac { m.ctrl == p.ctrl } else { !p.ctrl }
}

#[derive(Default)]
struct State {
    cmds: Vec<Cmd>,
    /// id → key ("" = cleared); only what differs from the default
    user: HashMap<String, String>,
    /// keys the app keeps for itself (GSketch: digits for its Measurements box; GCarve: Space pans)
    refused: Vec<String>,
    loaded: bool,
    /// (key, index into cmds) of every command with a key, rebuilt after a change
    bound: Option<Vec<(Combo, usize)>>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// frame number of the last frame the page was waiting for a key: nothing is run meanwhile
static CAPTURE: AtomicU64 = AtomicU64::new(u64::MAX);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let st = g.get_or_insert_with(State::default);
    if !st.loaded {
        st.loaded = true;
        if let Some(j) = Some(()).filter(|()| !cfg!(test)).and_then(|()| store::load("keys.json")).and_then(|t| serde_json::from_str::<HashMap<String, String>>(&t).ok()) {
            st.user = j.into_iter().filter(|(_, k)| k.is_empty() || parse(k).is_some()).map(|(id, k)| (id, norm(&k))).collect();
        }
    }
    f(st)
}

impl State {
    fn key_of(&self, c: &Cmd) -> String {
        self.user.get(&c.id).cloned().unwrap_or_else(|| norm(&c.default))
    }
    fn bound(&mut self) -> &Vec<(Combo, usize)> {
        if self.bound.is_none() {
            self.bound = Some(self.cmds.iter().enumerate().filter_map(|(i, c)| Some((parse(&self.key_of(c))?, i))).collect());
        }
        self.bound.as_ref().unwrap()
    }
    /// keep `key` for `id` (None = back to the default) and write the file
    fn set(&mut self, id: &str, key: Option<&str>) {
        let default = self.cmds.iter().find(|c| c.id == id).map(|c| norm(&c.default));
        match key.map(norm_or_empty) {
            Some(k) if Some(&k) != default.as_ref() => {
                self.user.insert(id.to_string(), k);
            }
            _ => {
                self.user.remove(id);
            }
        }
        self.bound = None;
        keep(&self.user);
    }
    /// the command that has `key` now, other than `but`
    fn holder(&self, key: &str, but: &str) -> Option<&Cmd> {
        let k = parse(key)?;
        self.cmds.iter().find(|c| c.id != but && parse(&self.key_of(c)).is_some_and(|o| o == k || plus(o.key) && plus(k.key) && (o.cmd, o.alt, o.ctrl) == (k.cmd, k.alt, k.ctrl)))
    }
}

/// the changed keys → store `keys.json` (not from this crate's own tests: they share the real store)
fn keep(user: &HashMap<String, String>) {
    if !cfg!(test) {
        store::save("keys.json", &serde_json::to_string(user).unwrap_or_default());
    }
}

fn norm_or_empty(k: &str) -> String {
    norm(k)
}

/// The app's commands, in menu order. Call at start, and again when the wording changes (another language).
/// A second command with an id already seen is dropped.
pub fn set_commands(cmds: Vec<Cmd>) {
    with(|st| {
        let mut seen = std::collections::HashSet::new();
        st.cmds = cmds.into_iter().filter(|c| seen.insert(c.id.clone())).collect();
        st.bound = None;
    });
}

pub fn has_commands() -> bool {
    with(|st| !st.cmds.is_empty())
}

/// Keys of the app's own that can't be given to a command (Mac-style, like the defaults).
pub fn set_refused(keys: &[&str]) {
    with(|st| st.refused = keys.iter().map(|k| norm(k)).collect());
}

/// The command's key now, Mac-style ("" = none); None for an id that was never handed over.
pub fn current(id: &str) -> Option<String> {
    with(|st| st.cmds.iter().find(|c| c.id == id).map(|c| st.key_of(c)))
}

/// For menus and tooltips: the command's key now, or `fallback` (what the code has always printed) for an unknown id.
pub fn shown(id: &str, fallback: &str) -> String {
    current(id).unwrap_or_else(|| fallback.to_string())
}

/// Give a command a key ("" = none), or None for its default. Apps use it to bring over keys they stored before.
pub fn set(id: &str, key: Option<&str>) {
    with(|st| st.set(id, key));
}

pub fn reset_all() {
    with(|st| {
        st.user.clear();
        st.bound = None;
        keep(&st.user);
    });
}

/// Does some command have this key right now? (An app's fixed key, like F = fit, steps aside when it is given away.)
pub fn taken(key: &str) -> bool {
    with(|st| st.holder(key, "").is_some())
}

/// The ids of the commands whose keys were pressed this frame; their key events are taken out of the input.
/// While a text field has the keyboard or a dialog is up only `global` commands run; none while the page waits for a key.
pub fn pressed(ctx: &egui::Context) -> Vec<String> {
    let frame = ctx.cumulative_frame_nr();
    if CAPTURE.load(Ordering::Relaxed).wrapping_add(1) >= frame && CAPTURE.load(Ordering::Relaxed) <= frame {
        return Vec::new();
    }
    let busy = ctx.egui_wants_keyboard_input() || ctx.memory(|m| m.top_modal_layer().is_some());
    with(|st| {
        st.bound();
        let (bound, cmds) = (st.bound.as_ref().unwrap(), &st.cmds);
        let mut out = Vec::new();
        ctx.input_mut(|i| {
            i.events.retain(|e| {
                let egui::Event::Key { key, pressed: true, repeat, modifiers, .. } = e else { return true };
                let Some((_, at)) = bound.iter().find(|(c, at)| hit(*c, *key, *modifiers) && (!busy || cmds[*at].global)) else { return true };
                if !repeat && !out.contains(&cmds[*at].id) {
                    out.push(cmds[*at].id.clone());
                }
                false
            })
        });
        out
    })
}

/// Text that names keys Mac-style ("Undo (⌘Z)"): every default key the user changed is swapped for the new one
/// (a cleared one goes, with its empty brackets). Only keys with a modifier are looked for: a bare "V" could be a word.
pub fn remap(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains(GLYPHS) {
        return s.into();
    }
    let table: Vec<(String, String)> = with(|st| {
        if st.user.is_empty() {
            return Vec::new();
        }
        st.cmds.iter().filter(|c| st.user.contains_key(&c.id) && c.default.contains(GLYPHS)).map(|c| (norm(&c.default), st.key_of(c))).collect()
    });
    if table.is_empty() {
        return s.into();
    }
    let mut out = String::with_capacity(s.len() + 8);
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if !GLYPHS.contains(&ch) {
            out.push(ch);
            continue;
        }
        let mut tok = String::from(ch);
        while let Some(m) = chars.next_if(|m| GLYPHS.contains(m)) {
            tok.push(m);
        }
        while let Some(k) = chars.next_if(|k| !k.is_whitespace() && !matches!(k, ')' | ';' | ':' | '!' | '?') && !GLYPHS.contains(k)) {
            tok.push(k);
        }
        // a sentence's full stop or comma is not the key ("press ⌘K."), a lone "." or "," is
        let cut = if tok.chars().filter(|c| !GLYPHS.contains(c)).count() > 1 { tok.trim_end_matches(['.', ',']).len() } else { tok.len() };
        let (key, tail) = tok.split_at(cut);
        match table.iter().find(|(d, _)| *d == norm(key) && !d.is_empty()) {
            Some((_, now)) => out.push_str(now),
            None => out.push_str(key),
        }
        out.push_str(tail);
    }
    out.replace(" ()", "").replace("()", "").into()
}

/// Keys nobody may take: the system's, the ones text fields and the drawing always use.
fn kept(c: Combo) -> bool {
    let plain = !(c.cmd || c.alt || c.ctrl);
    let web = cfg!(target_arch = "wasm32");
    (plain && matches!(c.key, Key::Enter | Key::Tab | Key::Backspace | Key::Delete | Key::Escape | Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown))
        || (c.cmd && !c.alt && !c.shift && matches!(c.key, Key::C | Key::X | Key::V | Key::Q))
        || (c.alt && !c.cmd && c.key == Key::F4)
        || (web && c.cmd && !c.alt && !c.shift && matches!(c.key, Key::T | Key::W | Key::N))
}

/// The "Keyboard shortcuts" page of an app's Settings.
#[derive(Default)]
pub struct Page {
    search: String,
    /// the command waiting for its new key
    capture: Option<String>,
    /// (command, key, the command that has it): asked "Use it here instead"
    clash: Option<(String, String, String)>,
    /// a key that can't be chosen, said once
    refused: Option<String>,
}

impl Page {
    /// `mouse` draws the app's own mouse and wheel choices under the list ("Mouse" heading); pass `|_| {}` for none.
    pub fn ui(&mut self, ui: &mut Ui, mouse: impl FnOnce(&mut Ui)) {
        let ctx = ui.ctx().clone();
        if let Some(id) = self.capture.clone() {
            CAPTURE.store(ctx.cumulative_frame_nr(), Ordering::Relaxed);
            let mut got = None;
            ctx.input_mut(|i| {
                i.events.retain(|e| match e {
                    egui::Event::Key { key, pressed: true, modifiers: m, .. } => {
                        let mac = cfg!(target_os = "macos");
                        got.get_or_insert(Combo { ctrl: mac && m.ctrl, alt: m.alt, shift: m.shift, cmd: m.command, key: *key });
                        false
                    }
                    egui::Event::Text(_) => false,
                    _ => true,
                })
            });
            if let Some(c) = got {
                self.capture = None;
                let key = text(c);
                if c.key == Key::Escape && !(c.cmd || c.alt || c.ctrl || c.shift) {
                } else if kept(c) || with(|st| st.refused.contains(&key)) {
                    self.refused = Some(key);
                } else if let Some(other) = with(|st| st.holder(&key, &id).map(|c| c.id.clone())) {
                    self.clash = Some((id, key, other));
                } else {
                    set(&id, Some(&key));
                }
            }
        }
        let (cmds, user): (Vec<(Cmd, String)>, bool) = with(|st| (st.cmds.iter().map(|c| (c.clone(), st.key_of(c))).collect(), !st.user.is_empty()));
        ui.horizontal(|ui| {
            ui.add(widgets::field(&mut self.search).hint_text(i18n::t("Search")).desired_width(220.0));
            if ui.add_enabled(user, widgets::Button::new(i18n::t("Reset all to defaults"))).clicked() {
                reset_all();
                self.clash = None;
            }
        });
        ui.label(RichText::new(i18n::t("Click a shortcut, then press the new keys. Esc cancels.")).size(11.0).color(theme::text_dim()));
        if let Some(key) = &self.refused {
            ui.label(RichText::new(i18n::tf("{key} is kept by the system or by typing and can't be chosen.", &[("key", &theme::keys_plain(key))])).color(theme::warning()));
        }
        if let Some((id, key, other)) = self.clash.clone() {
            let name = cmds.iter().find(|(c, _)| c.id == other).map(|(c, _)| c.name.clone()).unwrap_or_default();
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(i18n::tf("{key} is used by “{name}”.", &[("key", &theme::keys_plain(&key)), ("name", &name)])).color(theme::warning()));
                if ui.button(i18n::t("Use it here instead")).clicked() {
                    set(&other, Some(""));
                    set(&id, Some(&key));
                    self.clash = None;
                }
                if ui.button(i18n::t("Cancel")).clicked() {
                    self.clash = None;
                }
            });
        }
        let find = self.search.trim().to_lowercase();
        let h = widgets::list_height(ui, 150.0).clamp(160.0, 420.0);
        egui::ScrollArea::vertical().max_height(h).auto_shrink([false, false]).show(ui, |ui| {
            let mut group = String::new();
            for (c, key) in &cmds {
                let pc = theme::keys_plain(key).into_owned();
                if !find.is_empty() && ![&c.name, &c.group, &pc, key].iter().any(|t| t.to_lowercase().contains(&find)) {
                    continue;
                }
                if c.group != group {
                    group = c.group.clone();
                    ui.add_space(6.0);
                    ui.label(RichText::new(&group).font(widgets::bold(theme::FONT_SIZE)).color(theme::text_dim()));
                }
                let changed = norm(&c.default) != *key;
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(egui::vec2(250.0, 22.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.set_min_width(250.0);
                        ui.add(egui::Label::new(&c.name).truncate());
                    });
                    let waiting = self.capture.as_deref() == Some(c.id.as_str());
                    let label = if waiting { i18n::t("Press the new keys…").to_string() } else if key.is_empty() { i18n::t("None").to_string() } else { pc.clone() };
                    let b = ui.add(widgets::Button::new(label).primary(waiting).min_width(150.0));
                    b.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{}: {}", c.name, if key.is_empty() { "None" } else { &pc })));
                    if b.clicked() {
                        self.capture = if waiting { None } else { Some(c.id.clone()) };
                        (self.clash, self.refused) = (None, None);
                    }
                    if ui.add_enabled(!key.is_empty(), widgets::Button::new(i18n::t("Clear")).flat()).clicked() {
                        set(&c.id, Some(""));
                    }
                    if changed && ui.add(widgets::Button::new(i18n::t("Reset")).flat()).on_hover_text(theme::keys_plain(&norm(&c.default))).clicked() {
                        set(&c.id, None);
                    }
                });
            }
        });
        ui.add_space(6.0);
        ui.label(RichText::new(i18n::t("Mouse")).font(widgets::bold(theme::FONT_SIZE)).color(theme::text_dim()));
        mouse(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmds() -> Vec<Cmd> {
        let c = |id: &str, name: &str, key: &str, global| Cmd { id: id.into(), name: name.into(), group: "Edit".into(), default: key.into(), global };
        vec![c("save", "Save", "⌘S", true), c("saveas", "Save As", "⇧⌘S", true), c("undo", "Undo", "⌘Z", false), c("tool:select", "Select", "V", false), c("zoom:in", "Zoom In", "⌘+", true), c("fit", "Fit", "", false)]
    }

    fn press(ctx: &egui::Context, key: Key, modifiers: egui::Modifiers) -> Vec<String> {
        let mut out = Vec::new();
        let ev = |pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
        let raw = egui::RawInput { events: vec![ev(true), ev(false)], ..Default::default() }; // let go too: egui calls a second press of a held key a repeat
        ctx.run_ui(raw, |ui| out = pressed(ui.ctx())).textures_delta.clear();
        out
    }

    /// One test: the commands and keys are one shared table.
    #[test]
    fn keys_are_changed_swapped_cleared_and_reset_and_only_the_changes_are_kept() {
        use egui::Modifiers as M;
        set_commands(cmds());
        reset_all();
        let ctx = egui::Context::default();
        assert_eq!(norm("⌘⇧z"), "⇧⌘Z");
        assert_eq!(press(&ctx, Key::S, M::COMMAND), ["save"]);
        assert_eq!(press(&ctx, Key::S, M::COMMAND | M::SHIFT), ["saveas"], "Shift is not ignored");
        assert_eq!(press(&ctx, Key::V, M::NONE), ["tool:select"]);
        assert_eq!(press(&ctx, Key::Equals, M::COMMAND), ["zoom:in"], "+ and = are one key");
        assert!(press(&ctx, Key::V, M::ALT).is_empty());

        // a new key: the old one is free, menus and hints show the new one
        set("undo", Some("⌘Y"));
        assert!(press(&ctx, Key::Z, M::COMMAND).is_empty());
        assert_eq!(press(&ctx, Key::Y, M::COMMAND), ["undo"]);
        assert_eq!(current("undo").as_deref(), Some("⌘Y"));
        assert_eq!(remap("Undo (⌘Z); Save As (⇧⌘S)"), "Undo (⌘Y); Save As (⇧⌘S)");
        assert_eq!(shown("nothing", "⌘P"), "⌘P");
        assert!(taken("⌘Y") && !taken("⌘Z"));
        with(|st| {
            assert_eq!(st.holder("⌘Y", "save").map(|c| c.id.as_str()), Some("undo"), "a key in use names its command");
            assert_eq!(st.user.len(), 1, "only what differs is kept");
        });

        // cleared: no key, and the hint loses its brackets
        set("undo", Some(""));
        assert!(press(&ctx, Key::Y, M::COMMAND).is_empty());
        assert_eq!(remap("Undo (⌘Z)"), "Undo");
        // one back, then all back
        set("undo", None);
        set("save", Some("F5"));
        assert_eq!(press(&ctx, Key::Z, M::COMMAND), ["undo"]);
        assert_eq!(press(&ctx, Key::F5, M::NONE), ["save"]);
        reset_all();
        assert_eq!(press(&ctx, Key::S, M::COMMAND), ["save"]);
        assert!(with(|st| st.user.is_empty()));
        set("save", Some("⌘S"));
        assert!(with(|st| st.user.is_empty()), "the default itself is not stored");

        // kept keys
        for k in ["⌘C", "⌘Q", "⌥F4", "Enter", "Delete"] {
            assert!(kept(parse(k).unwrap()), "{k}");
        }
        assert!(!kept(parse("⇧⌘C").unwrap()) && !kept(parse("L").unwrap()));
    }
}
