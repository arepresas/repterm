use super::App;
use crate::settings::CursorStyle;
use crate::theme;
use egui_term::{CursorStyle as TerminalCursorStyle, FontSettings, TerminalFont};

impl App {
    pub(super) fn apply_appearance(&mut self, ctx: &egui::Context) {
        self.theme = theme::find(&self.themes, &self.settings.theme);
        let visuals = self.theme.visuals();
        let font = egui::FontId::monospace(self.settings.font_size);
        ctx.all_styles_mut(|style| {
            style.visuals = visuals.clone();
            style
                .text_styles
                .insert(egui::TextStyle::Monospace, font.clone());
        });

        if self.applied_font.as_deref() != Some(self.settings.font_family.as_str()) {
            self.fonts.apply(ctx, &self.settings.font_family);
            self.applied_font = Some(self.settings.font_family.clone());
        }
    }

    pub(super) fn terminal_font(&self) -> TerminalFont {
        TerminalFont::new(FontSettings {
            font_type: egui::FontId::monospace(self.settings.font_size),
            line_height: self.settings.line_height,
            ligatures: self.settings.ligatures,
        })
    }

    pub(super) fn terminal_cursor(&self) -> (TerminalCursorStyle, bool) {
        let style = match self.settings.cursor_style {
            CursorStyle::Block => TerminalCursorStyle::Block,
            CursorStyle::Beam => TerminalCursorStyle::Beam,
            CursorStyle::Underline => TerminalCursorStyle::Underline,
        };
        (style, self.settings.cursor_blink)
    }
}
