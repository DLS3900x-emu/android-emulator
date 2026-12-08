//! emu-input — BlueStacks-style keymapping: game-controls model, scheme
//! serialization, and the engine that turns host key/mouse events into
//! guest touch streams.
//!
//! * [`keymap`] — control widgets (tap, d-pad, pan/aim, swipe, zoom, MOBA
//!   skill pad) and named schemes.
//! * [`engine`] — the translation engine.
//! * [`presets`] — built-in controls presets.
//! * [`json`] — minimal JSON used for scheme persistence.
#![forbid(unsafe_code)]

pub mod engine;
pub mod json;
pub mod keymap;
pub mod presets;

pub use engine::{HostEvent, KeymapEngine, TouchEvent};
pub use keymap::{CastMode, Control, Scheme, ScriptStep};
