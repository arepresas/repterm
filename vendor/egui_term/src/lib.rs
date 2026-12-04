mod backend;
mod bindings;
mod font;
mod theme;
mod types;
mod view;

pub use backend::settings::BackendSettings;
#[doc(hidden)]
pub use backend::{scroll_to_line_for_tests, search_term_for_tests};
pub use backend::{
    BackendCommand, PtyEvent, RenderableContent, SearchMatch, SearchResult,
    TerminalBackend, TerminalMode,
};
pub use bindings::{Binding, BindingAction, InputKind, KeyboardBinding};
pub use font::{FontSettings, TerminalFont};
pub use theme::{ColorPalette, TerminalTheme};
pub use types::CursorStyle;
pub use view::TerminalView;
