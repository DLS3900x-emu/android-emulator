//! Shared UI state: screen framebuffer, input engine, settings.

use emu_input::{HostEvent, KeymapEngine, Scheme, TouchEvent};
use std::sync::{Arc, Mutex};

// The display surface is the same type the framebuffer device writes:
// pixels land here and the server serves them to the web shell.
pub use emu_devices::{Screen, SharedScreen};

/// One applied touch event with a timestamp (for the on-screen indicators).
#[derive(Debug, Clone)]
pub struct TouchFlash {
    pub x: f32,
    pub y: f32,
    pub down: bool,
    pub t_ms: u64,
}

/// Everything the HTTP layer shares.
pub struct UiShared {
    pub screen: SharedScreen,
    /// When a machine is attached, packed touch events land in its input
    /// queue device for guest consumption.
    pub input_sink: Option<emu_devices::SharedInput>,
    pub engine: Mutex<KeymapEngine>,
    /// Touch events produced since the last client poll (indicator overlay
    /// and, when a machine is attached, guest injection).
    pub touches: Mutex<Vec<TouchEvent>>,
    /// Human-readable input log for the macro/event monitor panel.
    pub log: Mutex<Vec<String>>,
    pub volume: Mutex<u32>,
    pub started_ms: u64,
}

pub type SharedUi = Arc<UiShared>;

pub fn new_shared(w: u32, h: u32) -> SharedUi {
    new_shared_with_io(w, h, None)
}

/// Build the shared UI state; optionally attach a guest input queue so
/// touches are injected into the machine.
pub fn new_shared_with_io(
    w: u32,
    h: u32,
    input_sink: Option<emu_devices::SharedInput>,
) -> SharedUi {
    let screen: SharedScreen = Arc::new(Mutex::new(Screen::new(w, h)));
    new_shared_with_screen(screen, input_sink)
}

/// Build the shared UI state around an existing screen buffer (the one the
/// machine's framebuffer device writes).
pub fn new_shared_with_screen(screen: SharedScreen, input_sink: Option<emu_devices::SharedInput>) -> SharedUi {
    Arc::new(UiShared {
        screen,
        input_sink,
        engine: Mutex::new(KeymapEngine::new(emu_input::presets::fps_shooter())),
        touches: Mutex::new(Vec::new()),
        log: Mutex::new(Vec::new()),
        volume: Mutex::new(80),
        started_ms: now_ms(),
    })
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl UiShared {
    /// Feed host events through the keymap engine; returns resulting touches.
    pub fn input(&self, evs: &[HostEvent]) -> Vec<TouchEvent> {
        let mut engine = self.engine.lock().unwrap();
        let mut out = Vec::new();
        let now = now_ms().wrapping_sub(self.started_ms);
        for ev in evs {
            out.extend(engine.handle(ev, now));
            self.log.lock().unwrap().push(format!("{:?}", ev));
        }
        out.extend(engine.poll(now));
        if !out.is_empty() {
            let mut t = self.touches.lock().unwrap();
            t.extend(out.iter().cloned());
            if t.len() > 256 {
                let drain = t.len() - 256;
                t.drain(0..drain);
            }
            if let Some(sink) = &self.input_sink {
                use emu_devices::input::{pack_touch, KIND_DOWN, KIND_MOVE, KIND_UP};
                let mut q = sink.lock().unwrap();
                for e in &out {
                    let packed = match e {
                        TouchEvent::Down { id, x, y } => pack_touch(KIND_DOWN, *id, *x, *y),
                        TouchEvent::Move { id, x, y } => pack_touch(KIND_MOVE, *id, *x, *y),
                        TouchEvent::Up { id } => pack_touch(KIND_UP, *id, 0.0, 0.0),
                    };
                    q.push_back(packed);
                }
                while q.len() > 1024 {
                    q.pop_front();
                }
            }
        }
        out
    }

    pub fn set_scheme(&self, scheme: Scheme) {
        *self.engine.lock().unwrap() = KeymapEngine::new(scheme);
    }
}
