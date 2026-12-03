//! Built-in and user-provided color themes.
//!
//! Themes are JSON files in `~/.config/repterm/themes/*.json`. Built-in
//! themes are always available and a custom theme with the same name replaces
//! the built-in one.

use crate::settings;
use egui::{Color32, Visuals};
use egui_term::{ColorPalette, TerminalTheme};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Theme {
    pub name: String,
    pub dark: bool,
    pub accent: String,
    pub add: String,
    pub del: String,
    pub warn: String,
    pub terminal: TerminalColors,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalColors {
    pub foreground: String,
    pub background: String,
    pub black: String,
    pub red: String,
    pub green: String,
    pub yellow: String,
    pub blue: String,
    pub magenta: String,
    pub cyan: String,
    pub white: String,
    pub bright_black: String,
    pub bright_red: String,
    pub bright_green: String,
    pub bright_yellow: String,
    pub bright_blue: String,
    pub bright_magenta: String,
    pub bright_cyan: String,
    pub bright_white: String,
    pub bright_foreground: Option<String>,
    pub dim_foreground: String,
    pub dim_black: String,
    pub dim_red: String,
    pub dim_green: String,
    pub dim_yellow: String,
    pub dim_blue: String,
    pub dim_magenta: String,
    pub dim_cyan: String,
    pub dim_white: String,
}

impl Default for TerminalColors {
    fn default() -> Self {
        PaletteBuilder::default().build()
    }
}

impl TerminalColors {
    fn has_valid_colors(&self) -> bool {
        [
            &self.foreground,
            &self.background,
            &self.black,
            &self.red,
            &self.green,
            &self.yellow,
            &self.blue,
            &self.magenta,
            &self.cyan,
            &self.white,
            &self.bright_black,
            &self.bright_red,
            &self.bright_green,
            &self.bright_yellow,
            &self.bright_blue,
            &self.bright_magenta,
            &self.bright_cyan,
            &self.bright_white,
            &self.dim_foreground,
            &self.dim_black,
            &self.dim_red,
            &self.dim_green,
            &self.dim_yellow,
            &self.dim_blue,
            &self.dim_magenta,
            &self.dim_cyan,
            &self.dim_white,
        ]
        .into_iter()
        .all(|value| valid_hex(value))
            && self.bright_foreground.as_deref().is_none_or(valid_hex)
    }
}

impl From<&TerminalColors> for ColorPalette {
    fn from(colors: &TerminalColors) -> Self {
        Self {
            foreground: colors.foreground.clone(),
            background: colors.background.clone(),
            black: colors.black.clone(),
            red: colors.red.clone(),
            green: colors.green.clone(),
            yellow: colors.yellow.clone(),
            blue: colors.blue.clone(),
            magenta: colors.magenta.clone(),
            cyan: colors.cyan.clone(),
            white: colors.white.clone(),
            bright_black: colors.bright_black.clone(),
            bright_red: colors.bright_red.clone(),
            bright_green: colors.bright_green.clone(),
            bright_yellow: colors.bright_yellow.clone(),
            bright_blue: colors.bright_blue.clone(),
            bright_magenta: colors.bright_magenta.clone(),
            bright_cyan: colors.bright_cyan.clone(),
            bright_white: colors.bright_white.clone(),
            bright_foreground: colors.bright_foreground.clone(),
            dim_foreground: colors.dim_foreground.clone(),
            dim_black: colors.dim_black.clone(),
            dim_red: colors.dim_red.clone(),
            dim_green: colors.dim_green.clone(),
            dim_yellow: colors.dim_yellow.clone(),
            dim_blue: colors.dim_blue.clone(),
            dim_magenta: colors.dim_magenta.clone(),
            dim_cyan: colors.dim_cyan.clone(),
            dim_white: colors.dim_white.clone(),
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        builtin()[0].clone()
    }
}

impl Theme {
    fn has_valid_colors(&self) -> bool {
        valid_hex(&self.accent)
            && valid_hex(&self.add)
            && valid_hex(&self.del)
            && valid_hex(&self.warn)
            && self.terminal.has_valid_colors()
    }

    pub fn terminal_theme(&self) -> TerminalTheme {
        if self.terminal.has_valid_colors() {
            TerminalTheme::new(Box::new(ColorPalette::from(&self.terminal)))
        } else {
            // `load_from` rejects malformed themes, but keep this fallback so a
            // hand-built `Theme` can never reach the vendored palette parser
            // with an invalid color.
            log::warn!(
                "theme {} has invalid terminal colors; using the default palette",
                self.name
            );
            TerminalTheme::default()
        }
    }

    pub fn foreground(&self) -> Color32 {
        color(&self.terminal.foreground)
    }

    pub fn background(&self) -> Color32 {
        color(&self.terminal.background)
    }

    pub fn accent(&self) -> Color32 {
        color(&self.accent)
    }

    pub fn add(&self) -> Color32 {
        color(&self.add)
    }

    pub fn del(&self) -> Color32 {
        color(&self.del)
    }

    pub fn warn(&self) -> Color32 {
        color(&self.warn)
    }

    /// Text drawn on top of an accent-filled bubble.
    pub fn on_accent(&self) -> Color32 {
        contrast(self.accent())
    }

    pub fn visuals(&self) -> Visuals {
        let mut visuals = if self.dark {
            Visuals::dark()
        } else {
            Visuals::light()
        };
        let background = self.background();
        let foreground = self.foreground();
        visuals.override_text_color = Some(foreground);
        visuals.panel_fill = background;
        visuals.window_fill = background;
        visuals.extreme_bg_color = background;
        visuals.faint_bg_color = blend(background, foreground, 0.04);
        visuals.widgets.noninteractive.bg_fill = blend(background, foreground, 0.10);
        visuals.widgets.noninteractive.weak_bg_fill = blend(background, foreground, 0.06);
        visuals.widgets.inactive.bg_fill = blend(background, foreground, 0.10);
        visuals.widgets.inactive.weak_bg_fill = blend(background, foreground, 0.06);
        visuals.selection.bg_fill = with_alpha(self.accent(), 0.35);
        visuals.selection.stroke.color = foreground;
        visuals.hyperlink_color = self.accent();
        visuals
    }
}

/// All built-in themes followed by custom themes from the config directory.
pub fn load_all() -> Vec<Theme> {
    load_from(&themes_dir())
}

pub fn load_from(dir: &Path) -> Vec<Theme> {
    let mut themes = builtin();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return themes;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();

    for path in paths {
        let parsed = std::fs::File::open(&path)
            .ok()
            .and_then(|file| serde_json::from_reader::<_, Theme>(file).ok());
        match parsed {
            Some(theme) if theme.has_valid_colors() => upsert(&mut themes, theme),
            Some(_) => log::warn!("ignoring theme with invalid colors: {}", path.display()),
            None => log::warn!("ignoring invalid theme {}", path.display()),
        }
    }
    themes
}

/// Finds a theme by name, falling back to the default dark theme.
pub fn find(themes: &[Theme], name: &str) -> Theme {
    themes
        .iter()
        .find(|theme| theme.name == name)
        .cloned()
        .unwrap_or_default()
}

fn upsert(themes: &mut Vec<Theme>, theme: Theme) {
    if let Some(existing) = themes.iter_mut().find(|item| item.name == theme.name) {
        *existing = theme;
    } else {
        themes.push(theme);
    }
}

pub fn themes_dir() -> PathBuf {
    settings::config_dir().join("themes")
}

pub fn with_alpha(color: Color32, alpha: f32) -> Color32 {
    let alpha = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

fn valid_hex(value: &str) -> bool {
    value.len() == 7 && value.starts_with('#') && value[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn color(hex: &str) -> Color32 {
    let value = hex.trim_start_matches('#');
    if value.len() != 6 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Color32::GRAY;
    }
    let parse = |range| u8::from_str_radix(&value[range], 16).unwrap_or(128);
    Color32::from_rgb(parse(0..2), parse(2..4), parse(4..6))
}

fn contrast(color: Color32) -> Color32 {
    let luminance =
        (0.299 * color.r() as f32 + 0.587 * color.g() as f32 + 0.114 * color.b() as f32) / 255.0;
    if luminance > 0.6 {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}

fn blend(base: Color32, other: Color32, amount: f32) -> Color32 {
    let mix = |a: u8, b: u8| (a as f32 * (1.0 - amount) + b as f32 * amount).round() as u8;
    Color32::from_rgb(
        mix(base.r(), other.r()),
        mix(base.g(), other.g()),
        mix(base.b(), other.b()),
    )
}

fn dim(hex: &str) -> String {
    let base = color(hex);
    let scale = |value: u8| (value as f32 * 0.65).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        scale(base.r()),
        scale(base.g()),
        scale(base.b())
    )
}

struct PaletteBuilder {
    foreground: &'static str,
    background: &'static str,
    normal: [&'static str; 8],
    bright: [&'static str; 8],
}

impl Default for PaletteBuilder {
    fn default() -> Self {
        Self {
            foreground: "#d8d8d8",
            background: "#181818",
            normal: [
                "#181818", "#ac4242", "#90a959", "#f4bf75", "#6a9fb5", "#aa759f", "#75b5aa",
                "#d8d8d8",
            ],
            bright: [
                "#6b6b6b", "#c55555", "#aac474", "#feca88", "#82b8c8", "#c28cb8", "#93d3c3",
                "#f8f8f8",
            ],
        }
    }
}

impl PaletteBuilder {
    fn build(self) -> TerminalColors {
        let [black, red, green, yellow, blue, magenta, cyan, white] = self.normal;
        let [bright_black, bright_red, bright_green, bright_yellow, bright_blue, bright_magenta, bright_cyan, bright_white] =
            self.bright;
        TerminalColors {
            foreground: self.foreground.to_owned(),
            background: self.background.to_owned(),
            black: black.to_owned(),
            red: red.to_owned(),
            green: green.to_owned(),
            yellow: yellow.to_owned(),
            blue: blue.to_owned(),
            magenta: magenta.to_owned(),
            cyan: cyan.to_owned(),
            white: white.to_owned(),
            bright_black: bright_black.to_owned(),
            bright_red: bright_red.to_owned(),
            bright_green: bright_green.to_owned(),
            bright_yellow: bright_yellow.to_owned(),
            bright_blue: bright_blue.to_owned(),
            bright_magenta: bright_magenta.to_owned(),
            bright_cyan: bright_cyan.to_owned(),
            bright_white: bright_white.to_owned(),
            bright_foreground: None,
            dim_foreground: dim(self.foreground),
            dim_black: dim(black),
            dim_red: dim(red),
            dim_green: dim(green),
            dim_yellow: dim(yellow),
            dim_blue: dim(blue),
            dim_magenta: dim(magenta),
            dim_cyan: dim(cyan),
            dim_white: dim(white),
        }
    }
}

fn make(
    name: &str,
    dark: bool,
    accent: &str,
    add: &str,
    del: &str,
    warn: &str,
    terminal: TerminalColors,
) -> Theme {
    Theme {
        name: name.to_owned(),
        dark,
        accent: accent.to_owned(),
        add: add.to_owned(),
        del: del.to_owned(),
        warn: warn.to_owned(),
        terminal,
    }
}

fn builtin() -> Vec<Theme> {
    vec![
        make(
            "Dark",
            true,
            "#745dd7",
            "#5fb86a",
            "#e06c6c",
            "#d9a441",
            TerminalColors::default(),
        ),
        make(
            "Light",
            false,
            "#5b4bc4",
            "#2f8f4f",
            "#c04040",
            "#a06a00",
            PaletteBuilder {
                foreground: "#2b2b2b",
                background: "#f5f5f5",
                normal: [
                    "#2b2b2b", "#b03030", "#3f7f3f", "#8a6d00", "#2f5f9f", "#8f4f8f", "#2f7f7f",
                    "#d0d0d0",
                ],
                bright: [
                    "#5a5a5a", "#d04040", "#4f9f4f", "#a88a10", "#3f7fbf", "#a86fa8", "#3f9f9f",
                    "#ffffff",
                ],
            }
            .build(),
        ),
        make(
            "Solarized",
            true,
            "#268bd2",
            "#859900",
            "#dc322f",
            "#b58900",
            PaletteBuilder {
                foreground: "#839496",
                background: "#002b36",
                normal: [
                    "#073642", "#dc322f", "#859900", "#b58900", "#268bd2", "#d33682", "#2aa198",
                    "#eee8d5",
                ],
                bright: [
                    "#002b36", "#cb4b16", "#586e75", "#657b83", "#839496", "#6c71c4", "#93a1a1",
                    "#fdf6e3",
                ],
            }
            .build(),
        ),
        make(
            "Dracula",
            true,
            "#bd93f9",
            "#50fa7b",
            "#ff5555",
            "#f1fa8c",
            PaletteBuilder {
                foreground: "#f8f8f2",
                background: "#282a36",
                normal: [
                    "#21222c", "#ff5555", "#50fa7b", "#f1fa8c", "#bd93f9", "#ff79c6", "#8be9fd",
                    "#f8f8f2",
                ],
                bright: [
                    "#6272a4", "#ff6e6e", "#69ff94", "#ffffa5", "#d6acff", "#ff92df", "#a4ffff",
                    "#ffffff",
                ],
            }
            .build(),
        ),
        make(
            "Catppuccin",
            true,
            "#cba6f7",
            "#a6e3a1",
            "#f38ba8",
            "#f9e2af",
            PaletteBuilder {
                foreground: "#cdd6f4",
                background: "#1e1e2e",
                normal: [
                    "#45475a", "#f38ba8", "#a6e3a1", "#f9e2af", "#89b4fa", "#f5c2e7", "#94e2d5",
                    "#bac2de",
                ],
                bright: [
                    "#585b70", "#f38ba8", "#a6e3a1", "#f9e2af", "#89b4fa", "#f5c2e7", "#94e2d5",
                    "#a6adc8",
                ],
            }
            .build(),
        ),
        make(
            "Warp",
            true,
            "#7c6cff",
            "#5ee69a",
            "#ff6b6b",
            "#f6d365",
            PaletteBuilder {
                foreground: "#e8e8e8",
                background: "#101014",
                normal: [
                    "#1b1b22", "#ff6b6b", "#5ee69a", "#f6d365", "#6ea8fe", "#c792ea", "#6fe7dd",
                    "#e8e8e8",
                ],
                bright: [
                    "#4b4b57", "#ff8a8a", "#80ffb7", "#ffe49a", "#97c1ff", "#dbb2ff", "#93fff4",
                    "#ffffff",
                ],
            }
            .build(),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ships_the_documented_builtin_themes() {
        let themes = builtin();
        for name in [
            "Dark",
            "Light",
            "Solarized",
            "Dracula",
            "Catppuccin",
            "Warp",
        ] {
            assert!(themes.iter().any(|theme| theme.name == name), "{name}");
        }
    }

    #[test]
    fn custom_theme_replaces_a_builtin_with_the_same_name() {
        let mut themes = builtin();
        let custom = Theme {
            name: "Dark".to_owned(),
            accent: "#123456".to_owned(),
            ..Theme::default()
        };
        upsert(&mut themes, custom);
        assert_eq!(
            themes.iter().filter(|theme| theme.name == "Dark").count(),
            1
        );
        assert_eq!(find(&themes, "Dark").accent, "#123456");
    }

    #[test]
    fn malformed_colors_fall_back_to_gray() {
        assert_eq!(color("nope"), Color32::GRAY);
        assert_eq!(color("aééa"), Color32::GRAY);
        assert_eq!(color("#ffffff"), Color32::WHITE);
    }

    #[test]
    fn themes_with_invalid_colors_are_rejected() {
        let mut theme = Theme::default();
        assert!(theme.has_valid_colors());
        theme.terminal.red = "not-a-color".to_owned();
        assert!(!theme.has_valid_colors());
    }

    #[test]
    fn invalid_terminal_colors_fall_back_without_panicking() {
        use alacritty_terminal::vte::ansi::{Color, NamedColor};

        let mut theme = Theme::default();
        theme.terminal.red = "not-a-color".to_owned();
        let terminal = theme.terminal_theme();
        assert_eq!(
            terminal.get_color(Color::Named(NamedColor::Red)),
            color("#ac4242")
        );
    }
}
