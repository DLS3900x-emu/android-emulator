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
    /// Named scheme profiles ("Control scheme" dropdown), display order.
    pub library: Mutex<Vec<Scheme>>,
    /// Index of the active profile in `library`.
    pub active: Mutex<usize>,
    /// Optional persistence path ({active, schemes} JSON), set on load.
    pub library_path: Mutex<Option<std::path::PathBuf>>,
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
        library: Mutex::new(emu_input::presets::all()),
        active: Mutex::new(0),
        library_path: Mutex::new(None),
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

    /// (active name, all profile names) for the dropdown.
    pub fn scheme_names(&self) -> (String, Vec<String>) {
        let lib = self.library.lock().unwrap();
        let cur = *self.active.lock().unwrap();
        let active = lib.get(cur).map(|s| s.name.clone()).unwrap_or_default();
        (active, lib.iter().map(|s| s.name.clone()).collect())
    }

    /// Save `scheme` under its name (upsert), make it active, persist.
    pub fn save_scheme(&self, scheme: Scheme) -> String {
        let name = scheme.name.clone();
        let idx = {
            let mut lib = self.library.lock().unwrap();
            match lib.iter().position(|s| s.name == name) {
                Some(i) => {
                    lib[i] = scheme.clone();
                    i
                }
                None => {
                    lib.push(scheme.clone());
                    lib.len() - 1
                }
            }
        };
        *self.active.lock().unwrap() = idx;
        self.set_scheme(scheme);
        self.persist();
        name
    }

    /// Switch to a profile by name (dropdown / Ctrl+Shift+Q).
    pub fn activate_scheme(&self, name: &str) -> bool {
        let s = {
            let lib = self.library.lock().unwrap();
            lib.iter().position(|s| s.name == name).map(|i| {
                *self.active.lock().unwrap() = i;
                lib[i].clone()
            })
        };
        match s {
            Some(s) => {
                self.set_scheme(s);
                self.persist();
                true
            }
            None => false,
        }
    }

    /// Activate the next profile; returns its name.
    pub fn cycle_scheme(&self) -> String {
        let name = {
            let lib = self.library.lock().unwrap();
            let cur = *self.active.lock().unwrap();
            lib.get((cur + 1) % lib.len().max(1))
                .map(|s| s.name.clone())
                .unwrap_or_default()
        };
        self.activate_scheme(&name);
        name
    }

    /// Persist {active, schemes} as JSON (best-effort).
    pub fn persist(&self) {
        let path = self.library_path.lock().unwrap().clone();
        let path = match path {
            Some(p) => p,
            None => return,
        };
        let body = {
            let lib = self.library.lock().unwrap();
            let cur = *self.active.lock().unwrap();
            let active = lib.get(cur).map(|s| s.name.clone()).unwrap_or_default();
            format!(
                "{{\"active\":\"{}\",\"schemes\":[{}]}}",
                active.replace('\\', "\\\\").replace('"', "\\\""),
                lib.iter()
                    .map(|s| s.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            )
        };
        let _ = std::fs::write(path, body);
    }

    /// Load profiles from `path` ({active, schemes}); keep presets on error.
    pub fn load_library(&self, path: &std::path::Path) {
        *self.library_path.lock().unwrap() = Some(path.to_path_buf());
        let mut want = String::new();
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(v) = emu_input::json::parse(&text) {
                if let Some(items) = v.get("schemes").and_then(|s| s.as_arr()) {
                    let mut lib = Vec::new();
                    for item in items {
                        if let Ok(s) = Scheme::parse(&item.to_string()) {
                            lib.push(s);
                        }
                    }
                    if !lib.is_empty() {
                        want = v.get_str("active", "");
                        *self.library.lock().unwrap() = lib;
                    }
                }
            }
        }
        if !want.is_empty() {
            self.activate_scheme(&want);
        } else {
            let first = self
                .library
                .lock()
                .unwrap()
                .first()
                .map(|s| s.name.clone())
                .unwrap_or_default();
            self.activate_scheme(&first);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_upsert_activate_cycle() {
        let st = new_shared(64, 64);
        let (active, names) = st.scheme_names();
        assert_eq!(active, names[0]);
        assert!(names.len() >= 2);

        // save a new profile -> becomes active and listed
        let mut s = emu_input::presets::casual_swipes();
        s.name = "My Profile".into();
        assert_eq!(st.save_scheme(s), "My Profile");
        let (active, names) = st.scheme_names();
        assert_eq!(active, "My Profile");
        assert!(names.contains(&"My Profile".to_string()));
        // engine follows the profile
        assert_eq!(st.engine.lock().unwrap().scheme().name, "My Profile");

        // upsert by name keeps one entry
        let mut s2 = emu_input::presets::fps_shooter();
        s2.name = "My Profile".into();
        st.save_scheme(s2);
        let (_, names) = st.scheme_names();
        assert_eq!(names.iter().filter(|n| *n == "My Profile").count(), 1);

        // activate by name + cycle
        assert!(st.activate_scheme("My Profile"));
        assert!(!st.activate_scheme("Nope"));
        let cycled = st.cycle_scheme();
        assert_ne!(cycled, "My Profile");
    }

    #[test]
    fn library_persist_and_reload() {
        let dir = std::env::temp_dir().join(format!("emu-schemes-{}.json", std::process::id()));
        let st = new_shared(64, 64);
        let mut s = emu_input::presets::moba_skills();
        s.name = "Persisted".into();
        st.save_scheme(s);
        // save_scheme persists only after a load sets the path
        st.load_library(&dir);
        let mut s2 = emu_input::presets::fps_shooter();
        s2.name = "Persisted 2".into();
        st.save_scheme(s2);

        // fresh shared state loads the file
        let st2 = new_shared(64, 64);
        st2.load_library(&dir);
        let (active, names) = st2.scheme_names();
        assert!(names.contains(&"Persisted 2".to_string()), "{names:?}");
        assert_eq!(active, "Persisted 2");
        assert_eq!(st2.engine.lock().unwrap().scheme().name, "Persisted 2");
        let _ = std::fs::remove_file(&dir);
    }
}
