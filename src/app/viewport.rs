//! Shared viewport-clamp helpers for floating egui surfaces.
//!
//! Every window, modal, and anchored palette keeps the same 16-point margin
//! from the available content rect (matching the Settings window). Sizes are
//! computed in egui points, so UI scaling shrinks the logical viewport and the
//! same math keeps dialogs inside it.

use egui::{Context, Rect, Vec2, Window};

pub(super) const VIEWPORT_MARGIN: f32 = 16.0;
/// Space reserved for a modal popup's frame margin.
pub(super) const MODAL_FRAME_ALLOWANCE: f32 = 16.0;
/// Space reserved for a modal's separator and wrapped action row so primary
/// buttons stay visible while the body scrolls on short viewports.
pub(super) const MODAL_FOOTER_ALLOWANCE: f32 = 88.0;

pub(super) fn max_size(ctx: &Context) -> Vec2 {
    max_size_in(ctx.content_rect())
}

pub(super) fn max_size_in(viewport: Rect) -> Vec2 {
    egui::vec2(
        (viewport.width() - VIEWPORT_MARGIN).max(1.0),
        (viewport.height() - VIEWPORT_MARGIN).max(1.0),
    )
}

/// Clamp a designed size to the viewport margin (never below one point).
pub(super) fn fit_size(ctx: &Context, desired: impl Into<Vec2>) -> Vec2 {
    fit_size_in(desired.into(), max_size(ctx))
}

pub(super) fn fit_size_in(desired: Vec2, max: Vec2) -> Vec2 {
    egui::vec2(desired.x.min(max.x).max(1.0), desired.y.min(max.y).max(1.0))
}

/// Constrain a resizable window's default and minimum sizes to the viewport so
/// neither can force the window off-screen at small sizes.
pub(super) fn fit_window<'a>(
    window: Window<'a>,
    ctx: &Context,
    default_size: impl Into<Vec2>,
    min_size: impl Into<Vec2>,
) -> Window<'a> {
    let max = max_size(ctx);
    let default = fit_size_in(default_size.into(), max);
    let requested_min = min_size.into();
    let min = egui::vec2(
        requested_min.x.min(default.x).max(1.0),
        requested_min.y.min(default.y).max(1.0),
    );
    window
        .default_size(default)
        .min_size(min)
        .max_size(max)
        .constrain_to(ctx.content_rect())
}

/// Constrain a fixed-size anchored window (palette, branch picker) so its
/// designed size shrinks with the viewport instead of overflowing.
pub(super) fn fit_fixed_window<'a>(
    window: Window<'a>,
    ctx: &Context,
    designed_size: impl Into<Vec2>,
) -> Window<'a> {
    let size = fit_size(ctx, designed_size);
    window.fixed_size(size).constrain_to(ctx.content_rect())
}

/// Viewport-fitted modal geometry. The body scrolls inside `body_max_height`
/// while the footer action row stays fixed and visible.
#[derive(Clone, Copy, Debug)]
pub(super) struct ModalLayout {
    width: f32,
    body_max_height: f32,
}

impl ModalLayout {
    pub(super) fn new(ctx: &Context, designed_width: f32) -> Self {
        Self::from_viewport(ctx.content_rect(), designed_width)
    }

    pub(super) fn from_viewport(viewport: Rect, designed_width: f32) -> Self {
        let max = max_size_in(viewport);
        let width = designed_width
            .min((max.x - MODAL_FRAME_ALLOWANCE).max(1.0))
            .max(1.0);
        let body_max_height = (max.y - MODAL_FRAME_ALLOWANCE - MODAL_FOOTER_ALLOWANCE).max(1.0);
        Self {
            width,
            body_max_height,
        }
    }

    pub(super) fn begin(&self, ui: &mut egui::Ui) {
        ui.set_width(self.width);
    }

    pub(super) fn body<R>(
        &self,
        ui: &mut egui::Ui,
        id_salt: impl std::hash::Hash + std::fmt::Debug,
        add: impl FnOnce(&mut egui::Ui) -> R,
    ) -> R {
        egui::ScrollArea::vertical()
            .id_salt(id_salt)
            .max_height(self.body_max_height)
            .auto_shrink([false, true])
            .show(ui, add)
            .inner
    }

    pub(super) fn footer(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
        ui.separator();
        ui.horizontal_wrapped(add);
    }
}

/// A label/value row that wraps long monospace values inside narrow dialogs
/// instead of extending past the modal edge.
pub(super) fn field_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.strong(label);
        ui.add(
            egui::Label::new(egui::RichText::new(value).monospace())
                .wrap()
                .selectable(true),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewport(width: f32, height: f32) -> Rect {
        Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height))
    }

    #[test]
    fn max_size_keeps_the_shared_viewport_margin() {
        let max = max_size_in(viewport(320.0, 240.0));
        assert_eq!(max, egui::vec2(304.0, 224.0));
        assert_eq!(max_size_in(viewport(10.0, 10.0)), egui::vec2(1.0, 1.0));
    }

    #[test]
    fn fit_size_clamps_designed_sizes_at_small_viewports() {
        let small = viewport(320.0, 240.0);
        let max = max_size_in(small);
        assert_eq!(
            fit_size_in(egui::vec2(620.0, 420.0), max),
            egui::vec2(304.0, 224.0)
        );
        assert_eq!(
            fit_size_in(egui::vec2(360.0, 320.0), max),
            egui::vec2(304.0, 224.0)
        );

        let large = viewport(1440.0, 900.0);
        let large_max = max_size_in(large);
        assert_eq!(
            fit_size_in(egui::vec2(620.0, 420.0), large_max),
            egui::vec2(620.0, 420.0)
        );
    }

    #[test]
    fn modal_layout_shrinks_for_small_and_short_viewports() {
        let small = ModalLayout::from_viewport(viewport(320.0, 240.0), 420.0);
        assert!(small.width <= 304.0 - MODAL_FRAME_ALLOWANCE + 0.01);
        assert!(small.body_max_height < 224.0);
        assert!(small.body_max_height >= 1.0);

        let tiny = ModalLayout::from_viewport(viewport(40.0, 30.0), 640.0);
        assert!(tiny.width >= 1.0);
        assert!(tiny.body_max_height >= 1.0);

        let large = ModalLayout::from_viewport(viewport(1440.0, 900.0), 420.0);
        assert_eq!(large.width, 420.0);
    }

    #[test]
    fn rendered_fixed_window_fits_small_viewport() {
        let ctx = Context::default();
        let viewport = viewport(320.0, 240.0);
        let mut window_rect = None;

        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            };
            let output = ctx.run_pass(input, |ctx| {
                if let Some(response) = fit_fixed_window(
                    Window::new("Palette")
                        .title_bar(false)
                        .collapsible(false)
                        .resizable(false)
                        .anchor(egui::Align2::CENTER_TOP, [0.0, 56.0]),
                    ctx,
                    [620.0, 420.0],
                )
                .show(ctx, |ui| {
                    let mut query = String::new();
                    ui.add(
                        egui::TextEdit::singleline(&mut query)
                            .hint_text("Search branches…")
                            .desired_width(f32::INFINITY),
                    );
                    ui.separator();
                    egui::ScrollArea::both()
                        .id_salt("viewport-test-branch-list")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for row in 0..80 {
                                ui.label(format!("Branch {row}"));
                            }
                        });
                }) {
                    window_rect = Some(response.response.rect);
                }
            });
            output.drop_without_applying_deltas();
        }

        let window = window_rect.expect("window rect was recorded");
        assert!(
            viewport.contains_rect(window),
            "window {window:?} must fit inside viewport {viewport:?}"
        );
    }

    #[test]
    fn rendered_resizable_window_with_panels_and_inner_scroll_fits_viewport() {
        let ctx = Context::default();
        let viewport = viewport(320.0, 240.0);
        let mut window_rect = None;
        let mut footer_rect = None;

        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            };
            let output = ctx.run_pass(input, |ctx| {
                if let Some(response) = fit_window(
                    Window::new("Settings").resizable(true),
                    ctx,
                    [560.0, 680.0],
                    [460.0, 200.0],
                )
                .show(ctx, |ui| {
                    egui::Panel::bottom("viewport-test-resizable-footer")
                        .frame(egui::Frame::NONE)
                        .show(ui, |ui| {
                            footer_rect = Some(ui.button("Close").rect);
                        });
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("viewport-test-resizable-body")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    for row in 0..80 {
                                        ui.label(format!("Field {row}"));
                                    }
                                });
                        });
                }) {
                    window_rect = Some(response.response.rect);
                }
            });
            output.drop_without_applying_deltas();
        }

        let window = window_rect.expect("window rect was recorded");
        let footer = footer_rect.expect("footer was recorded");
        assert!(
            viewport.contains_rect(window),
            "window {window:?} must fit inside viewport {viewport:?}"
        );
        assert!(
            window.contains_rect(footer),
            "footer {footer:?} must stay inside window {window:?}"
        );
    }

    #[test]
    fn rendered_fixed_window_with_panels_and_inner_scroll_fits_viewport() {
        let ctx = Context::default();
        let viewport = viewport(320.0, 240.0);
        let mut window_rect = None;
        let mut footer_rect = None;

        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            };
            let output = ctx.run_pass(input, |ctx| {
                if let Some(response) = fit_fixed_window(
                    Window::new("Palette")
                        .title_bar(false)
                        .collapsible(false)
                        .resizable(false)
                        .anchor(egui::Align2::CENTER_TOP, [0.0, 56.0]),
                    ctx,
                    [620.0, 420.0],
                )
                .show(ctx, |ui| {
                    egui::Panel::bottom("viewport-test-fixed-footer")
                        .frame(egui::Frame::NONE)
                        .show(ui, |ui| {
                            footer_rect = Some(ui.weak("Enter runs · Esc closes").rect);
                        });
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ui, |ui| {
                            egui::ScrollArea::both()
                                .id_salt("viewport-test-fixed-body")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    for row in 0..80 {
                                        ui.label(format!("Row {row}"));
                                    }
                                });
                        });
                }) {
                    window_rect = Some(response.response.rect);
                }
            });
            output.drop_without_applying_deltas();
        }

        let window = window_rect.expect("window rect was recorded");
        let footer = footer_rect.expect("footer was recorded");
        assert!(
            viewport.contains_rect(window),
            "window {window:?} must fit inside viewport {viewport:?}"
        );
        assert!(
            window.contains_rect(footer),
            "footer {footer:?} must stay inside window {window:?}"
        );
    }

    #[test]
    fn rendered_modal_body_scrolls_and_footer_stays_visible() {
        let ctx = Context::default();
        let viewport = viewport(320.0, 240.0);
        let mut modal_rect = None;
        let mut action_rect = None;

        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            };
            let output = ctx.run_pass(input, |ctx| {
                let layout = ModalLayout::new(ctx, 420.0);
                let modal = egui::Modal::new(egui::Id::unique("test-modal")).show(ctx, |ui| {
                    layout.begin(ui);
                    layout.body(ui, "test-modal-body", |ui| {
                        for row in 0..40 {
                            ui.label(format!("Field {row}"));
                        }
                    });
                    ModalLayout::footer(ui, |ui| {
                        action_rect = Some(ui.button("Run").rect);
                    });
                });
                modal_rect = Some(modal.response.rect);
            });
            output.drop_without_applying_deltas();
        }

        let modal = modal_rect.expect("modal rect was recorded");
        let action = action_rect.expect("action rect was recorded");
        assert!(
            viewport.contains_rect(modal),
            "modal {modal:?} must fit inside viewport {viewport:?}"
        );
        assert!(
            modal.contains_rect(action),
            "action row {action:?} must stay inside modal {modal:?}"
        );
    }
}
