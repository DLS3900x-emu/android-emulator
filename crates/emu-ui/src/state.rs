//! Shared UI state: screen framebuffer, input engine, settings.

use emu_input::{HostEvent, KeymapEngine, Scheme, TouchEvent};
use std::sync::{Arc, Mutex};

/// The guest display surface (XRGB8888) shared between the UI server and
/// the (optional) machine's display device.
pub struct Screen {
    pub w: u32,
    pub h: u32,
    /// 4 bytes per pixel, row-major, XRGB (little-endian: B,G,R,X).
    pub pixels: Vec<u8>,
    /// Bumped on every redraw so clients can skip unchanged frames.
    pub version: u64,
    /// 0 = landscape, 1 = portrait (90 degrees).
    pub rotation: u8,
}

impl Screen {
    pub fn new(w: u32, h: u32) -> Self {
        let mut s = Screen {
            w,
            h,
            pixels: vec![0; (w * h * 4) as usize],
            version: 1,
            rotation: 0,
        };
        s.paint_wallpaper();
        s
    }

    /// Idle wallpaper: BlueStacks-ish gradient with device chrome blocks.
    pub fn paint_wallpaper(&mut self) {
        let (w, h) = (self.w, self.h);
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let fy = y as f32 / h as f32;
                // deep navy -> indigo diagonal gradient
                let r = 12.0 + 30.0 * fy + 10.0 * fx;
                let g = 18.0 + 40.0 * (1.0 - fx) * (1.0 - fy) + 20.0 * fy;
                let b = 38.0 + 90.0 * fy + 60.0 * fx * (1.0 - fy);
                let i = ((y * w + x) * 4) as usize;
                self.pixels[i] = b.min(255.0) as u8;
                self.pixels[i + 1] = g.min(255.0) as u8;
                self.pixels[i + 2] = r.min(255.0) as u8;
                self.pixels[i + 3] = 0xff;
            }
        }
        // decorative "widget card" rectangle
        let (cx, cy, cw, ch) = (w / 2 - 90, h / 2 - 60, 180u32, 120);
        for y in cy..cy + ch {
            for x in cx..cx + cw {
                let edge = x == cx || x == cx + cw - 1 || y == cy || y == cy + ch - 1;
                let i = ((y * w + x) * 4) as usize;
                if edge {
                    self.pixels[i + 1] = 120;
                    self.pixels[i + 2] = 140;
                    self.pixels[i] = 180;
                } else {
                    self.pixels[i] = 70;
                    self.pixels[i + 1] = 80;
                    self.pixels[i + 2] = 110;
                }
            }
        }
        self.version += 1;
    }

    /// Swap width/height (rotation button).
    pub fn rotate(&mut self) {
        let (w, h) = (self.w, self.h);
        let mut out = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let src = ((y * w + x) * 4) as usize;
                let nx = y;
                let ny = w - 1 - x;
                let dst = ((ny * h + nx) * 4) as usize;
                out[dst..dst + 4].copy_from_slice(&self.pixels[src..src + 4]);
            }
        }
        self.w = h;
        self.h = w;
        self.pixels = out;
        self.rotation ^= 1;
        self.version += 1;
    }
}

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
    pub screen: Mutex<Screen>,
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
    Arc::new(UiShared {
        screen: Mutex::new(Screen::new(w, h)),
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
        }
        out
    }

    pub fn set_scheme(&self, scheme: Scheme) {
        *self.engine.lock().unwrap() = KeymapEngine::new(scheme);
    }
}
