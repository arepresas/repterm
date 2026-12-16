mod backend;
mod bindings;
mod font;
mod image;
mod pty_loop;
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
#[doc(hidden)]
pub use image::{
    DecodedImage, ImageAnchor, ImageFilter, ImageProtocol, ImageSegment, ImageStore,
    RenderableImage, MAX_DISPLAY_CELLS, MAX_ENCODED_BYTES, MAX_IMAGES,
    MAX_IMAGE_DIMENSION, MAX_IMAGE_PIXELS, MAX_PLACEMENTS, MAX_STORE_BYTES,
};
pub use font::{FontSettings, TerminalFont};
pub use theme::{ColorPalette, TerminalTheme};
pub use types::CursorStyle;
pub use view::TerminalView;
