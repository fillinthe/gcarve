//! The tool rail every G app shares (GCarve, GBurn, GSketch): icons only, the name in the tooltip, packed close;
//! names under the icons are a preference (store `rail-labels`, off unless switched on).
use crate::icons::IconButton;
use eframe::egui;
use std::sync::atomic::{AtomicU8, Ordering};

/// 0 = not read yet, 1 = icons only, 2 = names under the icons
static LABELS: AtomicU8 = AtomicU8::new(0);
const KEY: &str = "rail-labels";

/// Are the tools drawn with their names under them
pub fn labels() -> bool {
    match LABELS.load(Ordering::Relaxed) {
        0 => {
            let on = std::env::var("GCARVE_RAIL_LABELS").map(|v| v != "0").unwrap_or_else(|_| crate::store::load(KEY).as_deref() == Some("1"));
            LABELS.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
        n => n == 2,
    }
}

pub fn set_labels(on: bool) {
    LABELS.store(if on { 2 } else { 1 }, Ordering::Relaxed);
    crate::store::save(KEY, if on { "1" } else { "0" });
}

/// icon size in the rail, the same with and without names
pub const ICON: f32 = 24.0;
/// space round an icon without a name
const PAD: f32 = 5.0;
/// the rail panel's own margins, left + right
pub const MARGIN: egui::Margin = egui::Margin { left: 4, right: 5, top: 4, bottom: 4 };
/// gap between two columns of tools
pub const GAP: f32 = 1.0;

/// width of one tool button
pub fn cell() -> f32 {
    if labels() { 73.0 } else { ICON + 2.0 * PAD }
}

/// width of the rail panel holding `cols` columns of tools
pub fn width(cols: usize) -> f32 {
    let cols = cols.max(1) as f32;
    cols * cell() + (cols - 1.0) * GAP + (MARGIN.left + MARGIN.right) as f32
}

/// One tool of the rail: its icon, with the name under it or (icons only) leading the tooltip
pub fn button<'a>(icon: &'a str, name: &'a str, tip: &'a str) -> IconButton<'a> {
    let b = IconButton::new(icon).text(name).tip(tip).label_below().width(cell());
    if labels() { b } else { b.icon_only().padding(PAD) }
}

/// The preference row (each app's settings): true when it was changed
pub fn labels_checkbox(ui: &mut egui::Ui) -> bool {
    let mut on = labels();
    let changed = ui.checkbox(&mut on, crate::i18n::t("Show names under the tools")).changed();
    if changed {
        set_labels(on);
    }
    changed
}

#[cfg(test)]
mod tests {
    /// icons only is about half the width of the named rail, in one column and in two
    #[test]
    fn the_rail_without_names_is_about_half_as_wide() {
        super::LABELS.store(1, super::Ordering::Relaxed);
        let (one, two) = (super::width(1), super::width(2));
        super::LABELS.store(2, super::Ordering::Relaxed);
        assert!(one == 43.0 && two == 78.0 && super::width(1) == 82.0 && super::width(2) == 156.0);
        super::LABELS.store(0, super::Ordering::Relaxed);
    }
}
