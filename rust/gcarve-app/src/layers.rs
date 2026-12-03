//! Layer edits (Qt app/canvas_layers.cpp): add, remove, rename, colour, move the selection, select a layer's shapes.
//! Visible / locked are view state (no undo step), like the Qt app.

use crate::canvas::Canvas;

impl Canvas {
    pub fn add_layer(&mut self) {
        self.doc.checkpoint();
        let n = self.doc.layers.len() + 1;
        self.doc.active_layer = self.doc.layer_named(&crate::i18n::tf("Layer {n}", &[("n", &n)]));
        self.mutated();
    }

    /// Every stored layer number goes through `map` (None = that layer is gone: shapes land on the first layer, a
    /// toolpath covering the whole layer keeps the vectors it was cutting).
    fn renumber_layers(&mut self, map: impl Fn(i32) -> Option<i32>) {
        let doc = &mut self.doc;
        for k in 0..doc.ops.len() {
            let l = doc.ops[k].layer_scope;
            if l < 0 {
                continue;
            }
            match map(l) {
                Some(n) => doc.ops[k].layer_scope = n,
                None => {
                    doc.ops[k].shape_ids = doc.shapes.iter().filter(|s| s.layer == l).map(|s| s.id).collect();
                    doc.ops[k].layer_scope = -1;
                }
            }
        }
        for s in &mut doc.shapes {
            s.layer = map(s.layer).unwrap_or(0);
        }
        doc.active_layer = map(doc.active_layer).unwrap_or(0).clamp(0, doc.layers.len() as i32 - 1);
    }

    fn drop_layer(&mut self, i: i32) {
        self.doc.layers.remove(i as usize);
        self.renumber_layers(|l| if l == i { None } else { Some(l - (l > i) as i32) });
        // a toolpath that covered the whole layer and is left with nothing to cut goes with it
        self.doc.ops.retain(|op| !(op.shape_ids.is_empty() && op.layer_scope < 0 && op.group_scope == 0 && !op.all_vectors));
    }

    fn has_layer(&self, i: i32) -> bool {
        i >= 0 && (i as usize) < self.doc.layers.len()
    }

    /// Its shapes go to the first layer (the second when the first is removed); later layers shift down.
    pub fn remove_layer(&mut self, i: i32) {
        if !self.has_layer(i) || self.doc.layers.len() == 1 {
            return;
        }
        self.doc.checkpoint();
        self.drop_layer(i);
        self.mutated();
    }

    /// The layer and every vector on it, on every sheet.
    pub fn remove_layer_with_vectors(&mut self, i: i32) {
        if !self.has_layer(i) || self.doc.layers.len() == 1 {
            return;
        }
        self.doc.checkpoint();
        let gone: std::collections::HashSet<i32> = self.doc.shapes.iter().filter(|s| s.layer == i).map(|s| s.id).collect();
        self.doc.shapes.retain(|s| s.layer != i);
        self.sel.retain(|id| !gone.contains(id));
        for op in &mut self.doc.ops {
            op.shape_ids.retain(|id| !gone.contains(id));
        }
        self.drop_layer(i);
        self.mutated();
    }

    /// Layer `from` lands at row `to` (its number once it is out of the list); everything that names a layer follows.
    pub fn move_layer(&mut self, from: i32, to: i32) {
        let to = to.clamp(0, self.doc.layers.len() as i32 - 1);
        if !self.has_layer(from) || from == to {
            return;
        }
        self.doc.checkpoint();
        let l = self.doc.layers.remove(from as usize);
        self.doc.layers.insert(to as usize, l);
        self.renumber_layers(|j| {
            Some(if j == from {
                to
            } else if from < j && j <= to {
                j - 1
            } else if to <= j && j < from {
                j + 1
            } else {
                j
            })
        });
        self.mutated();
    }

    /// Its vectors (and whole-layer toolpaths) join layer `into`, then it goes.
    pub fn merge_layer(&mut self, i: i32, into: i32) {
        if !self.has_layer(i) || !self.has_layer(into) || i == into {
            return;
        }
        self.doc.checkpoint();
        self.doc.layers.remove(i as usize);
        let into = into - (into > i) as i32;
        self.renumber_layers(|l| Some(if l == i { into } else { l - (l > i) as i32 }));
        self.mutated();
    }

    /// A copy right under it, with copies of its vectors on this sheet (the copies are selected).
    pub fn duplicate_layer(&mut self, i: i32) {
        if !self.has_layer(i) {
            return;
        }
        self.doc.checkpoint();
        let mut l = self.doc.layers[i as usize].clone();
        l.name = crate::i18n::tf("{name} copy", &[("name", &l.name)]);
        l.locked = false;
        self.doc.layers.push(l);
        let new = self.doc.layers.len() as i32 - 1;
        let sheet = self.doc.active_sheet;
        let ids: std::collections::BTreeSet<i32> = self.doc.shapes.iter().filter(|s| s.layer == i && s.sheet == sheet).map(|s| s.id).collect();
        let clip = gcarve_core::project::save_clip(&self.doc, &ids);
        self.doc.active_layer = new;
        self.sel = gcarve_core::project::load_clip(&clip, &mut self.doc, gcarve_core::geom::pt(0.0, 0.0));
        for id in self.sel.clone() {
            if let Some(s) = self.doc.find_mut(id) {
                s.layer = new;
            }
        }
        // undo point already taken: move it under the original without a second one
        let l = self.doc.layers.remove(new as usize);
        self.doc.layers.insert(i as usize + 1, l);
        self.renumber_layers(|j| Some(if j == new { i + 1 } else if j > i { j + 1 } else { j }));
        self.mutated();
        self.sel_changed();
    }

    /// Show only this layer, or (asked again when it is the only one showing) every layer. View state: no undo step.
    pub fn solo_layer(&mut self, i: i32) {
        if !self.has_layer(i) {
            return;
        }
        let only = self.doc.layers.iter().enumerate().all(|(j, l)| l.visible == (j as i32 == i));
        for (j, l) in self.doc.layers.iter_mut().enumerate() {
            l.visible = only || j as i32 == i;
        }
        self.mutated();
    }

    /// Lock (or unlock) every layer but this one. View state: no undo step.
    pub fn lock_other_layers(&mut self, i: i32, locked: bool) {
        for (j, l) in self.doc.layers.iter_mut().enumerate() {
            if j as i32 != i {
                l.locked = locked;
            }
        }
        self.mutated();
    }

    pub fn rename_layer(&mut self, i: usize, name: &str) {
        let name = name.trim();
        if name.is_empty() || self.doc.layers.get(i).is_none_or(|l| l.name == name) {
            return;
        }
        self.doc.checkpoint();
        self.doc.layers[i].name = name.to_string();
        self.mutated();
    }

    /// `undo`: record an undo step (the first change of a colour-picker drag), else just recolour.
    pub fn set_layer_color(&mut self, i: usize, color: &str, undo: bool) {
        if self.doc.layers.get(i).is_none_or(|l| l.color == color) {
            return;
        }
        if undo {
            self.doc.checkpoint();
        }
        self.doc.layers[i].color = color.to_string();
        self.mutated();
    }

    pub fn move_selection_to_layer(&mut self, i: i32) {
        if i < 0 || i as usize >= self.doc.layers.len() || self.sel.is_empty() {
            return;
        }
        self.doc.checkpoint();
        for id in self.sel.clone() {
            if let Some(s) = self.doc.find_mut(id) {
                s.layer = i;
            }
        }
        self.mutated();
    }

    /// Double-click on a layer: select its editable shapes and make it active.
    pub fn select_layer_shapes(&mut self, i: i32) {
        if i < 0 || i as usize >= self.doc.layers.len() {
            return;
        }
        self.sel = self.doc.shapes.iter().filter(|s| s.layer == i && self.doc.shape_editable(s)).map(|s| s.id).collect();
        self.doc.active_layer = i;
        self.sel_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gcarve_core::geom::make_rect;

    #[test]
    fn layer_edits_follow_qt() {
        let mut c = Canvas::default();
        let a = c.add_shape(make_rect(0.0, 0.0, 1.0, 1.0));
        c.add_layer();
        assert_eq!((c.doc.layers.len(), c.doc.active_layer), (2, 1));
        let b = c.add_shape(make_rect(2.0, 0.0, 1.0, 1.0));
        c.sel = [a].into();
        c.move_selection_to_layer(1);
        assert_eq!(c.doc.find(a).unwrap().layer, 1);
        c.select_layer_shapes(1);
        assert_eq!(c.sel, [a, b].into());
        c.rename_layer(1, "  Cuts ");
        c.set_layer_color(1, "#ff0000", true);
        assert_eq!((c.doc.layers[1].name.as_str(), c.doc.layers[1].color.as_str()), ("Cuts", "#ff0000"));
        c.remove_layer(1);
        assert_eq!(c.doc.layers.len(), 1);
        assert!(c.doc.shapes.iter().all(|s| s.layer == 0) && c.doc.active_layer == 0);
        c.undo();
        assert_eq!(c.doc.layers[1].name, "Cuts");
    }

    #[test]
    fn moving_merging_and_deleting_layers_keep_vectors_and_whole_layer_toolpaths_on_their_layer() {
        use gcarve_core::document::Op;
        let mut c = Canvas::default();
        let a = c.add_shape(make_rect(0.0, 0.0, 1.0, 1.0));
        c.add_layer();
        let b = c.add_shape(make_rect(2.0, 0.0, 1.0, 1.0));
        c.add_layer();
        let d = c.add_shape(make_rect(4.0, 0.0, 1.0, 1.0));
        for (i, n) in ["A", "B", "C"].iter().enumerate() {
            c.rename_layer(i, n);
        }
        c.doc.ops.push(Op { layer_scope: 1, ..Default::default() });
        let at = |c: &Canvas, id: i32| c.doc.layers[c.doc.find(id).unwrap().layer as usize].name.clone();
        let names = |c: &Canvas| c.doc.layers.iter().map(|l| l.name.clone()).collect::<Vec<_>>().join("");
        // every move of three layers: each vector, the whole-layer toolpath and the active layer stay with their layer
        for (from, to) in [(0, 2), (2, 0), (1, 0), (0, 1), (1, 2), (2, 1)] {
            let before = c.doc.layers[c.doc.active_layer as usize].name.clone();
            c.move_layer(from, to);
            assert_eq!((at(&c, a), at(&c, b), at(&c, d)), ("A".into(), "B".into(), "C".into()), "{from} to {to}");
            assert_eq!(c.doc.layers[c.doc.ops[0].layer_scope as usize].name, "B");
            assert_eq!(c.doc.layers[c.doc.active_layer as usize].name, before);
            c.undo();
            assert_eq!(names(&c), "ABC");
        }
        c.move_layer(2, 0);
        assert_eq!(names(&c), "CAB");
        // a copy sits under its original with copies of the vectors; the original keeps its own
        c.duplicate_layer(2);
        assert_eq!(c.doc.layers[3].name, "B copy");
        assert_eq!((c.doc.shapes.iter().filter(|s| s.layer == 3).count(), at(&c, b)), (1, "B".into()));
        c.undo();
        // merging takes the vectors and the toolpath along
        c.merge_layer(2, 1);
        assert_eq!((names(&c), at(&c, b), c.doc.ops[0].layer_scope), ("CA".into(), "A".into(), 1));
        c.undo();
        // deleting a layer: its toolpath keeps cutting the same vectors instead of jumping to another layer
        c.remove_layer(2);
        assert_eq!((c.doc.ops[0].layer_scope, c.doc.ops[0].shape_ids.clone(), at(&c, b)), (-1, vec![b], "C".into()));
        c.undo();
        // deleting it with its vectors takes the toolpath too
        c.remove_layer_with_vectors(2);
        assert!(c.doc.find(b).is_none() && c.doc.ops.is_empty() && c.doc.shapes.len() == 2);
        c.undo();
        assert_eq!((names(&c), c.doc.shapes.len(), c.doc.ops.len()), ("CAB".into(), 3, 1));
        c.solo_layer(1);
        assert_eq!(c.doc.layers.iter().map(|l| l.visible).collect::<Vec<_>>(), [false, true, false]);
        c.solo_layer(1);
        assert!(c.doc.layers.iter().all(|l| l.visible));
        c.lock_other_layers(1, true);
        assert_eq!(c.doc.layers.iter().map(|l| l.locked).collect::<Vec<_>>(), [true, false, true]);
    }
}
