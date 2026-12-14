use super::{is_link_modifier, pane_rect, pointer_grid_point, GridPoint};
use crate::tabs::SplitAxis;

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
fn pane_rect_splits_evenly_by_axis() {
    let area = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(100.0, 50.0));
    assert_eq!(pane_rect(area, SplitAxis::Vertical, 0, 1), area);
    let left = pane_rect(area, SplitAxis::Vertical, 0, 2);
    let right = pane_rect(area, SplitAxis::Vertical, 1, 2);
    assert_eq!(left.width(), 49.0);
    assert_eq!(right.min.x, left.max.x + 2.0);
    let top = pane_rect(area, SplitAxis::Horizontal, 0, 2);
    let bottom = pane_rect(area, SplitAxis::Horizontal, 1, 2);
    assert_eq!(top.height(), 24.0);
    assert_eq!(bottom.min.y, top.max.y + 2.0);
}
