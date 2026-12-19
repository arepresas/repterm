use egui::{Context, FontId};

use crate::types::Size;

#[derive(Debug, Clone)]
pub struct FontSettings {
    pub font_type: FontId,
    /// Multiplier applied to the measured row height.
    pub line_height: f32,
    /// Shape contiguous text runs so the font can use ligatures.
    pub ligatures: bool,
}

impl Default for FontSettings {
    fn default() -> Self {
        Self {
            font_type: FontId::monospace(14.0),
            line_height: 1.0,
            ligatures: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TerminalFont {
    font_type: FontId,
    line_height: f32,
    ligatures: bool,
}

impl Default for TerminalFont {
    fn default() -> Self {
        Self {
            font_type: FontSettings::default().font_type,
            line_height: 1.0,
            ligatures: false,
        }
    }
}

impl TerminalFont {
    pub fn new(settings: FontSettings) -> Self {
        Self {
            font_type: settings.font_type,
            line_height: settings.line_height.max(0.5),
            ligatures: settings.ligatures,
        }
    }

    pub fn font_type(&self) -> FontId {
        self.font_type.clone()
    }

    pub fn ligatures(&self) -> bool {
        self.ligatures
    }

    pub fn font_measure(&self, ctx: &Context) -> Size {
        let (width, height) = ctx.fonts_mut(|f| {
            (
                f.glyph_width(&self.font_type, 'm'),
                f.row_height(&self.font_type) * self.line_height,
            )
        });

        Size::new(width, height)
    }
}
