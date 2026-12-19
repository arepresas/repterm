# Themes

repterm ships with the Dark, Light, Solarized, Dracula, Catppuccin and Warp
themes. Pick one in **Settings → Appearance**, where font, line height, opacity,
ligatures, cursor style and cursor blinking are also available. Changes are
previewed live and saved to `settings.json` when you press Save.

## Custom themes

Create `~/.config/repterm/themes/<name>.json` (or
`$XDG_CONFIG_HOME/repterm/themes/<name>.json`). Every `*.json` file in that
directory is loaded at startup and whenever Settings is opened. A custom theme
with the same `name` as a built-in replaces it.

The simplest custom theme only needs the values you want to change; missing
fields inherit the built-in Dark theme:

```json
{
  "name": "Midnight",
  "dark": true,
  "accent": "#7aa2f7",
  "add": "#9ece6a",
  "del": "#f7768e",
  "warn": "#e0af68",
  "terminal": {
    "foreground": "#c0caf5",
    "background": "#1a1b26",
    "black": "#15161e",
    "red": "#f7768e",
    "green": "#9ece6a",
    "yellow": "#e0af68",
    "blue": "#7aa2f7",
    "magenta": "#bb9af7",
    "cyan": "#7dcfff",
    "white": "#a9b1d6",
    "bright_black": "#414868",
    "bright_red": "#f7768e",
    "bright_green": "#9ece6a",
    "bright_yellow": "#e0af68",
    "bright_blue": "#7aa2f7",
    "bright_magenta": "#bb9af7",
    "bright_cyan": "#7dcfff",
    "bright_white": "#c0caf5",
    "bright_foreground": null
  }
}
```

`dark` selects egui's dark or light widget base before the theme colors are
applied. `accent` colors user chat bubbles and selections; `add`, `del` and
`warn` are used by status labels, diffs and the footer.

`terminal` uses `#rrggbb` colors. Any missing color, including the dim colors,
inherits the built-in Dark theme. `bright_foreground` may be `null` to reuse
`foreground`.

Malformed files are ignored with a warning in the log, so a broken custom
theme never prevents repterm from starting.
