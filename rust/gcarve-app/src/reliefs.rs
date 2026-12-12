//! 3D models on the board (Qt canvas_view.cpp reliefImages_ + canvas_input.cpp Drag::ReliefMove): a shaded top-down
//! preview of the models combined (cached), a dashed outline per model, and Select-tool dragging to place one.

#[allow(unused_imports)] // a file may only use it under one cfg
use gcarve_ui::i18n;
use crate::canvas::{Canvas, Drag, Request};
use eframe::egui::{self, Color32, ColorImage, Pos2, Rect, Stroke, TextureHandle, TextureOptions};
use gcarve_core::document::Relief;
use gcarve_core::geom::{pt, Pt};
use gcarve_core::sim::{shade, HeightField};
use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};

/// The preview of the combined models (key 0): the key it was shaded from, the texture, its board rectangle.
#[derive(Default)]
pub struct ReliefTextures(std::collections::HashMap<i32, (u64, TextureHandle, egui::Rect)>);

/// ponytail: sampled hash (every 61st height + size + depth), not the whole field; a re-import that changes only
/// unsampled cells keeps the old preview until the next size/depth change
fn key(r: &Relief) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (r.nx, r.ny, r.depth.to_bits(), r.mirror, r.height.len()).hash(&mut h);
    for v in r.height.iter().step_by(61) {
        v.to_bits().hash(&mut h);
    }
    h.finish()
}

/// Shaded RGBA (row 0 = top) of a model as carved: top at the surface, base at -depth, never "through".
pub fn preview(r: &Relief, m: &gcarve_core::document::Material) -> Vec<u8> {
    let hf = HeightField { nx: r.nx, ny: r.ny, res: r.w / r.nx.max(1) as f64, x0: r.x, y0: r.y, depth: r.height.iter().map(|h| (r.depth * (1.0 - *h as f64)) as f32).collect() };
    let mut mm = m.clone();
    mm.t = mm.t.max(r.depth * 1.5);
    shade(&hf, &mm)
}

impl Canvas {
    pub(crate) fn paint_reliefs(&mut self, ctx: &egui::Context, painter: &egui::Painter) {
        // one picture of all the models combined (subtract, lift, slice show as they will cut), rebuilt only when a
        // model or its placement changes. ponytail: a drag rebuilds it every frame; fine for a few models
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for r in &self.doc.reliefs {
            (key(r), r.x.to_bits(), r.y.to_bits(), r.w.to_bits(), r.h.to_bits(), r.combine, r.lift.to_bits(), r.clip_lo.to_bits(), r.clip_hi.to_bits(), r.smooth).hash(&mut h);
        }
        let k = h.finish();
        if self.relief_tex.0.get(&0).is_none_or(|(old, _, _)| *old != k) {
            self.relief_tex.0.clear();
            if let Some(m) = gcarve_core::relief::composite(&self.doc.reliefs.iter().collect::<Vec<_>>()) {
                let (nx, ny) = (m.nx as usize, m.ny as usize);
                let mut rgba = preview(&m, &self.doc.material);
                // no side over what the GPU takes (a long thin part: 2121 × 189 stopped the app on a 2048 limit, as
                // bands.rs once did): every k-th pixel
                let side = ctx.input(|i| i.max_texture_side).max(256);
                let step = nx.max(ny).div_ceil(side).max(1);
                let (tx, ty) = (nx.div_ceil(step), ny.div_ceil(step));
                if step > 1 {
                    rgba = (0..ty).flat_map(|y| (0..tx).map(move |x| (y * step * nx + x * step) * 4)).flat_map(|i| rgba[i..i + 4].to_vec()).collect();
                }
                let img = ColorImage::from_rgba_unmultiplied([tx, ty], &rgba);
                let at = egui::Rect::from_min_max(Pos2::new(m.x as f32, m.y as f32), Pos2::new((m.x + m.w) as f32, (m.y + m.h) as f32));
                self.relief_tex.0.insert(0, (k, ctx.load_texture("reliefs", img, TextureOptions::LINEAR), at));
            }
        }
        let Some(view) = self.view.as_ref() else { return };
        if let Some((_, tex, at)) = self.relief_tex.0.get(&0) {
            let rect = Rect::from_two_pos(view.to_screen(pt(at.min.x as f64, at.max.y as f64)), view.to_screen(pt(at.max.x as f64, at.min.y as f64)));
            painter.image(tex.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE.gamma_multiply(0.9));
        }
        for r in &self.doc.reliefs {
            let rect = Rect::from_two_pos(view.to_screen(pt(r.x, r.y + r.h)), view.to_screen(pt(r.x + r.w, r.y)));
            if r.id == self.relief_pick {
                painter.rect_stroke(rect, 0.0, Stroke::new(2.0, crate::theme::accent()), egui::StrokeKind::Middle);
                continue;
            }
            let c = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom(), rect.left_top()];
            painter.extend(gcarve_ui::widgets::dashed(&c, painter.clip_rect(), Stroke::new(1.0, Color32::from_rgb(0xc9, 0xa9, 0xff)), 4.0, 2.0));
        }
    }

    /// Closed vectors round where the models stand (all combined) on the layer "3D outline", selected; their ids.
    /// Empty when nothing stands above the base. One undo step with whatever the caller adds after.
    pub fn outline_models(&mut self) -> Vec<i32> {
        let lines = gcarve_core::relief::composite(&self.doc.reliefs.iter().collect::<Vec<_>>()).map(|m| gcarve_core::relief::outline(&m)).unwrap_or_default();
        if lines.is_empty() {
            return Vec::new();
        }
        let layer = self.doc.layer_named("3D outline");
        let ids: Vec<i32> = lines.into_iter().map(|c| self.doc.add(c, Some(layer))).collect();
        self.sel = ids.iter().copied().collect();
        ids
    }

    /// "Cut it out with tabs" (inbox #236): outline the models and add a through Profile outside them with tabs that
    /// stay off corners, a 1/4 in end mill from the library (added when missing).
    pub fn cut_out_models(&mut self) {
        use gcarve_core::document::{OpType, Side, ToolType};
        self.doc.checkpoint();
        let ids = self.outline_models();
        if ids.is_empty() {
            self.status = i18n::t("Nothing stands above the base to cut out").into();
            return;
        }
        let mut op = crate::dialogs::op::new_op(&self.doc, OpType::Profile, &ids);
        op.tool = crate::dialogs::sign::bit(self, ToolType::EndMill, 0.25, "End Mill (0.25 inch)");
        op.name = i18n::t("Cut out the 3D part").into();
        (op.side, op.depth) = (Side::Outside, self.doc.material.t);
        (op.tabs, op.tab_count, op.tab_corners) = (true, 4, true);
        self.doc.ops.push(op);
        self.status = i18n::t("Added a cut-out with 4 tabs (the squares): drag a tab along the outline, click the outline to add one, click a tab to remove it").into();
        self.mutated();
        // straight into its form, tabs shown and ready to be placed by hand (ticket #236: "tabs can't be placed")
        self.requests.push(Request::EditTabs(self.doc.ops.len() - 1));
    }

    /// Topmost model whose rectangle contains `w`.
    pub fn hit_relief(&self, w: Pt) -> Option<i32> {
        self.doc.reliefs.iter().rev().find(|r| w.x >= r.x && w.x <= r.x + r.w && w.y >= r.y && w.y <= r.y + r.h).map(|r| r.id)
    }

    /// Select tool pressed on empty space over a model: start moving it (true), else the caller starts a marquee.
    pub(crate) fn start_relief_drag(&mut self, w: Pt) -> bool {
        let Some(id) = self.hit_relief(w) else { return false };
        let r = self.doc.reliefs.iter().find(|r| r.id == id).unwrap();
        self.relief_drag = (id, pt(r.x, r.y));
        self.doc.checkpoint();
        self.drag = Drag::ReliefMove;
        self.status = i18n::t("Drag to move the 3D model; set exact size and position in Toolpaths › 3D Models").into();
        true
    }

    /// The model's corner follows the pointer, snapped like a shape corner; toolpaths regenerate on release.
    pub(crate) fn relief_drag_to(&mut self, w: Pt) {
        let (id, o) = self.relief_drag;
        let to = self.snap_at(o + (w - self.press_w), &BTreeSet::new()).to;
        if let Some(r) = self.doc.reliefs.iter_mut().find(|r| r.id == id) {
            (r.x, r.y) = (to.x, to.y);
            self.gen_stale = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_and_drag_place_the_model() {
        let mut c = Canvas::default();
        c.doc.reliefs.push(Relief { id: 7, x: 1.0, y: 1.0, w: 2.0, h: 1.0, depth: 0.25, nx: 4, ny: 2, height: vec![0.0, 0.5, 1.0, 0.5, 0.0, 0.5, 1.0, 0.5], ..Default::default() });
        let img = preview(&c.doc.reliefs[0], &c.doc.material);
        assert_eq!(img.len(), 4 * 2 * 4);
        assert!(img.chunks(4).all(|p| p[3] == 255), "a model preview is never cut through");
        assert_eq!(c.hit_relief(pt(2.0, 1.5)), Some(7));
        assert_eq!(c.hit_relief(pt(0.5, 1.5)), None);
        c.press_w = pt(2.0, 1.5);
        assert!(c.start_relief_drag(pt(2.0, 1.5)));
        c.relief_drag_to(pt(3.0, 2.0));
        let r = &c.doc.reliefs[0];
        assert!((r.x - 2.0).abs() < 1e-9 && (r.y - 1.5).abs() < 1e-9);
        c.undo();
        assert!((c.doc.reliefs[0].x - 1.0).abs() < 1e-9, "one undo step");
    }
}
