use super::{is_link_modifier, pointer_grid_point, GridPoint};
use crate::tabs::{PaneTree, SplitAxis, PANE_GAP};

#[test]
fn pointer_grid_point_rejects_zero_cells_and_out_of_bounds() {
    let rect = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(100.0, 50.0));
    let inside = egui::pos2(20.0, 30.0);
    assert_eq!(pointer_grid_point(rect, inside, 0.0, 10.0, 0), None);
    assert_eq!(pointer_grid_point(rect, inside, 10.0, 0.0, 0), None);
    for pointer in [
        egui::pos2(9.0, 30.0),
        egui::pos2(20.0, 19.0),
        egui::pos2(110.0, 30.0),
        egui::pos2(20.0, 70.0),
    ] {
        assert_eq!(pointer_grid_point(rect, pointer, 10.0, 10.0, 0), None);
    }
}

#[test]
fn pointer_grid_point_maps_cells_and_display_offset() {
    let rect = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(100.0, 50.0));
    let pointer = egui::pos2(25.0, 35.0);
    assert_eq!(
        pointer_grid_point(rect, pointer, 10.0, 10.0, 0),
        Some(GridPoint {
            row: 1,
            column: 1,
            grid_line: 1,
        })
    );
    assert_eq!(
        pointer_grid_point(rect, pointer, 10.0, 10.0, 3),
        Some(GridPoint {
            row: 1,
            column: 1,
            grid_line: -2,
        })
    );
}

#[test]
fn link_modifier_requires_command_without_shift_or_alt() {
    assert!(is_link_modifier(egui::Modifiers::COMMAND));
    assert!(!is_link_modifier(
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT
    ));
    assert!(!is_link_modifier(
        egui::Modifiers::COMMAND | egui::Modifiers::ALT
    ));
    assert!(!is_link_modifier(egui::Modifiers::CTRL));
}

#[test]
fn pane_tree_splits_evenly_by_axis_and_keeps_single_pane_full_size() {
    let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(100.0, 50.0));
    let single = PaneTree::pane(0);
    assert_eq!(single.rects(area, PANE_GAP), vec![(0, area)]);

    let vertical = PaneTree::split(
        SplitAxis::Vertical,
        0.5,
        PaneTree::pane(0),
        PaneTree::pane(1),
    );
    let rects = vertical.rects(area, PANE_GAP);
    let left = rects[0].1;
    let right = rects[1].1;
    assert_eq!(left.width(), 49.0);
    assert_eq!(right.min.x, left.max.x + PANE_GAP);

    let horizontal = PaneTree::split(
        SplitAxis::Horizontal,
        0.5,
        PaneTree::pane(0),
        PaneTree::pane(1),
    );
    let rects = horizontal.rects(area, PANE_GAP);
    let top = rects[0].1;
    let bottom = rects[1].1;
    assert_eq!(top.height(), 24.0);
    assert_eq!(bottom.min.y, top.max.y + PANE_GAP);
}
