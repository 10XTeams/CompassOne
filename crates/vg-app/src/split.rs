//! A tab's split layout: one terminal (leaf), or a row/column of children (branch). Branches can nest, so any arrangement can be built.
//! Pure data + pure functions; the rules match the Swift version's `SplitNode`.
//!
//! A branch gives each child a **weight**, and sizes are distributed in proportion to the weights; equal weights mean an even split. Dragging a divider only changes the weights of the two adjacent children
//! (their sum stays the same; other siblings don't move).

use egui::{pos2, Rect};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    /// Side by side (Cmd-D)
    Horizontal,
    /// Stacked top to bottom (Cmd-Shift-D)
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl Dir {
    fn axis(self) -> Axis {
        match self {
            Dir::Left | Dir::Right => Axis::Horizontal,
            Dir::Up | Dir::Down => Axis::Vertical,
        }
    }

    fn forward(self) -> bool {
        matches!(self, Dir::Right | Dir::Down)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node<Id> {
    Leaf(Id),
    /// Direction, children, and each child's weight (one per child; only the ratios matter)
    Branch(Axis, Vec<Node<Id>>, Vec<f32>),
}

/// The divider between two adjacent children; dragging it adjusts the ratio of those two children
#[derive(Debug, Clone, PartialEq)]
pub struct Divider {
    /// Which child to take at each level from the root to this branch
    pub path: Vec<usize>,
    /// The divider is between child `index` and child `index + 1`
    pub index: usize,
    pub axis: Axis,
    /// The gap itself (1 pt wide); the caller expands the mouse hit area
    pub rect: Rect,
    /// Start and end coordinates along `axis` of the two children combined (including the gap between them)
    pub span: (f32, f32),
}

/// Each pane keeps at least this many points along the drag direction, so it can't be dragged out of sight
pub const MIN_PANE: f32 = 60.0;

/// Split `rect` along `axis` into cells by weight, leaving `gap` between cells. The last cell snaps to the end to avoid gaps from floating-point error
fn slots(rect: Rect, axis: Axis, weights: &[f32], gap: f32) -> Vec<Rect> {
    let n = weights.len();
    let total: f32 = weights.iter().sum::<f32>().max(f32::EPSILON);
    let (start, end) = match axis {
        Axis::Horizontal => (rect.min.x, rect.max.x),
        Axis::Vertical => (rect.min.y, rect.max.y),
    };
    let avail = (end - start - gap * (n as f32 - 1.0)).max(0.0);
    let mut at = start;
    weights
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let to = if i + 1 == n { end } else { at + avail * w / total };
            let r = match axis {
                Axis::Horizontal => Rect::from_min_max(pos2(at, rect.min.y), pos2(to, rect.max.y)),
                Axis::Vertical => Rect::from_min_max(pos2(rect.min.x, at), pos2(rect.max.x, to)),
            };
            at = to + gap;
            r
        })
        .collect()
}

impl<Id: Copy + PartialEq> Node<Id> {
    /// An evenly split branch
    pub fn branch(axis: Axis, children: Vec<Node<Id>>) -> Node<Id> {
        let weights = vec![1.0; children.len()];
        Node::Branch(axis, children, weights)
    }

    /// All terminals, in visual order (left -> right / top -> bottom)
    pub fn leaves(&self) -> Vec<Id> {
        match self {
            Node::Leaf(id) => vec![*id],
            Node::Branch(_, children, _) => children.iter().flat_map(Node::leaves).collect(),
        }
    }

    pub fn contains(&self, id: Id) -> bool {
        self.leaves().contains(&id)
    }

    /// Each pane's position within `rect`, with `gap` between siblings (the gap shows the background, which is the divider). Same order as `leaves`
    pub fn frames(&self, rect: Rect, gap: f32) -> Vec<(Id, Rect)> {
        match self {
            Node::Leaf(id) => vec![(*id, rect)],
            Node::Branch(axis, children, weights) => slots(rect, *axis, weights, gap)
                .into_iter()
                .zip(children)
                .flat_map(|(slot, child)| child.frames(slot, gap))
                .collect(),
        }
    }

    /// All dividers (same geometry as `frames`)
    pub fn dividers(&self, rect: Rect, gap: f32) -> Vec<Divider> {
        let mut out = vec![];
        self.collect_dividers(rect, gap, &mut vec![], &mut out);
        out
    }

    fn collect_dividers(&self, rect: Rect, gap: f32, path: &mut Vec<usize>, out: &mut Vec<Divider>) {
        let Node::Branch(axis, children, weights) = self else { return };
        let slots = slots(rect, *axis, weights, gap);
        for i in 0..slots.len().saturating_sub(1) {
            let (a, b) = (slots[i], slots[i + 1]);
            let (rect, span) = match axis {
                Axis::Horizontal => {
                    (Rect::from_min_max(pos2(a.max.x, rect.min.y), pos2(b.min.x, rect.max.y)), (a.min.x, b.max.x))
                }
                Axis::Vertical => {
                    (Rect::from_min_max(pos2(rect.min.x, a.max.y), pos2(rect.max.x, b.min.y)), (a.min.y, b.max.y))
                }
            };
            out.push(Divider { path: path.clone(), index: i, axis: *axis, rect, span });
        }
        for (i, (child, slot)) in children.iter().zip(slots).enumerate() {
            path.push(i);
            child.collect_dividers(slot, gap, path, out);
            path.pop();
        }
    }

    fn weights_at_mut(&mut self, path: &[usize]) -> Option<&mut Vec<f32>> {
        let Node::Branch(_, children, weights) = self else { return None };
        match path.split_first() {
            None => Some(weights),
            Some((i, rest)) => children.get_mut(*i)?.weights_at_mut(rest),
        }
    }

    /// Drag a divider: move it to coordinate `pos` (along the divider's direction). Only changes the weights of the two children on either side, keeping their sum;
    /// both sides keep at least `MIN_PANE`; does nothing if there isn't enough space to begin with
    pub fn drag_divider(&mut self, d: &Divider, pos: f32, gap: f32) {
        let (start, end) = d.span;
        let usable = end - start - gap;
        if usable < 2.0 * MIN_PANE {
            return;
        }
        let first = (pos - gap / 2.0 - start).clamp(MIN_PANE, usable - MIN_PANE);
        let Some(w) = self.weights_at_mut(&d.path) else { return };
        if d.index + 1 >= w.len() {
            return;
        }
        let pair = w[d.index] + w[d.index + 1];
        w[d.index] = pair * first / usable;
        w[d.index + 1] = pair - w[d.index];
    }

    /// Restore an even split for the children of the branch at `path` (double-click a divider)
    pub fn equalize_at(&mut self, path: &[usize]) {
        if let Some(w) = self.weights_at_mut(path) {
            w.iter_mut().for_each(|x| *x = 1.0);
        }
    }

    /// Restore an even split for the whole tree
    pub fn equalize(&mut self) {
        if let Node::Branch(_, children, weights) = self {
            weights.iter_mut().for_each(|x| *x = 1.0);
            children.iter_mut().for_each(Node::equalize);
        }
    }

    /// Insert `new` next to `target`. Splitting again in the same direction the pane is already laid out in adds a **sibling**: pressing Cmd-D three times gives three equal parts,
    /// not a lopsided 1/2 + 1/4 + 1/4 nesting; splitting in the perpendicular direction replaces the leaf with a two-child branch, which is how grids form.
    /// Sizing: if this row is still evenly split, keep it even; if it has been dragged, the new pane takes half of `target`'s share and other siblings are unaffected.
    /// Returns unchanged if `target` isn't found.
    pub fn inserting(&self, new: Id, target: Id, axis: Axis) -> Node<Id> {
        match self {
            Node::Leaf(id) if *id == target => Node::branch(axis, vec![Node::Leaf(*id), Node::Leaf(new)]),
            Node::Leaf(_) => self.clone(),
            Node::Branch(branch_axis, children, weights) => {
                if *branch_axis == axis {
                    if let Some(i) = children.iter().position(|c| *c == Node::Leaf(target)) {
                        let mut siblings = children.clone();
                        siblings.insert(i + 1, Node::Leaf(new));
                        let mut w = weights.clone();
                        if w.iter().all(|x| *x == w[0]) {
                            w.insert(i + 1, w[0]);
                        } else {
                            w[i] /= 2.0;
                            w.insert(i + 1, w[i]);
                        }
                        return Node::Branch(*branch_axis, siblings, w);
                    }
                }
                Node::Branch(
                    *branch_axis,
                    children.iter().map(|c| c.inserting(new, target, axis)).collect(),
                    weights.clone(),
                )
            }
        }
    }

    /// Swap the positions of two panes (layout unchanged; only which pane sits in which cell changes)
    pub fn swapping(&self, a: Id, b: Id) -> Node<Id> {
        match self {
            Node::Leaf(id) if *id == a => Node::Leaf(b),
            Node::Leaf(id) if *id == b => Node::Leaf(a),
            Node::Leaf(_) => self.clone(),
            Node::Branch(axis, children, weights) => {
                Node::Branch(*axis, children.iter().map(|c| c.swapping(a, b)).collect(), weights.clone())
            }
        }
    }

    /// Remove a terminal. A branch left with only one child collapses into that child, so closing a pane never leaves an empty shell. Returns None if the subtree becomes empty.
    /// The closed pane's share goes to the immediately preceding sibling (or the next one if it was first); other siblings keep their size
    pub fn removing(&self, target: Id) -> Option<Node<Id>> {
        match self {
            Node::Leaf(id) => (*id != target).then(|| self.clone()),
            Node::Branch(axis, children, weights) => {
                let mut kept = vec![];
                let mut w: Vec<f32> = vec![];
                let mut orphan = 0.0;
                for (c, wt) in children.iter().zip(weights) {
                    match c.removing(target) {
                        Some(c) => {
                            kept.push(c);
                            w.push(*wt + orphan);
                            orphan = 0.0;
                        }
                        None => match w.last_mut() {
                            Some(prev) => *prev += *wt,
                            None => orphan = *wt,
                        },
                    }
                }
                match kept.len() {
                    0 => None,
                    1 => kept.pop(),
                    _ => Some(Node::Branch(*axis, kept, w)),
                }
            }
        }
    }

    /// The pane adjacent to `target` in direction `dir`: walk up to the nearest ancestor laid out along that direction that still has a sibling on that side,
    /// cross to the sibling, then descend to its edge facing where we came from
    pub fn neighbor(&self, target: Id, dir: Dir) -> Option<Id> {
        let path = self.chain(target)?;
        for (branch, index) in path.into_iter().rev() {
            let Node::Branch(axis, children, _) = branch else { continue };
            if *axis != dir.axis() {
                continue;
            }
            let next = if dir.forward() { index.checked_add(1) } else { index.checked_sub(1) };
            if let Some(sibling) = next.and_then(|i| children.get(i)) {
                return Some(sibling.edge_leaf(dir));
            }
        }
        None
    }

    /// The branches passed through from here to `target`, and which child is taken at each level
    fn chain(&self, target: Id) -> Option<Vec<(&Node<Id>, usize)>> {
        match self {
            Node::Leaf(id) => (*id == target).then(Vec::new),
            Node::Branch(_, children, _) => children.iter().enumerate().find_map(|(i, child)| {
                let mut rest = child.chain(target)?;
                rest.insert(0, (self, i));
                Some(rest)
            }),
        }
    }

    /// When entering an adjacent subtree, land on the pane closest to where we came from: moving left enters from the right side, and so on
    fn edge_leaf(&self, dir: Dir) -> Id {
        match self {
            Node::Leaf(id) => *id,
            Node::Branch(axis, children, _) => {
                let child = if *axis == dir.axis() && !dir.forward() {
                    children.last()
                } else {
                    children.first()
                };
                child.expect("branch has children").edge_leaf(dir)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::vec2;

    #[test]
    fn same_axis_splits_add_siblings() {
        let t = Node::Leaf(1).inserting(2, 1, Axis::Horizontal).inserting(3, 2, Axis::Horizontal);
        assert_eq!(t, Node::branch(Axis::Horizontal, vec![Node::Leaf(1), Node::Leaf(2), Node::Leaf(3)]));
        let frames = t.frames(Rect::from_min_size(pos2(0.0, 0.0), vec2(302.0, 100.0)), 1.0);
        assert_eq!(frames.len(), 3);
        assert!((frames[1].1.min.x - 101.0).abs() < 1e-3 && (frames[1].1.width() - 100.0).abs() < 1e-3);
    }

    #[test]
    fn perpendicular_split_nests() {
        let t = Node::Leaf(1).inserting(2, 1, Axis::Horizontal).inserting(3, 2, Axis::Vertical);
        assert_eq!(
            t,
            Node::branch(
                Axis::Horizontal,
                vec![Node::Leaf(1), Node::branch(Axis::Vertical, vec![Node::Leaf(2), Node::Leaf(3)])]
            )
        );
        assert_eq!(t.leaves(), vec![1, 2, 3]);
    }

    #[test]
    fn removing_collapses_single_child_branches() {
        let t = Node::Leaf(1).inserting(2, 1, Axis::Horizontal).inserting(3, 2, Axis::Vertical);
        assert_eq!(
            t.removing(3),
            Some(Node::branch(Axis::Horizontal, vec![Node::Leaf(1), Node::Leaf(2)]))
        );
        assert_eq!(t.removing(1).unwrap().removing(2), Some(Node::Leaf(3)));
        assert_eq!(Node::Leaf(1).removing(1), None);
    }

    #[test]
    fn neighbors_across_nesting() {
        // [1 | [2 / 3]]
        let t = Node::Leaf(1).inserting(2, 1, Axis::Horizontal).inserting(3, 2, Axis::Vertical);
        assert_eq!(t.neighbor(1, Dir::Right), Some(2));
        assert_eq!(t.neighbor(3, Dir::Left), Some(1));
        assert_eq!(t.neighbor(2, Dir::Down), Some(3));
        assert_eq!(t.neighbor(3, Dir::Up), Some(2));
        assert_eq!(t.neighbor(1, Dir::Left), None);
        assert_eq!(t.neighbor(1, Dir::Up), None);
        // [[1 / 2] | 3]: moving left from 3 enters the left column and lands on the first
        let t = Node::Leaf(1).inserting(3, 1, Axis::Horizontal).inserting(2, 1, Axis::Vertical);
        assert_eq!(t.neighbor(3, Dir::Left), Some(1));
        // [1 | 2 | 3]: moving right from 1 goes to 2, not skipping to 3
        let t = Node::Leaf(1).inserting(2, 1, Axis::Horizontal).inserting(3, 2, Axis::Horizontal);
        assert_eq!(t.neighbor(1, Dir::Right), Some(2));
        assert_eq!(t.neighbor(3, Dir::Left), Some(2));
    }

    fn screen(w: f32, h: f32) -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(w, h))
    }

    #[test]
    fn dragging_a_divider_moves_only_its_two_neighbours() {
        // [1 | 2 | 3], 301 wide, gap 1: 99.67 each
        let mut t = Node::Leaf(1).inserting(2, 1, Axis::Horizontal).inserting(3, 2, Axis::Horizontal);
        let r = screen(301.0, 100.0);
        let d = t.dividers(r, 1.0);
        assert_eq!(d.len(), 2);
        assert_eq!((d[0].index, d[1].index), (0, 1));
        let width3 = t.frames(r, 1.0)[2].1.width();
        // Drag the line between 1|2 to x = 120
        t.drag_divider(&d[0], 120.0, 1.0);
        let f = t.frames(r, 1.0);
        assert!((f[0].1.max.x - 119.5).abs() < 0.01, "{:?}", f[0].1);
        assert!((f[1].1.min.x - 120.5).abs() < 0.01);
        assert!((f[2].1.width() - width3).abs() < 0.01, "第三格不该动");
        // Dragged too far: clamped to the minimum size
        t.drag_divider(&t.dividers(r, 1.0)[0], -500.0, 1.0);
        assert!((t.frames(r, 1.0)[0].1.width() - MIN_PANE).abs() < 0.01);
    }

    #[test]
    fn nested_divider_paths_and_equalize() {
        // [1 | [2 / 3]]
        let mut t = Node::Leaf(1).inserting(2, 1, Axis::Horizontal).inserting(3, 2, Axis::Vertical);
        let r = screen(401.0, 201.0);
        let d = t.dividers(r, 1.0);
        assert_eq!(d.len(), 2);
        assert_eq!((d[1].path.clone(), d[1].axis), (vec![1], Axis::Vertical));
        assert!((d[1].rect.min.x - 201.0).abs() < 0.01 && (d[1].rect.max.x - 401.0).abs() < 0.01);
        t.drag_divider(&d[1], 80.0, 1.0);
        assert!((t.frames(r, 1.0)[1].1.height() - 79.5).abs() < 0.01);
        t.equalize_at(&[1]);
        assert!((t.frames(r, 1.0)[1].1.height() - 100.0).abs() < 0.01);
        t.drag_divider(&d[0], 100.0, 1.0);
        t.equalize();
        assert_eq!(t, Node::Leaf(1).inserting(2, 1, Axis::Horizontal).inserting(3, 2, Axis::Vertical));
    }

    #[test]
    fn splitting_a_resized_pane_halves_its_share() {
        let mut t = Node::Leaf(1).inserting(2, 1, Axis::Horizontal);
        let r = screen(401.0, 100.0);
        t.drag_divider(&t.dividers(r, 1.0)[0], 300.0, 1.0); // 1 takes 3/4
        let t = t.inserting(3, 1, Axis::Horizontal);
        let f = t.frames(r, 1.0);
        assert!((f[0].1.width() - f[1].1.width()).abs() < 0.01, "1 和 3 对半");
        assert!((f[2].1.width() - 100.0).abs() < 0.5, "2 不受影响:{:?}", f[2].1);
        // Close 3: its share goes back to the preceding sibling (1); 2 still doesn't move
        let t = t.removing(3).unwrap();
        let f = t.frames(r, 1.0);
        assert!((f[0].1.width() - 299.5).abs() < 0.01, "{:?}", f[0].1);
        // Close the first: its share goes to the next one
        let t = Node::Leaf(1).inserting(2, 1, Axis::Horizontal).inserting(3, 2, Axis::Horizontal).removing(1).unwrap();
        assert_eq!(t, Node::Branch(Axis::Horizontal, vec![Node::Leaf(2), Node::Leaf(3)], vec![2.0, 1.0]));
    }

    #[test]
    fn inserting_unknown_target_is_noop() {
        let t = Node::Leaf(1);
        assert_eq!(t.inserting(2, 9, Axis::Horizontal), t);
    }
}
