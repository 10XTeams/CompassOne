//! Tabs + splits + focus. Generic over the pane type, so every operation can be unit tested with fake panes.
//! Immediate-mode UI has no "view held by two parents at once" problem, so moving a pane between tabs is just a tree edit; no handshake like the Swift version.

use std::collections::HashMap;

use egui::Rect;

use crate::split::{Axis, Dir, Node};

pub type PaneId = u64;

pub struct Tab {
    pub root: Node<PaneId>,
    pub active: PaneId,
    /// Manually set tab name; when empty, use the panes' directory names
    pub custom_title: Option<String>,
    /// The current pane is zoomed to fill the whole tab (other splits temporarily hidden, shells keep running). Restored automatically when focus or layout changes
    pub zoomed: bool,
}

impl Tab {
    fn new(pane: PaneId) -> Tab {
        Tab { root: Node::Leaf(pane), active: pane, custom_title: None, zoomed: false }
    }

    /// When zoomed, only the current pane, filling the whole area
    pub fn is_zoomed(&self) -> bool {
        self.zoomed && self.is_split()
    }

    /// Panes to draw this frame and their positions
    pub fn visible_frames(&self, rect: Rect, gap: f32) -> Vec<(PaneId, Rect)> {
        if self.is_zoomed() { vec![(self.active, rect)] } else { self.root.frames(rect, gap) }
    }

    /// Call before changing layout or focus: the zoom state belongs only to "this pane, this layout"
    fn unzoom(&mut self) {
        self.zoomed = false;
    }

    pub fn panes(&self) -> Vec<PaneId> {
        self.root.leaves()
    }

    pub fn is_split(&self) -> bool {
        matches!(self.root, Node::Branch(..))
    }
}

pub struct Workspace<P> {
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    pub panes: HashMap<PaneId, P>,
    next_id: PaneId,
}

impl<P> Default for Workspace<P> {
    fn default() -> Self {
        Workspace { tabs: vec![], active_tab: 0, panes: HashMap::new(), next_id: 1 }
    }
}

impl<P> Workspace<P> {
    /// Reserve the next pane id (used to tell state files apart when creating a session)
    pub fn next_pane_id(&self) -> PaneId {
        self.next_id
    }

    fn insert(&mut self, pane: P) -> PaneId {
        let id = self.next_id;
        self.next_id += 1;
        self.panes.insert(id, pane);
        id
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active_tab)
    }

    pub fn active_pane_id(&self) -> Option<PaneId> {
        self.active_tab().map(|t| t.active)
    }

    pub fn active_pane(&self) -> Option<&P> {
        self.panes.get(&self.active_pane_id()?)
    }

    pub fn active_pane_mut(&mut self) -> Option<&mut P> {
        let id = self.active_pane_id()?;
        self.panes.get_mut(&id)
    }

    /// New tab goes at the end and becomes current
    pub fn add_tab(&mut self, pane: P) -> PaneId {
        let id = self.insert(pane);
        self.tabs.push(Tab::new(id));
        self.active_tab = self.tabs.len() - 1;
        id
    }

    /// ⌘D / ⌘⇧D: split the current pane along `axis`, focus goes to the new pane
    pub fn split_active(&mut self, pane: P, axis: Axis) -> Option<PaneId> {
        let target = self.active_pane_id()?;
        let id = self.insert(pane);
        let tab = &mut self.tabs[self.active_tab];
        tab.unzoom();
        tab.root = tab.root.inserting(id, target, axis);
        tab.active = id;
        Some(id)
    }

    /// ⌘W: with splits, close the current pane first (focus goes to the visually previous one), otherwise close the whole tab. Returns the closed panes
    pub fn close_active(&mut self) -> Vec<P> {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else { return vec![] };
        let list = tab.panes();
        tab.unzoom();
        if list.len() > 1 {
            let idx = list.iter().position(|p| *p == tab.active).unwrap_or(0);
            let closing = list[idx];
            if let Some(pruned) = tab.root.removing(closing) {
                tab.root = pruned;
                tab.active = list[if idx > 0 { idx - 1 } else { 1 }];
            }
            return self.panes.remove(&closing).into_iter().collect();
        }
        self.close_tab(self.active_tab)
    }

    pub fn close_tab(&mut self, index: usize) -> Vec<P> {
        if index >= self.tabs.len() {
            return vec![];
        }
        let tab = self.tabs.remove(index);
        if self.active_tab > index || self.active_tab >= self.tabs.len() {
            self.active_tab = self.active_tab.saturating_sub(1);
        }
        tab.panes().into_iter().filter_map(|id| self.panes.remove(&id)).collect()
    }

    /// Remove panes that fail `keep` (e.g. the shell exited); tabs left empty are closed too
    pub fn retain(&mut self, mut keep: impl FnMut(&P) -> bool) -> Vec<P> {
        let gone: Vec<PaneId> = self.panes.iter().filter(|(_, p)| !keep(p)).map(|(id, _)| *id).collect();
        let mut removed = vec![];
        for id in gone {
            if let Some(ti) = self.tabs.iter().position(|t| t.root.contains(id)) {
                let tab = &mut self.tabs[ti];
                tab.unzoom();
                match tab.root.removing(id) {
                    Some(pruned) => {
                        tab.root = pruned;
                        if tab.active == id {
                            tab.active = tab.panes()[0];
                        }
                    }
                    None => {
                        self.tabs.remove(ti);
                        if self.active_tab > ti || self.active_tab >= self.tabs.len() {
                            self.active_tab = self.active_tab.saturating_sub(1);
                        }
                    }
                }
            }
            removed.extend(self.panes.remove(&id));
        }
        removed
    }

    // MARK: Focus

    /// Clicked a pane: its tab and the pane itself become current
    pub fn focus_pane(&mut self, id: PaneId) {
        if let Some(ti) = self.tabs.iter().position(|t| t.root.contains(id)) {
            self.active_tab = ti;
            let tab = &mut self.tabs[ti];
            if tab.active != id {
                tab.unzoom();
                tab.active = id;
            }
        }
    }

    /// ⌘⌥⇧ arrow: swap the current pane with its neighbor in that direction (shells uninterrupted); focus follows
    pub fn swap_active(&mut self, dir: Dir) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            if let Some(other) = tab.root.neighbor(tab.active, dir) {
                tab.unzoom();
                tab.root = tab.root.swapping(tab.active, other);
            }
        }
    }

    /// ⌘⌥ arrow: find the neighboring pane via the split tree; do nothing if there's no pane on that side
    pub fn focus_dir(&mut self, dir: Dir) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            if let Some(next) = tab.root.neighbor(tab.active, dir) {
                tab.unzoom();
                tab.active = next;
            }
        }
    }

    // MARK: Sizing

    /// ⌘⇧↩: zoom the current pane to fill the tab / restore. Nothing to do without splits
    pub fn toggle_zoom(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.zoomed = !tab.zoomed && tab.is_split();
        }
    }

    /// ⌘⌃=: reset all splits in the current tab to equal sizes (also un-zooms)
    pub fn equalize_active(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            tab.unzoom();
            tab.root.equalize();
        }
    }

    pub fn select_tab(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.active_tab = index;
        }
    }

    /// Next / previous tab, wrapping around
    pub fn cycle_tab(&mut self, delta: isize) {
        let n = self.tabs.len() as isize;
        if n > 0 {
            self.active_tab = (self.active_tab as isize + delta).rem_euclid(n) as usize;
        }
    }

    // MARK: Moving panes between tabs (shell and scrollback go along)

    /// Detach the current pane from the current tab; if it's the only pane the whole tab goes away. Returns (pane, whether the original tab still exists)
    fn detach_active(&mut self) -> Option<(PaneId, bool)> {
        let tab = self.tabs.get_mut(self.active_tab)?;
        let id = tab.active;
        tab.unzoom();
        match tab.root.removing(id) {
            Some(pruned) => {
                tab.root = pruned;
                tab.active = tab.panes()[0];
                Some((id, true))
            }
            None => {
                self.tabs.remove(self.active_tab);
                Some((id, false))
            }
        }
    }

    /// ⌘⌃1…8: move the current pane to tab N, placed to the right of that tab's current pane (where ⌘D there would put it)
    pub fn move_active_to_tab(&mut self, index: usize) {
        if index >= self.tabs.len() || index == self.active_tab {
            return;
        }
        let target_tab_was_after = index > self.active_tab;
        let Some((id, source_kept)) = self.detach_active() else { return };
        // If the original tab disappears, the target index shifts down by one
        let index = if !source_kept && target_tab_was_after { index - 1 } else { index };
        let tab = &mut self.tabs[index];
        tab.unzoom();
        tab.root = tab.root.inserting(id, tab.active, Axis::Horizontal);
        tab.active = id;
        self.active_tab = index;
    }

    /// ⌘⌃← / ⌘⌃→: move to the previous / next tab, wrapping around
    pub fn move_active_adjacent(&mut self, delta: isize) {
        let n = self.tabs.len() as isize;
        if n < 2 {
            return;
        }
        let target = (self.active_tab as isize + delta).rem_euclid(n) as usize;
        self.move_active_to_tab(target);
    }

    /// ⌘⌃T: move the current split out into a new tab right next to it. Nothing to do without splits -- it's already a tab of its own
    pub fn move_active_to_new_tab(&mut self) {
        if !self.active_tab().is_some_and(Tab::is_split) {
            return;
        }
        let Some((id, _)) = self.detach_active() else { return };
        let at = self.active_tab + 1;
        self.tabs.insert(at, Tab::new(id));
        self.active_tab = at;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(tabs: &[&[&'static str]]) -> Workspace<&'static str> {
        let mut w = Workspace::default();
        for panes in tabs {
            w.add_tab(panes[0]);
            for p in &panes[1..] {
                w.split_active(p, Axis::Horizontal);
            }
        }
        w
    }

    fn names(w: &Workspace<&'static str>, tab: usize) -> Vec<&'static str> {
        w.tabs[tab].panes().iter().map(|id| w.panes[id]).collect()
    }

    fn active(w: &Workspace<&'static str>) -> &'static str {
        w.active_pane().copied().unwrap()
    }

    #[test]
    fn split_and_close_move_focus() {
        let mut w = ws(&[&["a", "b", "c"]]);
        assert_eq!(names(&w, 0), ["a", "b", "c"]);
        assert_eq!(active(&w), "c");
        assert_eq!(w.close_active(), ["c"]);
        assert_eq!(active(&w), "b");
        w.focus_dir(Dir::Left);
        assert_eq!(active(&w), "a");
        assert_eq!(w.close_active(), ["a"]);
        assert_eq!(active(&w), "b"); // closed the leftmost: focus goes to the one on its right
        assert_eq!(w.close_active(), ["b"]);
        assert!(w.tabs.is_empty());
    }

    #[test]
    fn move_between_tabs() {
        let mut w = ws(&[&["a", "b"], &["c"]]);
        w.select_tab(0);
        w.move_active_to_tab(1);
        assert_eq!(names(&w, 0), ["a"]);
        assert_eq!(names(&w, 1), ["c", "b"]);
        assert_eq!((w.active_tab, active(&w)), (1, "b"));

        // Only pane moved away: the original tab disappears, index adjusted
        w.select_tab(0);
        w.move_active_to_tab(1);
        assert_eq!(w.tabs.len(), 1);
        assert_eq!(names(&w, 0), ["c", "b", "a"]); // lands to the right of the target tab's current pane (b)
        assert_eq!(active(&w), "a");
    }

    #[test]
    fn move_to_new_tab_and_adjacent() {
        let mut w = ws(&[&["a", "b"], &["c"]]);
        w.select_tab(0);
        w.move_active_to_new_tab();
        assert_eq!(w.tabs.len(), 3);
        assert_eq!((names(&w, 0), names(&w, 1)), (vec!["a"], vec!["b"]));
        assert_eq!(w.active_tab, 1);
        w.move_active_to_new_tab(); // no splits: no-op
        assert_eq!(w.tabs.len(), 3);
        w.move_active_adjacent(-1); // b returns to the first tab
        assert_eq!(names(&w, 0), ["a", "b"]);
        assert_eq!(w.tabs.len(), 2);
    }

    #[test]
    fn retain_prunes_and_drops_empty_tabs() {
        let mut w = ws(&[&["a", "b"], &["c"]]);
        let removed = w.retain(|p| *p != "b" && *p != "c");
        assert_eq!(removed.len(), 2);
        assert_eq!(w.tabs.len(), 1);
        assert_eq!(names(&w, 0), ["a"]);
        assert_eq!(active(&w), "a");
        assert_eq!(w.active_tab, 0);
    }

    #[test]
    fn zoom_follows_focus_and_layout() {
        let mut w = ws(&[&["a", "b"]]);
        let r = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 100.0));
        w.toggle_zoom();
        let tab = &w.tabs[0];
        assert!(tab.is_zoomed());
        assert_eq!(tab.visible_frames(r, 1.0), vec![(tab.active, r)]);
        w.focus_pane(tab.active); // clicked the same pane: not restored
        assert!(w.tabs[0].is_zoomed());
        w.focus_dir(Dir::Left); // focus change: restored
        assert!(!w.tabs[0].is_zoomed());
        assert_eq!(w.tabs[0].visible_frames(r, 1.0).len(), 2);
        w.toggle_zoom();
        w.split_active("c", Axis::Vertical); // layout change: restored
        assert!(!w.tabs[0].is_zoomed());
        let mut single = ws(&[&["x"]]);
        single.toggle_zoom(); // no splits: no zoom
        assert!(!single.tabs[0].zoomed);
    }

    #[test]
    fn cycle_and_click_focus() {
        let mut w = ws(&[&["a"], &["b", "c"], &["d"]]);
        w.cycle_tab(1);
        assert_eq!(w.active_tab, 0);
        w.cycle_tab(-1);
        assert_eq!(w.active_tab, 2);
        let b = *w.panes.iter().find(|(_, p)| **p == "b").unwrap().0;
        w.focus_pane(b);
        assert_eq!((w.active_tab, active(&w)), (1, "b"));
    }
}
