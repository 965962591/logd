//! Proportional sizing for the two cases Kit leaves at preferred pixels:
//! outer docks and splits with a hidden sibling. Fully visible splits are
//! already proportional in Kit; leave their layout and drag handling alone.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{px, App, Pixels, Size, WeakEntity, Window};
use gpui_kit::base::PANEL_MIN_SIZE;
use gpui_kit::component::dock::{DockArea, DockPlacement, NodeId, PaneNode, PaneRef, PanelState};

const EDGES: [DockPlacement; 3] = [
    DockPlacement::Left,
    DockPlacement::Right,
    DockPlacement::Bottom,
];
const REGIONS: [DockPlacement; 4] = [
    DockPlacement::Center,
    DockPlacement::Left,
    DockPlacement::Right,
    DockPlacement::Bottom,
];

pub(super) struct DockProportions {
    area: WeakEntity<DockArea>,
    area_size: Cell<Size<Pixels>>,
    edges: RefCell<[Option<EdgeShare>; 3]>,
    measured_splits: RefCell<HashMap<NodeId, Pixels>>,
    split_shares: RefCell<HashMap<NodeId, SplitShare>>,
}

#[derive(Clone, Copy)]
struct EdgeShare {
    ratio: f32,
    applied: Pixels,
}

struct SplitShare {
    visible: Vec<bool>,
    reference: Vec<Pixels>,
    applied: Vec<Option<Pixels>>,
}

impl DockProportions {
    pub(super) fn new(area: WeakEntity<DockArea>) -> Self {
        Self {
            area,
            area_size: Cell::default(),
            edges: RefCell::default(),
            measured_splits: RefCell::default(),
            split_shares: RefCell::default(),
        }
    }

    // Measure on the UI thread; apply after prepaint, not during layout. Zero
    // sizes (e.g. minimization) must not replace the last usable reference.
    pub(super) fn measure_area(
        self: &Rc<Self>,
        size: Size<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        // Loads, docking and undocking can retire node ids. Do not retain
        // measurements for them as layouts change over a long session.
        if self.measured_splits.borrow().len() >= 32 {
            if let Some(area) = self.area.upgrade() {
                let area = area.read(cx);
                let live = |id| {
                    REGIONS.into_iter().any(|region| {
                        area.layout(region)
                            .is_some_and(|tree| tree.find_node(id).is_some())
                    })
                };
                self.measured_splits.borrow_mut().retain(|&id, _| live(id));
                self.split_shares.borrow_mut().retain(|&id, _| live(id));
            }
        }
        if size.width <= px(0.) || size.height <= px(0.) {
            return;
        }
        let previous = self.area_size.replace(size);
        if previous == size || previous.width <= px(0.) || previous.height <= px(0.) {
            return;
        }
        let this = self.clone();
        window.defer(cx, move |window, cx| {
            if this.area_size.get() != size {
                return;
            }
            let _ = this.area.update(cx, |dock, cx| {
                let mut edges = this.edges.borrow_mut();
                let mut desired = [None; 3];
                for (i, placement) in EDGES.into_iter().enumerate() {
                    let Some(current) = dock.dock_size(placement) else {
                        edges[i] = None;
                        continue;
                    };
                    let (old, new) = if i == 2 {
                        (previous.height, size.height)
                    } else {
                        (previous.width, size.width)
                    };
                    if old != new {
                        desired[i] =
                            Some(px(new.as_f32() * edge_ratio(&mut edges[i], current, old)));
                    }
                }

                let minimum = dock.center_min_size();
                let sides = [0, 1].map(|i| desired[i].filter(|_| dock.is_dock_open(EDGES[i])));
                let fitted = fit_extents(sides, size.width - minimum.width);
                for i in 0..2 {
                    desired[i] = fitted[i].or(desired[i].map(|size| size.max(PANEL_MIN_SIZE)));
                }
                if let Some(bottom) = desired[2].as_mut() {
                    *bottom = (*bottom).clamp(
                        PANEL_MIN_SIZE,
                        (size.height - minimum.height).max(PANEL_MIN_SIZE),
                    );
                }
                for (i, value) in desired.into_iter().enumerate() {
                    if let Some(value) = value {
                        edges[i].as_mut().unwrap().applied = value;
                        dock.set_dock_size(EDGES[i], value, window, cx);
                    }
                }
            });
        });
    }

    // Only react when the split's own available extent changes. For nested
    // splits this is the parent slot's extent, not the whole window's.
    pub(super) fn measure_split(
        self: &Rc<Self>,
        node: NodeId,
        extent: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) {
        if extent <= px(0.) {
            return;
        }
        let previous = self.measured_splits.borrow_mut().insert(node, extent);
        let Some(previous) = previous.filter(|&old| old != extent) else {
            return;
        };
        let this = self.clone();
        window.defer(cx, move |window, cx| {
            if this.measured_splits.borrow().get(&node) != Some(&extent) {
                return;
            }
            let _ = this.area.update(cx, |dock, cx| {
                if let Some(sizes) = this.resize_hidden_split(dock, node, previous, extent, cx) {
                    dock.set_split_sizes(node, sizes, window, cx);
                }
            });
        });
    }

    fn resize_hidden_split(
        &self,
        dock: &DockArea,
        id: NodeId,
        previous: Pixels,
        extent: Pixels,
        cx: &App,
    ) -> Option<Vec<Pixels>> {
        let (region, root, node) = REGIONS.into_iter().find_map(|region| {
            let tree = dock.layout(region)?;
            Some((region, tree.root(), tree.find_node(id)?))
        })?;
        let PaneRef::Split {
            children, sizes, ..
        } = node.kind()
        else {
            return None;
        };
        let visible = children
            .iter()
            .map(|child| node_visible(dock, child, cx))
            .collect::<Vec<_>>();
        let count = visible.iter().filter(|&&open| open).count();
        let mut shares = self.split_shares.borrow_mut();
        if count < 2 || count == children.len() {
            shares.remove(&id);
            return None;
        }
        if !shares
            .get(&id)
            .is_some_and(|share| share.visible == visible && share.applied == sizes)
        {
            let snapshot = dock.dump(cx);
            let state = match region {
                DockPlacement::Center => &snapshot.center,
                DockPlacement::Left => snapshot.left_dock.as_ref()?.panel(),
                DockPlacement::Right => snapshot.right_dock.as_ref()?.panel(),
                DockPlacement::Bottom => snapshot.bottom_dock.as_ref()?.panel(),
            };
            let preferred = state_of_node(root, state, id)?.info.sizes()?;
            shares.insert(
                id,
                SplitShare {
                    reference: split_weights(preferred, &visible, previous, 1.)?,
                    visible,
                    applied: sizes.to_vec(),
                },
            );
        }
        let share = shares.get_mut(&id)?;
        let total = share
            .reference
            .iter()
            .copied()
            .fold(px(0.), |sum, size| sum + size);
        let sizes = split_weights(&share.reference, &share.visible, extent, extent / total)?;
        share.applied = sizes.iter().copied().map(Some).collect();
        Some(sizes)
    }
}

fn node_visible(dock: &DockArea, node: &PaneNode, cx: &App) -> bool {
    match node.kind() {
        PaneRef::Split { children, .. } => {
            children.iter().any(|child| node_visible(dock, child, cx))
        }
        PaneRef::Tabs { panels, .. } => panels
            .iter()
            .any(|&id| dock.panel(id).is_some_and(|panel| panel.visible(cx))),
    }
}

fn state_of_node<'a>(node: &PaneNode, state: &'a PanelState, id: NodeId) -> Option<&'a PanelState> {
    if node.id() == id {
        return Some(state);
    }
    let PaneRef::Split { children, .. } = node.kind() else {
        return None;
    };
    children
        .iter()
        .zip(&state.children)
        .find_map(|(child, state)| state_of_node(child, state, id))
}

fn edge_ratio(share: &mut Option<EdgeShare>, current: Pixels, old_extent: Pixels) -> f32 {
    if let Some(share) = share.filter(|share| share.applied == current) {
        return share.ratio;
    }
    let ratio = current / old_extent;
    *share = Some(EdgeShare {
        ratio,
        applied: current,
    });
    ratio
}

fn fit_extents<const N: usize>(
    desired: [Option<Pixels>; N],
    available: Pixels,
) -> [Option<Pixels>; N] {
    let minimum = PANEL_MIN_SIZE * desired.iter().flatten().count() as f32;
    let extra = (available - minimum).max(px(0.));
    let wanted = desired.iter().flatten().fold(px(0.), |sum, &size| {
        sum + (size - PANEL_MIN_SIZE).max(px(0.))
    });
    let scale = if wanted > extra { extra / wanted } else { 1. };
    desired
        .map(|size| size.map(|size| PANEL_MIN_SIZE + (size - PANEL_MIN_SIZE).max(px(0.)) * scale))
}

// Kit gives the last visible slot the hidden siblings' spare space. Encode
// weights totalling the split extent so that space stays assigned to the
// same slot when the container is resized. Prefer keeping hidden sizes,
// but limit them if they would make the last slot's preferred size negative.
fn split_weights(
    preferred: &[Pixels],
    visible: &[bool],
    extent: Pixels,
    scale: f32,
) -> Option<Vec<Pixels>> {
    let last = visible.iter().rposition(|&open| open)?;
    if preferred.len() != visible.len() || extent <= px(0.) || !scale.is_finite() {
        return None;
    }
    let mut weights = preferred.to_vec();
    let visible_count = visible.iter().filter(|&&open| open).count();
    let min = PANEL_MIN_SIZE.min(extent / visible_count as f32);
    for (i, size) in weights.iter_mut().enumerate() {
        *size = (*size * scale).max(if visible[i] && i != last { min } else { px(0.) });
    }
    let rigid = weights
        .iter()
        .enumerate()
        .filter(|&(i, _)| visible[i] && i != last)
        .fold(px(0.), |sum, (_, &size)| sum + size);
    if rigid > extent - min {
        let fixed_min = min * (visible_count - 1) as f32;
        let scale = if rigid > fixed_min {
            (extent - min - fixed_min).max(px(0.)) / (rigid - fixed_min)
        } else {
            0.
        };
        for (_, size) in weights
            .iter_mut()
            .enumerate()
            .filter(|(i, _)| visible[*i] && *i != last)
        {
            *size = min + (*size - min) * scale;
        }
    }
    let rigid = weights
        .iter()
        .enumerate()
        .filter(|&(i, _)| visible[i] && i != last)
        .fold(px(0.), |sum, (_, &size)| sum + size);
    let hidden = weights
        .iter()
        .zip(visible)
        .filter(|(_, open)| !**open)
        .fold(px(0.), |sum, (&size, _)| sum + size);
    let room = (extent - rigid).max(px(0.));
    // A serialized zero means "no size" in Kit. Keep a positive basis.
    let max_hidden = (room - px(1.)).max(px(0.));
    if hidden > max_hidden {
        for (size, &open) in weights.iter_mut().zip(visible) {
            if !open {
                *size = *size * (max_hidden / hidden);
            }
        }
    }
    weights[last] = room - hidden.min(max_hidden);
    Some(weights)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_proportion_survives_a_minimum_and_respects_a_manual_drag() {
        let mut share = None;
        assert_eq!(edge_ratio(&mut share, px(300.), px(1000.)), 0.3);
        share.as_mut().unwrap().applied = px(200.);
        assert_eq!(edge_ratio(&mut share, px(200.), px(500.)), 0.3);
        assert_eq!(edge_ratio(&mut share, px(250.), px(500.)), 0.5);
    }

    #[test]
    fn two_side_docks_leave_room_for_the_center() {
        let available = PANEL_MIN_SIZE * 3.;
        let actual = fit_extents([Some(available), Some(available)], available);
        assert_eq!(actual, [Some(available / 2.), Some(available / 2.)]);
        assert_eq!(
            fit_extents([None, Some(px(300.))], px(1000.)),
            [None, Some(px(300.))]
        );
    }

    #[test]
    fn hidden_split_keeps_the_painted_ratio_in_both_directions() {
        let visible = [true, false, true];
        let original =
            split_weights(&[px(400.), px(200.), px(100.)], &visible, px(1000.), 1.).unwrap();
        assert_eq!(original, [px(400.), px(200.), px(400.)]);
        for (extent, scale) in [(px(1500.), 1.5), (px(800.), 0.8), (px(1000.), 1.)] {
            let resized = split_weights(&original, &visible, extent, scale).unwrap();
            assert_eq!(
                resized,
                original
                    .iter()
                    .map(|size| *size * scale)
                    .collect::<Vec<_>>()
            );
            assert_eq!(extent - resized[0], px(600.) * scale);
        }
    }

    #[test]
    fn a_tight_hidden_split_reserves_usable_visible_slots() {
        let extent = PANEL_MIN_SIZE * 2.5;
        let weights = split_weights(
            &[px(700.), px(400.), px(100.)],
            &[true, false, true],
            extent,
            0.5,
        )
        .unwrap();
        assert_eq!(extent - weights[0], PANEL_MIN_SIZE);
        assert!(weights[2] > px(0.));
        assert_eq!(
            weights.iter().copied().fold(px(0.), |sum, size| sum + size),
            extent
        );
    }
}
