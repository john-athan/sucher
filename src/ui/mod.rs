//! The terminal UI layer: a diffed cell buffer, layouts and the few widgets
//! sucher draws with. Names and module paths follow the ratatui API it replaced,
//! and the cells and escape output match it, so image protocols and the slide
//! animation work on the same terms.

pub mod buffer;
pub mod layout;
pub mod style;
mod tables;
mod terminal;
pub mod text;
pub mod widgets;
mod width;

pub use terminal::{DefaultTerminal, Frame, init, restore};
