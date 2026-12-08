//! emu-ui — BlueStacks-style control UI: web shell + game-controls editor,
//! served by a zero-dependency HTTP server and wired to the keymapping
//! engine in [`emu-input`].
#![forbid(unsafe_code)]

pub mod server;
pub mod state;

pub use server::UiServer;
pub use state::{new_shared, new_shared_with_io, new_shared_with_screen, SharedUi, UiShared};
