//! GCarve's dark look: the tokens of the Qt app's style/Theme.qml, applied to egui's visuals, plus the few
//! controls egui cannot be styled into (Qt-style checkbox, switch, tab button, unit field).

use eframe::egui::{self, Color32, CornerRadius, FontId, Stroke, Visuals};

pub const fn c(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

// Photoshop-style neutral greys: panels a step lighter than the window, separators darker than both,
// one blue for the primary action; colour only where it carries meaning (modes, toolpath kinds, groups)
pub const BG: Color32 = c(0x2b2b2b); // window / bars
pub const PANEL: Color32 = c(0x323232); // panels, dialogs, popups
pub const FIELD: Color32 = c(0x1f1f1f); // inputs
pub const RAISED: Color32 = c(0x3d3d3d); // buttons
pub const RAISED_HOVER: Color32 = c(0x484848);
pub const RAISED_DOWN: Color32 = c(0x555555);
pub const ACTIVE: Color32 = c(0x4a4a4a); // selected tool / toggle tile
pub const BORDER: Color32 = c(0x1c1c1c);
pub const BORDER_STRONG: Color32 = c(0x4d4d4d);
pub const TEXT: Color32 = c(0xd9d9d9);
pub const TEXT_DIM: Color32 = c(0x9a9a9a);
pub const TEXT_DISABLED: Color32 = c(0x616161);
pub const ACCENT: Color32 = c(0x1473e6);
pub const ACCENT_HOVER: Color32 = c(0x2680eb);
pub const ACCENT_DOWN: Color32 = c(0x0d66d0);
pub const DANGER: Color32 = c(0xe0603c);
pub const WARNING: Color32 = c(0xf0a040);
pub const ORANGE: Color32 = c(0xff9a2e);
pub const CANVAS_BG: Color32 = c(0x262626); // default; the drawing area uses canvas_bg()
static CANVAS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x262626);
/// Background of the drawing / 3D area (Preferences › Background color)
pub fn canvas_bg() -> Color32 {
    c(CANVAS.load(std::sync::atomic::Ordering::Relaxed))
}
/// Draw what sits on the drawing / 3D area: inside, the colour functions answer for that background (a dark one in
/// the light look, or the other way round), so labels and flat buttons on it stay readable.
pub fn over_canvas<R>(f: impl FnOnce() -> R) -> R {
    let bg = canvas_bg();
    let was = LIGHT.swap(bg.r() as u16 + bg.g() as u16 + bg.b() as u16 > 380, std::sync::atomic::Ordering::Relaxed);
    let r = f();
    LIGHT.store(was, std::sync::atomic::Ordering::Relaxed);
    r
}
pub fn set_canvas_bg(rgb: u32) {
    CANVAS.store(rgb & 0xffffff, std::sync::atomic::Ordering::Relaxed);
}
pub const SEPARATOR: Color32 = c(0x1c1c1c);
pub const ROW_HOVER: Color32 = c(0x3e3e3e);
pub const MODE_DESIGN: Color32 = c(0x3d8ee6);
pub const MODE_TOOLPATHS: Color32 = c(0xff9a2e);
pub const MODE_SIMULATE: Color32 = c(0x3fbf7f);
// command families (Theme.groupColor)
pub const GROUP_ARRANGE: Color32 = c(0x6cb6ff);
pub const GROUP_BOOLEAN: Color32 = c(0x38c7d0);
pub const GROUP_VIEW: Color32 = c(0x7bd88f);
pub const GROUP_SETUP: Color32 = c(0xc9a9ff);
// rail tool families (Theme.toolColor)
pub const TOOL_SELECT: Color32 = c(0xe8eaee);
pub const TOOL_DRAW: Color32 = c(0x6cb6ff);
pub const TOOL_MEASURE: Color32 = c(0xffd34d);
pub const TOOL_TEXT: Color32 = c(0xff9f1a);
pub const TOOL_FILE: Color32 = c(0xb8bec8);

// ---- light look (2026-12-02, asked for in the inbox) ---------------------------------------------------------------
// The constants above are the dark look, kept for the apps that only have that one. An app with a light look reads
// every colour through the functions below (`theme::text()` for `theme::TEXT`): they answer for the look in use.
static LIGHT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LOOK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// The user's choice (store key "look": dark | light | system). Dark unless they chose otherwise.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    Dark,
    Light,
    /// what the computer or browser is set to
    System,
}
const LOOKS: [(Look, &str, &str); 3] = [(Look::Dark, "dark", "Dark"), (Look::Light, "light", "Light"), (Look::System, "system", "Match the system")]; // i18n
pub fn look() -> Look {
    LOOKS[LOOK.load(std::sync::atomic::Ordering::Relaxed) as usize % 3].0
}
/// Read the saved choice; call once before the first `apply`.
pub fn init() {
    // dev: GCARVE_LOOK=light for screenshots
    let saved = std::env::var("GCARVE_LOOK").ok().or_else(|| crate::store::load("look")).unwrap_or_default();
    if let Some(i) = LOOKS.iter().position(|l| l.1 == saved.trim()) {
        LOOK.store(i as u8, std::sync::atomic::Ordering::Relaxed);
    }
}
/// Choose, remember and show a look.
pub fn set_look(ctx: &egui::Context, l: Look) {
    let i = LOOKS.iter().position(|k| k.0 == l).unwrap_or(0);
    LOOK.store(i as u8, std::sync::atomic::Ordering::Relaxed);
    crate::store::save("look", LOOKS[i].1);
    apply(ctx);
}
/// Light or dark without saving or a context (tests, screenshots); follow with `apply(ctx)`.
pub fn set_light(on: bool) {
    LOOK.store(on as u8, std::sync::atomic::Ordering::Relaxed);
    LIGHT.store(on, std::sync::atomic::Ordering::Relaxed);
}
/// Whether the light colours are in use now (with "Match the system": what the system says).
pub fn is_light() -> bool {
    LIGHT.load(std::sync::atomic::Ordering::Relaxed)
}
fn wants_light(ctx: &egui::Context) -> bool {
    match look() {
        Look::Dark => false,
        Look::Light => true,
        Look::System => ctx.system_theme() == Some(egui::Theme::Light),
    }
}
/// Call every frame: with "Match the system" the look follows the computer when it changes. True when it switched
/// (an app that sets more on top of `apply` does that again).
pub fn follow_system(ctx: &egui::Context) -> bool {
    let switched = wants_light(ctx) != is_light();
    if switched {
        apply(ctx);
    }
    switched
}
/// The Preferences row: "Appearance" with the three choices. True when the choice changed.
pub fn look_picker(ui: &mut egui::Ui) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(crate::i18n::t("Appearance"));
        for (l, _, name) in LOOKS {
            if ui.selectable_label(look() == l, crate::i18n::t(name)).clicked() && look() != l {
                set_look(ui.ctx(), l);
                changed = true;
            }
        }
    });
    changed
}
/// A line colour made for the dark look (a layer's, a toolpath kind's), readable in the look in use: on a light
/// background the pale ones are darkened, hue kept.
pub fn ink(col: Color32) -> Color32 {
    let luma = (col.r() as f32 * 0.3 + col.g() as f32 * 0.59 + col.b() as f32 * 0.11).max(1.0);
    if !is_light() || luma < 140.0 { col } else { lighter(col, 110.0 / luma) }
}
/// Text and marks on an accent-coloured or other strong fill: white in both looks
pub const ON_ACCENT: Color32 = Color32::WHITE;
macro_rules! looks {
    ($($f:ident $dark:ident $light:literal;)*) => {$(
        pub fn $f() -> Color32 {
            if is_light() { c($light) } else { $dark }
        }
    )*};
}
looks! {
    text_strong ON_ACCENT 0x0a0a0a; // headings: white in the dark look
    bg BG 0xe4e4e4;
    panel PANEL 0xf1f1f1;
    field FIELD 0xffffff;
    raised RAISED 0xdfdfdf;
    raised_hover RAISED_HOVER 0xd2d2d2;
    raised_down RAISED_DOWN 0xc4c4c4;
    active ACTIVE 0xcdcdcd;
    border BORDER 0xc2c2c2;
    border_strong BORDER_STRONG 0x9c9c9c;
    text TEXT 0x1e1e1e;
    text_dim TEXT_DIM 0x5c5c5c;
    text_disabled TEXT_DISABLED 0xa4a4a4;
    accent ACCENT 0x1473e6;
    accent_hover ACCENT_HOVER 0x2680eb;
    accent_down ACCENT_DOWN 0x0d66d0;
    danger DANGER 0xc4411d;
    warning WARNING 0xa65e00;
    orange ORANGE 0xd06a00;
    separator SEPARATOR 0xc2c2c2;
    row_hover ROW_HOVER 0xe0e0e0;
    mode_design MODE_DESIGN 0x1f6fd0;
    mode_toolpaths MODE_TOOLPATHS 0xd06a00;
    mode_simulate MODE_SIMULATE 0x1c9457;
    group_arrange GROUP_ARRANGE 0x1f6fd0;
    group_boolean GROUP_BOOLEAN 0x0d8790;
    group_view GROUP_VIEW 0x2a9146;
    group_setup GROUP_SETUP 0x7648cc;
    tool_select TOOL_SELECT 0x30343a;
    tool_draw TOOL_DRAW 0x1f6fd0;
    tool_measure TOOL_MEASURE 0x9a7200;
    tool_text TOOL_TEXT 0xd06a00;
    tool_file TOOL_FILE 0x5a606a;
}

/// What a tool does, for its colour: every app's tool rail tints by this, so a draw tool looks the same in all of them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolKind {
    Select,
    Draw,
    /// changes what is there (move, push/pull, booleans)
    Modify,
    Measure,
    Text,
    /// paint, materials, set-up
    Material,
    View,
}

/// (icon tint, active accent bar); Select keeps the blue accent bar
pub fn tool_color(k: ToolKind) -> (Color32, Color32) {
    let tint = match k {
        ToolKind::Select => return (tool_select(), accent()),
        ToolKind::Draw => tool_draw(),
        ToolKind::Modify => group_boolean(),
        ToolKind::Measure => tool_measure(),
        ToolKind::Text => tool_text(),
        ToolKind::Material => group_setup(),
        ToolKind::View => group_view(),
    };
    (tint, tint)
}

pub const RADIUS: u8 = 6;
pub const CONTROL_HEIGHT: f32 = 30.0;
pub const FONT_SIZE: f32 = 13.0;

pub fn font(size: f32) -> FontId {
    FontId::proportional(size)
}

/// Qt.lighter(c, f): scale the colour's brightness
pub fn lighter(col: Color32, f: f32) -> Color32 {
    let [r, g, b, a] = col.to_array();
    let s = |v: u8| ((v as f32) * f).min(255.0) as u8;
    Color32::from_rgba_unmultiplied(s(r), s(g), s(b), a)
}

pub fn apply(ctx: &egui::Context) {
    LIGHT.store(wants_light(ctx), std::sync::atomic::Ordering::Relaxed);
    let mut v = if is_light() { Visuals::light() } else { Visuals::dark() };
    v.panel_fill = panel();
    v.window_fill = panel();
    v.window_stroke = Stroke::new(1.0, border_strong());
    v.window_corner_radius = CornerRadius::same(8);
    v.menu_corner_radius = CornerRadius::same(RADIUS);
    v.extreme_bg_color = field();
    v.faint_bg_color = bg();
    v.code_bg_color = field();
    v.selection.bg_fill = accent();
    v.selection.stroke = Stroke::new(1.0, ON_ACCENT);
    v.hyperlink_color = if is_light() { c(0x0b5cbf) } else { c(0x6cb6ff) };
    v.warn_fg_color = warning();
    v.error_fg_color = danger();
    v.override_text_color = None;
    v.widgets.noninteractive.bg_fill = panel();
    v.widgets.noninteractive.weak_bg_fill = panel();
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, border());
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, text());
    v.widgets.inactive.weak_bg_fill = raised();
    v.widgets.inactive.bg_fill = field();
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, border());
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, text());
    v.widgets.hovered.weak_bg_fill = raised_hover();
    v.widgets.hovered.bg_fill = field();
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, border_strong());
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, text());
    v.widgets.hovered.expansion = 0.0;
    v.widgets.active.weak_bg_fill = raised_down();
    v.widgets.active.bg_fill = field();
    v.widgets.active.bg_stroke = Stroke::new(1.0, accent());
    v.widgets.active.fg_stroke = Stroke::new(1.0, if is_light() { text() } else { Color32::WHITE });
    v.widgets.active.expansion = 0.0;
    v.widgets.open.weak_bg_fill = raised_down();
    v.widgets.open.bg_fill = field();
    v.widgets.open.bg_stroke = Stroke::new(1.0, accent());
    v.widgets.open.fg_stroke = Stroke::new(1.0, text());
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = CornerRadius::same(RADIUS);
    }
    v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 12, spread: 0, color: Color32::from_black_alpha(90) };
    v.window_shadow = egui::Shadow { offset: [0, 6], blur: 20, spread: 0, color: Color32::from_black_alpha(120) };
    v.text_cursor.stroke.color = text();
    // the apps are dark by design (panels, canvas and text colours are fixed): a computer or browser in light mode
    // must not swap in egui's light style, which put light-grey text on light menus (reported 2026-10-15)
    ctx.set_theme(if is_light() { egui::ThemePreference::Light } else { egui::ThemePreference::Dark });
    ctx.set_visuals_of(egui::Theme::Dark, v.clone());
    ctx.set_visuals_of(egui::Theme::Light, v);
    ctx.all_styles_mut(|s| {
        s.spacing.button_padding = egui::vec2(14.0, 7.0); // 30 px buttons / combos (Theme.controlHeight)
        s.spacing.item_spacing = egui::vec2(6.0, 6.0);
        s.spacing.interact_size = egui::vec2(40.0, 26.0);
        s.spacing.menu_margin = egui::Margin::same(6); // style/Menu.qml padding 6
        s.spacing.window_margin = egui::Margin::same(12);
        s.spacing.text_edit_width = 100.0;
        s.spacing.combo_width = 100.0;
        s.spacing.icon_width = 16.0; // 30 px combos (text 16 + 2 × 7)
        s.spacing.icon_width_inner = 10.0;
        s.visuals.menu_corner_radius = CornerRadius::same(RADIUS + 2);
        s.interaction.tooltip_delay = 0.5;
        use egui::TextStyle::*;
        s.text_styles.insert(Body, font(FONT_SIZE));
        s.text_styles.insert(Button, font(FONT_SIZE));
        s.text_styles.insert(Small, font(11.0));
        s.text_styles.insert(Heading, font(14.0));
        s.text_styles.insert(Monospace, FontId::monospace(12.0));
        s.text_styles.insert(Name(crate::i18n::t("Tip").into()), font(12.0));
        s.text_styles.insert(Name(crate::i18n::t("Caption").into()), font(10.0));
    });
}

/// Qt-style separator line (Theme.border) across the current width
pub fn hline(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().rect_filled(r, 0.0, border());
}

/// 1 px vertical separator (Theme.separator) of the given height, inside a horizontal row
pub fn vsep(ui: &mut egui::Ui, h: f32) {
    let (r, _) = ui.allocate_exact_size(egui::vec2(1.0, h), egui::Sense::hover());
    ui.painter().rect_filled(r, 0.0, separator());
}

// the Qt controls live in widgets.rs (one implementation each)
pub use crate::widgets::{checkbox, switch, tab, unit_field};

// ---- shortcut labels (Qt Theme.keys) -------------------------------------------------------------------------------

/// Apple users see ⌘ ⇧ ⌥: macOS, and in the web build Mac / iPhone / iPad browsers (navigator.userAgent + platform).
pub fn apple() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        static APPLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *APPLE.get_or_init(|| {
            let Some(n) = web_sys::window().map(|w| w.navigator()) else { return false };
            let ua = format!("{} {}", n.user_agent().unwrap_or_default(), n.platform().unwrap_or_default());
            ["Mac", "iPhone", "iPad"].iter().any(|k| ua.contains(k))
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        cfg!(any(target_os = "macos", target_os = "ios"))
    }
}

/// Shortcut text written Mac-style ("⇧⌘Z", "Undo (⌘Z)") in the user's style: unchanged on Apple devices,
/// "Ctrl+Shift+Z" for everyone else. Menus, tooltips, the palette and hints all go through it.
pub fn keys(s: &str) -> std::borrow::Cow<'_, str> {
    // keys the user changed (Settings › Keyboard shortcuts) first
    match crate::keymap::remap(s) {
        std::borrow::Cow::Borrowed(s) => keys_plain(s),
        std::borrow::Cow::Owned(s) => keys_plain(&s).into_owned().into(),
    }
}

/// `keys` for text that already holds the right keys (the shortcuts page itself): only the platform's spelling.
pub fn keys_plain(s: &str) -> std::borrow::Cow<'_, str> {
    if apple() { s.into() } else { keys_pc(s) }
}

/// Qt Theme.keys for non-Apple users: each run of modifier glyphs plus the key after it becomes "Ctrl+Shift+K".
pub fn keys_pc(s: &str) -> std::borrow::Cow<'_, str> {
    const MODS: [char; 4] = ['⌃', '⌥', '⇧', '⌘'];
    if !s.contains(MODS) {
        return s.into();
    }
    let mut out = String::with_capacity(s.len() + 8);
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if !MODS.contains(&ch) {
            out.push(ch);
            continue;
        }
        let mut mods = String::from(ch);
        while let Some(m) = chars.next_if(|m| MODS.contains(m)) {
            mods.push(m);
        }
        let mut key = String::new();
        while let Some(k) = chars.next_if(|k| !k.is_whitespace() && *k != ')' && !MODS.contains(k)) {
            key.push(k);
        }
        if key.is_empty() {
            out.push_str(&mods); // a lone glyph stays
            continue;
        }
        for (g, name) in [('⌘', crate::i18n::t("Ctrl+")), ('⌃', crate::i18n::t("Meta+")), ('⌥', crate::i18n::t("Alt+")), ('⇧', crate::i18n::t("Shift+"))] {
            if mods.contains(g) {
                out.push_str(name);
            }
        }
        out.push_str(&key);
    }
    out.into()
}

#[cfg(test)]
mod key_tests {
    use super::keys_pc;

    #[test]
    fn the_light_look_has_dark_text_on_light_panels_and_darkens_pale_lines() {
        let luma = |c: super::Color32| c.r() as u32 + c.g() as u32 + c.b() as u32;
        super::set_light(true);
        let (text, panel, pale) = (super::text(), super::panel(), super::ink(super::c(0xd7dae0)));
        super::set_light(false);
        assert!(luma(text) < 150 && luma(panel) > 600 && luma(pale) < 400);
        assert_eq!((super::text(), super::panel(), super::ink(super::c(0xd7dae0))), (super::TEXT, super::PANEL, super::c(0xd7dae0)));
    }

    #[test]
    fn mac_glyphs_become_ctrl_shift() {
        assert_eq!(keys_pc("⇧⌘Z"), "Ctrl+Shift+Z");
        assert_eq!(keys_pc("Redo (⇧⌘Z)"), "Redo (Ctrl+Shift+Z)");
        assert_eq!(keys_pc("Group (⌘G); Ungroup (⇧⌘G)"), "Group (Ctrl+G); Ungroup (Ctrl+Shift+G)");
        assert_eq!(keys_pc("Tip: press ⌘K to find"), "Tip: press Ctrl+K to find");
        assert_eq!(keys_pc("⌥⌘,"), "Ctrl+Alt+,");
        assert_eq!(keys_pc("⌘−"), "Ctrl+−");
        assert_eq!(keys_pc("T"), "T");
        assert_eq!(keys_pc("⌫"), "⌫");
    }
}
