use super::SplitAxis;
use egui::{pos2, vec2, Rect};
use serde::{Deserialize, Serialize};

/// Smallest size a pane may be resized to along the split axis.
pub const MIN_PANE_WIDTH: f32 = 80.0;
pub const MIN_PANE_HEIGHT: f32 = 40.0;
/// Gap between sibling panes and the hit/paint width of a draggable divider.
pub const PANE_GAP: f32 = 2.0;

/// Binary split tree for one tab. Leaves store indices into the tab's flat
/// `panes` vector, so `Tabs` keeps its existing pane lookup code while the
/// visible layout supports mixed orientations and independent divider ratios.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum PaneTree {
    Pane {
        pane: usize,
    },
    Split {
        axis: SplitAxis,
        /// Share of the usable space (after subtracting the gap) given to
        /// `first`. Bounds are enforced during resize and restore.
        ratio: f32,
        first: Box<PaneTree>,
        second: Box<PaneTree>,
    },
}

impl Default for PaneTree {
    fn default() -> Self {
        Self::Pane { pane: 0 }
    }
}

impl PaneTree {
    pub fn pane(pane: usize) -> Self {
        Self::Pane { pane }
    }

    pub fn split(axis: SplitAxis, ratio: f32, first: Self, second: Self) -> Self {
        Self::Split {
            axis,
            ratio,
            first: Box::new(first),
            second: Box::new(second),
        }
    }

    /// Builds the legacy single-axis layout: `pane_count` panes split evenly
    /// along `axis`, preserving pane index order. Used by v1 session migration
    /// and as a fallback for malformed saved trees.
    pub fn even_split(axis: SplitAxis, pane_count: usize) -> Self {
        match pane_count {
            0 => Self::default(),
            1 => Self::pane(0),
            count => even_split_range(axis, 0, count),
        }
    }

    pub fn pane_count(&self) -> usize {
        match self {
            Self::Pane { .. } => 1,
            Self::Split { first, second, .. } => first.pane_count() + second.pane_count(),
        }
    }

    /// Pane indices in visual tree order. Leaf order and flat pane order can
    /// differ after a split is inserted around an older pane.
    pub fn pane_indices(&self) -> Vec<usize> {
        let mut indices = Vec::new();
        self.collect_pane_indices(&mut indices);
        indices
    }

    fn collect_pane_indices(&self, indices: &mut Vec<usize>) {
        match self {
            Self::Pane { pane } => indices.push(*pane),
            Self::Split { first, second, .. } => {
                first.collect_pane_indices(indices);
                second.collect_pane_indices(indices);
            }
        }
    }

    /// Splits the leaf for `target` along `axis`, placing `new_pane` after the
    /// existing pane. Returns false when either index breaks tree invariants.
    pub fn split_pane(&mut self, target: usize, new_pane: usize, axis: SplitAxis) -> bool {
        let indices = self.pane_indices();
        if target == new_pane
            || indices.iter().filter(|pane| **pane == target).count() != 1
            || indices.contains(&new_pane)
        {
            return false;
        }
        self.split_pane_unchecked(target, new_pane, axis)
    }

    fn split_pane_unchecked(&mut self, target: usize, new_pane: usize, axis: SplitAxis) -> bool {
        match self {
            Self::Pane { pane } if *pane == target => {
                let existing = *pane;
                *self = Self::split(axis, 0.5, Self::pane(existing), Self::pane(new_pane));
                true
            }
            Self::Pane { .. } => false,
            Self::Split { first, second, .. } => {
                first.split_pane_unchecked(target, new_pane, axis)
                    || second.split_pane_unchecked(target, new_pane, axis)
            }
        }
    }

    /// Removes a leaf, collapsing its parent so the sibling fills the space,
    /// and shifts higher pane indices down to match `panes.remove(index)`.
    pub fn remove_pane(&mut self, index: usize) -> bool {
        if self.pane_count() <= 1
            || self
                .pane_indices()
                .iter()
                .filter(|pane| **pane == index)
                .count()
                != 1
        {
            return false;
        }
        let mut removed = false;
        let replacement = self.remove_rec(index, &mut removed);
        if let Some(node) = replacement {
            *self = node;
        }
        removed
    }

    fn remove_rec(&self, index: usize, removed: &mut bool) -> Option<Self> {
        match self {
            Self::Pane { pane } => {
                if *pane == index {
                    *removed = true;
                    None
                } else if *pane > index {
                    Some(Self::Pane { pane: pane - 1 })
                } else {
                    Some(Self::Pane { pane: *pane })
                }
            }
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let first = first.remove_rec(index, removed);
                let second = second.remove_rec(index, removed);
                match (first, second) {
                    (Some(first), Some(second)) => Some(Self::Split {
                        axis: *axis,
                        ratio: *ratio,
                        first: Box::new(first),
                        second: Box::new(second),
                    }),
                    (Some(child), None) | (None, Some(child)) => Some(child),
                    (None, None) => None,
                }
            }
        }
    }

    /// Validates tree invariants for a tab with `pane_count` panes: every pane
    /// index appears exactly once and all split ratios are finite and between
    /// zero and one. Invalid ratios are repaired instead of rejecting the tree.
    pub fn sanitized(&self, pane_count: usize) -> Option<Self> {
        if pane_count == 0 {
            return None;
        }
        let mut seen = vec![false; pane_count];
        let tree = self.sanitized_rec(pane_count, &mut seen)?;
        seen.iter().all(|seen| *seen).then_some(tree)
    }

    fn sanitized_rec(&self, pane_count: usize, seen: &mut [bool]) -> Option<Self> {
        match self {
            Self::Pane { pane } => {
                if *pane >= pane_count || seen[*pane] {
                    return None;
                }
                seen[*pane] = true;
                Some(Self::Pane { pane: *pane })
            }
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let ratio = if ratio.is_finite() && *ratio > 0.0 && *ratio < 1.0 {
                    *ratio
                } else {
                    0.5
                };
                Some(Self::Split {
                    axis: *axis,
                    ratio,
                    first: Box::new(first.sanitized_rec(pane_count, seen)?),
                    second: Box::new(second.sanitized_rec(pane_count, seen)?),
                })
            }
        }
    }

    /// Computes each pane's rectangle as `(pane_index, rect)` in tree order.
    pub fn rects(&self, area: Rect, gap: f32) -> Vec<(usize, Rect)> {
        let mut rects = Vec::with_capacity(self.pane_count());
        self.collect_rects(area, gap, &mut rects);
        rects
    }

    fn collect_rects(&self, rect: Rect, gap: f32, rects: &mut Vec<(usize, Rect)>) {
        match self {
            Self::Pane { pane } => rects.push((*pane, rect)),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let ratio = effective_ratio(first, second, *axis, rect, gap, *ratio);
                let geometry = split_geometry(rect, *axis, ratio, gap);
                first.collect_rects(geometry.first, gap, rects);
                second.collect_rects(geometry.second, gap, rects);
            }
        }
    }

    /// Draggable dividers for every split node, including nested trees.
    pub fn dividers(&self, area: Rect, gap: f32) -> Vec<SplitDivider> {
        let mut dividers = Vec::new();
        self.collect_dividers(area, gap, &mut Vec::new(), &mut dividers);
        dividers
    }

    fn collect_dividers(
        &self,
        rect: Rect,
        gap: f32,
        path: &mut Vec<usize>,
        dividers: &mut Vec<SplitDivider>,
    ) {
        let Self::Split {
            axis,
            ratio,
            first,
            second,
        } = self
        else {
            return;
        };
        let (min_ratio, max_ratio) = ratio_bounds(first, second, *axis, rect, gap);
        let ratio = effective_ratio(first, second, *axis, rect, gap, *ratio);
        let geometry = split_geometry(rect, *axis, ratio, gap);
        dividers.push(SplitDivider {
            path: path.clone(),
            axis: *axis,
            rect,
            divider: geometry.divider,
            ratio,
            min_ratio,
            max_ratio,
        });
        path.push(0);
        first.collect_dividers(geometry.first, gap, path, dividers);
        path.pop();
        path.push(1);
        second.collect_dividers(geometry.second, gap, path, dividers);
        path.pop();
    }

    /// Updates the split at `path` with a ratio clamped so both children keep
    /// at least the minimum pane extent along the split axis.
    pub fn set_ratio_at(&mut self, path: &[usize], requested: f32, area: Rect, gap: f32) -> bool {
        self.set_ratio_rec(path, requested, area, gap).is_some()
    }

    fn set_ratio_rec(
        &mut self,
        path: &[usize],
        requested: f32,
        rect: Rect,
        gap: f32,
    ) -> Option<f32> {
        let Self::Split {
            axis,
            ratio,
            first,
            second,
        } = self
        else {
            return None;
        };
        if path.is_empty() {
            let (min_ratio, max_ratio) = ratio_bounds(first, second, *axis, rect, gap);
            let next = if requested.is_finite() {
                requested.clamp(min_ratio, max_ratio)
            } else {
                effective_ratio(first, second, *axis, rect, gap, *ratio)
            };
            *ratio = next;
            return Some(next);
        }
        let ratio = effective_ratio(first, second, *axis, rect, gap, *ratio);
        let geometry = split_geometry(rect, *axis, ratio, gap);
        match path[0] {
            0 => first.set_ratio_rec(&path[1..], requested, geometry.first, gap),
            1 => second.set_ratio_rec(&path[1..], requested, geometry.second, gap),
            _ => None,
        }
    }

    fn min_extent(&self, axis: SplitAxis, gap: f32) -> f32 {
        match self {
            Self::Pane { .. } => match axis {
                SplitAxis::Vertical => MIN_PANE_WIDTH,
                SplitAxis::Horizontal => MIN_PANE_HEIGHT,
            },
            Self::Split {
                axis: split_axis,
                first,
                second,
                ..
            } => {
                let first = first.min_extent(axis, gap);
                let second = second.min_extent(axis, gap);
                if *split_axis == axis {
                    // Same-axis children can adjust their ratios during rendering,
                    // so only their flexible minimum footprint must fit here.
                    gap + first + second
                } else {
                    first.max(second)
                }
            }
        }
    }
}

fn even_split_range(axis: SplitAxis, start: usize, len: usize) -> PaneTree {
    if len <= 1 {
        return PaneTree::pane(start);
    }
    let first_len = len / 2;
    let second_len = len - first_len;
    PaneTree::split(
        axis,
        first_len as f32 / len as f32,
        even_split_range(axis, start, first_len),
        even_split_range(axis, start + first_len, second_len),
    )
}

struct SplitGeometry {
    first: Rect,
    second: Rect,
    divider: Rect,
}

fn split_geometry(rect: Rect, axis: SplitAxis, ratio: f32, gap: f32) -> SplitGeometry {
    let ratio = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.5
    };
    match axis {
        SplitAxis::Vertical => {
            let usable = (rect.width() - gap).max(0.0);
            let first_width = usable * ratio;
            SplitGeometry {
                first: Rect::from_min_size(rect.min, vec2(first_width, rect.height())),
                second: Rect::from_min_size(
                    pos2(rect.left() + first_width + gap, rect.top()),
                    vec2((usable - first_width).max(0.0), rect.height()),
                ),
                divider: Rect::from_min_size(
                    pos2(rect.left() + first_width, rect.top()),
                    vec2(gap, rect.height()),
                ),
            }
        }
        SplitAxis::Horizontal => {
            let usable = (rect.height() - gap).max(0.0);
            let first_height = usable * ratio;
            SplitGeometry {
                first: Rect::from_min_size(rect.min, vec2(rect.width(), first_height)),
                second: Rect::from_min_size(
                    pos2(rect.left(), rect.top() + first_height + gap),
                    vec2(rect.width(), (usable - first_height).max(0.0)),
                ),
                divider: Rect::from_min_size(
                    pos2(rect.left(), rect.top() + first_height),
                    vec2(rect.width(), gap),
                ),
            }
        }
    }
}

fn effective_ratio(
    first: &PaneTree,
    second: &PaneTree,
    axis: SplitAxis,
    rect: Rect,
    gap: f32,
    ratio: f32,
) -> f32 {
    let (min_ratio, max_ratio) = ratio_bounds(first, second, axis, rect, gap);
    if ratio.is_finite() {
        ratio.clamp(min_ratio, max_ratio)
    } else {
        0.5_f32.clamp(min_ratio, max_ratio)
    }
}

fn ratio_bounds(
    first: &PaneTree,
    second: &PaneTree,
    axis: SplitAxis,
    rect: Rect,
    gap: f32,
) -> (f32, f32) {
    let extent = match axis {
        SplitAxis::Vertical => rect.width(),
        SplitAxis::Horizontal => rect.height(),
    };
    let usable = (extent - gap).max(0.0);
    let first_min = first.min_extent(axis, gap);
    let second_min = second.min_extent(axis, gap);
    let total_min = first_min + second_min;
    if usable <= total_min || total_min <= 0.0 {
        let ratio = if total_min > 0.0 {
            first_min / total_min
        } else {
            0.5
        };
        (ratio, ratio)
    } else {
        (
            (first_min / usable).clamp(0.0, 1.0),
            (1.0 - second_min / usable).clamp(0.0, 1.0),
        )
    }
}

/// Geometry and bounds for one draggable split divider.
#[derive(Clone, Debug, PartialEq)]
pub struct SplitDivider {
    /// Path from the root split to this node (0 = first child, 1 = second).
    pub path: Vec<usize>,
    pub axis: SplitAxis,
    /// Full region owned by the split node, used to map pointer positions.
    pub rect: Rect,
    /// Gap strip between the two children.
    pub divider: Rect,
    pub ratio: f32,
    pub min_ratio: f32,
    pub max_ratio: f32,
}

impl SplitDivider {
    pub fn hit_rect(&self) -> Rect {
        match self.axis {
            SplitAxis::Vertical => self.divider.expand2(vec2(4.0, 0.0)),
            SplitAxis::Horizontal => self.divider.expand2(vec2(0.0, 4.0)),
        }
    }

    /// Converts a pointer position into a ratio clamped to the split bounds.
    pub fn ratio_at(&self, pointer: egui::Pos2, gap: f32) -> f32 {
        let usable = match self.axis {
            SplitAxis::Vertical => (self.rect.width() - gap).max(0.0),
            SplitAxis::Horizontal => (self.rect.height() - gap).max(0.0),
        };
        if usable <= 0.0 {
            return (self.min_ratio + self.max_ratio) * 0.5;
        }
        let raw = match self.axis {
            SplitAxis::Vertical => (pointer.x - self.rect.left() - gap * 0.5) / usable,
            SplitAxis::Horizontal => (pointer.y - self.rect.top() - gap * 0.5) / usable,
        };
        raw.clamp(self.min_ratio, self.max_ratio)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> Rect {
        Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 200.0))
    }

    #[test]
    fn mixed_tree_invariants_hold_after_split_and_remove() {
        let mut tree = PaneTree::pane(0);
        assert!(tree.split_pane(0, 1, SplitAxis::Vertical));
        assert!(tree.split_pane(1, 2, SplitAxis::Horizontal));
        assert!(tree.split_pane(2, 3, SplitAxis::Vertical));
        assert_eq!(tree.pane_count(), 4);
        assert_eq!(tree.pane_indices(), vec![0, 1, 2, 3]);
        assert!(tree.sanitized(4).is_some());
        assert!(!tree.split_pane(99, 4, SplitAxis::Vertical));
        let unchanged = tree.clone();
        assert!(!tree.remove_pane(99));
        assert_eq!(tree, unchanged);

        // Removing the middle leaf collapses its parent and shifts later indices.
        assert!(tree.remove_pane(1));
        assert_eq!(tree.pane_count(), 3);
        let mut indices = tree.pane_indices();
        indices.sort_unstable();
        assert_eq!(indices, vec![0, 1, 2]);
        assert!(tree.sanitized(3).is_some());
        assert!(!tree.sanitized(4).is_some());
    }

    #[test]
    fn malformed_tree_is_rejected_or_repaired() {
        let duplicate = PaneTree::split(
            SplitAxis::Vertical,
            0.5,
            PaneTree::pane(0),
            PaneTree::pane(0),
        );
        assert!(duplicate.sanitized(2).is_none());

        let bad_ratio = PaneTree::split(
            SplitAxis::Horizontal,
            f32::NAN,
            PaneTree::pane(0),
            PaneTree::pane(1),
        );
        let sanitized = bad_ratio.sanitized(2).unwrap();
        assert_eq!(
            sanitized,
            PaneTree::split(
                SplitAxis::Horizontal,
                0.5,
                PaneTree::pane(0),
                PaneTree::pane(1)
            )
        );
    }

    #[test]
    fn mixed_layout_assigns_disjoint_rects() {
        let tree = PaneTree::split(
            SplitAxis::Vertical,
            0.5,
            PaneTree::pane(0),
            PaneTree::split(
                SplitAxis::Horizontal,
                0.5,
                PaneTree::pane(1),
                PaneTree::pane(2),
            ),
        );
        let rects = tree.rects(area(), PANE_GAP);
        assert_eq!(rects.len(), 3);
        // Outer vertical split: left pane is side by side with the right column.
        assert_eq!(rects[0].1.width(), (400.0 - PANE_GAP) / 2.0);
        assert_eq!(rects[0].1.height(), 200.0);
        // Inner horizontal split stacks panes 1 and 2 on the right.
        assert_eq!(rects[1].1.left(), rects[2].1.left());
        assert_eq!(rects[1].1.width(), rects[2].1.width());
        assert!((rects[1].1.height() - (200.0 - PANE_GAP) / 2.0).abs() < 0.01);
        assert_eq!(rects[2].1.top(), rects[1].1.bottom() + PANE_GAP);
        assert_eq!(tree.dividers(area(), PANE_GAP).len(), 2);
    }

    #[test]
    fn resize_bounds_clamp_each_child_to_its_min_extent() {
        let mut tree = PaneTree::split(
            SplitAxis::Vertical,
            0.5,
            PaneTree::pane(0),
            PaneTree::pane(1),
        );
        assert!(tree.set_ratio_at(&[], 0.0, area(), PANE_GAP));
        let rects = tree.rects(area(), PANE_GAP);
        assert!(rects[0].1.width() >= MIN_PANE_WIDTH - 0.01);
        let min_ratio = MIN_PANE_WIDTH / (400.0 - PANE_GAP);
        assert!((min_ratio - current_ratio(&tree)).abs() < 0.001);

        assert!(tree.set_ratio_at(&[], 1.0, area(), PANE_GAP));
        let rects = tree.rects(area(), PANE_GAP);
        assert!(rects[1].1.width() >= MIN_PANE_WIDTH - 0.01);
        assert!((current_ratio(&tree) - (1.0 - min_ratio)).abs() < 0.001);

        // Invalid ratios leave the stored ratio untouched.
        let before = current_ratio(&tree);
        assert!(tree.set_ratio_at(&[], f32::NAN, area(), PANE_GAP));
        assert_eq!(current_ratio(&tree), before);
    }

    #[test]
    fn nested_same_axis_resize_preserves_fixed_ratio_minimums() {
        let mut tree = PaneTree::split(
            SplitAxis::Vertical,
            0.5,
            PaneTree::pane(0),
            PaneTree::split(
                SplitAxis::Vertical,
                0.5,
                PaneTree::pane(1),
                PaneTree::pane(2),
            ),
        );
        let wide = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 200.0));
        assert!(tree.set_ratio_at(&[1], 0.8, wide, PANE_GAP));
        assert!(tree.set_ratio_at(&[], 0.9, wide, PANE_GAP));
        let rects = tree.rects(wide, PANE_GAP);
        for (_, rect) in rects {
            assert!(rect.width() >= MIN_PANE_WIDTH - 0.01);
        }
    }

    #[test]
    fn nested_same_axis_layout_does_not_inflate_child_minimum() {
        let mut tree = PaneTree::split(
            SplitAxis::Vertical,
            0.5,
            PaneTree::pane(0),
            PaneTree::split(
                SplitAxis::Vertical,
                0.9,
                PaneTree::pane(1),
                PaneTree::pane(2),
            ),
        );
        let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 200.0));
        assert!(tree.set_ratio_at(&[], 0.9, narrow, PANE_GAP));
        let rects = tree.rects(narrow, PANE_GAP);
        assert_eq!(rects.len(), 3);
        for (_, rect) in rects {
            assert!(rect.width() >= MIN_PANE_WIDTH - 0.01);
        }
    }

    #[test]
    fn rendering_clamps_stored_ratio_for_narrow_windows() {
        let tree = PaneTree::split(
            SplitAxis::Vertical,
            0.95,
            PaneTree::pane(0),
            PaneTree::pane(1),
        );
        let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 200.0));
        let rects = tree.rects(narrow, PANE_GAP);
        assert!(rects[0].1.width() >= MIN_PANE_WIDTH - 0.01);
        assert!(rects[1].1.width() >= MIN_PANE_WIDTH - 0.01);

        let divider = &tree.dividers(narrow, PANE_GAP)[0];
        assert!(divider.ratio < 0.95);
        assert_eq!(divider.divider.left(), rects[0].1.right());
        assert_eq!(divider.divider.right(), rects[1].1.left());
    }

    #[test]
    fn nested_resize_reserves_space_for_all_descendants() {
        let mut tree = PaneTree::split(
            SplitAxis::Vertical,
            0.5,
            PaneTree::pane(0),
            PaneTree::split(
                SplitAxis::Horizontal,
                0.5,
                PaneTree::pane(1),
                PaneTree::pane(2),
            ),
        );
        // The right column needs two stacked panes, each at least MIN_PANE_HEIGHT.
        assert!(tree.set_ratio_at(&[1], 0.999, area(), PANE_GAP));
        let rects = tree.rects(area(), PANE_GAP);
        assert!(rects[1].1.height() >= MIN_PANE_HEIGHT - 0.01);
        assert!(rects[2].1.height() >= MIN_PANE_HEIGHT - 0.01);

        // Paths select nested splits without affecting the root ratio.
        let root_ratio = current_ratio(&tree);
        assert!(tree.set_ratio_at(&[1], 0.3, area(), PANE_GAP));
        let nested_ratio = match &tree {
            PaneTree::Split { second, .. } => match second.as_ref() {
                PaneTree::Split { ratio, .. } => *ratio,
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };
        assert!((nested_ratio - 0.3).abs() < 0.001);
        assert_eq!(current_ratio(&tree), root_ratio);
    }

    #[test]
    fn divider_pointer_mapping_tracks_axis_and_clamps() {
        let tree = PaneTree::split(
            SplitAxis::Horizontal,
            0.5,
            PaneTree::pane(0),
            PaneTree::pane(1),
        );
        let divider = &tree.dividers(area(), PANE_GAP)[0];
        let center = divider.divider.center();
        assert!((divider.ratio_at(center, PANE_GAP) - 0.5).abs() < 0.001);
        assert_eq!(
            divider.ratio_at(pos2(0.0, 0.0), PANE_GAP),
            divider.min_ratio
        );
        assert_eq!(
            divider.ratio_at(pos2(0.0, 200.0), PANE_GAP),
            divider.max_ratio
        );
    }

    fn current_ratio(tree: &PaneTree) -> f32 {
        match tree {
            PaneTree::Split { ratio, .. } => *ratio,
            _ => unreachable!(),
        }
    }
}
