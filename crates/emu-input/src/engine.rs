//! Keymapping engine: translates host key/mouse events into guest touch
//! events through the active [`Scheme`](crate::keymap::Scheme).
//!
//! Coordinates are normalized (0..1) over the guest display. Touch streams
//! are per-finger (multi-touch ids) so d-pads, skill pads, pinch and
//! passthrough drags can run simultaneously.

use crate::keymap::{Control, Scheme};
use std::collections::HashMap;

/// A host-side input event (from the UI window / web client).
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    /// Key or mouse button: canonical name ("W", "Space", "MouseLeft"...).
    Key { key: String, down: bool },
    /// Pointer moved over the screen (normalized).
    Pointer { x: f32, y: f32 },
    /// Scroll wheel delta (routed to zoom controls).
    Scroll { dy: i32 },
}

/// A guest touch event (normalized coordinates).
#[derive(Debug, Clone, PartialEq)]
pub enum TouchEvent {
    Down { id: u32, x: f32, y: f32 },
    Move { id: u32, x: f32, y: f32 },
    Up { id: u32 },
}

#[derive(Debug, Clone, PartialEq)]
enum Active {
    /// Passthrough press-and-hold at the cursor.
    Passthrough { id: u32 },
    /// D-pad drag: current target point.
    DPad { id: u32, target: (f32, f32) },
    /// Camera drag anchored at (x, y) with accumulated offset.
    PanAim { id: u32, x: f32, y: f32 },
    /// Skill pad drag: origin + current tip.
    SkillPad { id: u32, x: f32, y: f32, tx: f32, ty: f32 },
    /// Repeated tap timer.
    Repeated { x: f32, y: f32, period_ms: u64, next_ms: u64 },
}

pub struct KeymapEngine {
    scheme: Scheme,
    /// key -> indices of controls bound to it.
    bindings: HashMap<String, Vec<usize>>,
    active: Vec<(String, Active)>, // (key or control tag, state)
    pressed: HashMap<String, bool>,
    cursor: (f32, f32),
    next_finger: u32,
}

impl KeymapEngine {
    pub fn new(scheme: Scheme) -> Self {
        let mut e = KeymapEngine {
            scheme: Scheme::default(),
            bindings: HashMap::new(),
            active: Vec::new(),
            pressed: HashMap::new(),
            cursor: (0.5, 0.5),
            next_finger: 1,
        };
        e.set_scheme(scheme);
        e
    }

    pub fn scheme(&self) -> &Scheme {
        &self.scheme
    }

    pub fn set_scheme(&mut self, scheme: Scheme) {
        self.bindings.clear();
        for (i, c) in scheme.controls.iter().enumerate() {
            for k in c.keys() {
                self.bindings
                    .entry(k.to_string())
                    .or_default()
                    .push(i);
            }
        }
        self.scheme = scheme;
    }

    fn finger(&mut self) -> u32 {
        let id = self.next_finger;
        self.next_finger = self.next_finger.wrapping_add(1).max(1);
        id
    }

    /// Feed one host event; returns the touch events to inject.
    pub fn handle(&mut self, ev: &HostEvent, now_ms: u64) -> Vec<TouchEvent> {
        match ev {
            HostEvent::Pointer { x, y } => {
                self.cursor = (*x, *y);
                let mut out = Vec::new();
                for (_, a) in self.active.iter_mut() {
                    match a {
                        Active::Passthrough { id } => {
                            out.push(TouchEvent::Move { id: *id, x: *x, y: *y });
                        }
                        _ => {}
                    }
                }
                out
            }
            HostEvent::Scroll { dy } => {
                // Route scroll to zoom controls bound to pseudo keys.
                let key = if *dy > 0 { "WheelUp" } else { "WheelDown" };
                let mut tmp = self.clone_key_scheme_state();
                let ev = HostEvent::Key {
                    key: key.to_string(),
                    down: true,
                };
                let out = tmp.dispatch_key(&ev, now_ms);
                self.sync_active(&mut tmp);
                out
            }
            HostEvent::Key { key, down } => {
                let mut tmp = self.clone_key_scheme_state();
                let ev = HostEvent::Key {
                    key: key.clone(),
                    down: *down,
                };
                let out = tmp.dispatch_key(&ev, now_ms);
                self.sync_active(&mut tmp);
                out
            }
        }
    }

    /// Periodic drive (repeated taps, animations).
    pub fn poll(&mut self, now_ms: u64) -> Vec<TouchEvent> {
        // First advance the timers (collect due taps), then allocate fingers.
        let mut due: Vec<(u32, f32, f32)> = Vec::new();
        for (_, a) in self.active.iter_mut() {
            if let Active::Repeated {
                x,
                y,
                period_ms,
                next_ms,
            } = a
            {
                let mut count = 0u32;
                while now_ms >= *next_ms && count < 64 {
                    count += 1;
                    *next_ms += (*period_ms).max(16);
                }
                for _ in 0..count {
                    due.push((0, *x, *y));
                }
            }
        }
        let mut out = Vec::new();
        for (_, x, y) in due {
            let id = self.finger();
            out.push(TouchEvent::Down { id, x, y });
            out.push(TouchEvent::Up { id });
        }
        out
    }

    // ---- internals ----------------------------------------------------

    /// Snapshot the dispatch-relevant state so `handle` can work on a temp
    /// (keeps borrow rules simple without unsafe).
    fn clone_key_scheme_state(&self) -> KeymapEngine {
        KeymapEngine {
            scheme: self.scheme.clone(),
            bindings: self.bindings.clone(),
            active: self.active.clone(),
            pressed: self.pressed.clone(),
            cursor: self.cursor,
            next_finger: self.next_finger,
        }
    }

    fn sync_active(&mut self, tmp: &mut KeymapEngine) {
        self.active = std::mem::take(&mut tmp.active);
        self.pressed = std::mem::take(&mut tmp.pressed);
        self.next_finger = tmp.next_finger;
        self.cursor = tmp.cursor;
    }

    fn dispatch_key(&mut self, ev: &HostEvent, now_ms: u64) -> Vec<TouchEvent> {
        let (key, down) = match ev {
            HostEvent::Key { key, down } => (key.clone(), *down),
            _ => return Vec::new(),
        };
        self.pressed.insert(key.clone(), down);
        let mut out = Vec::new();

        let idxs = self.bindings.get(&key).cloned().unwrap_or_default();
        let mut bound = false;

        for i in idxs {
            bound = true;
            let ctl = self.scheme.controls[i].clone();
            match &ctl {
                Control::Tap { x, y, .. } => {
                    if down {
                        let id = self.finger();
                        out.push(TouchEvent::Down { id, x: *x, y: *y });
                        out.push(TouchEvent::Up { id });
                    }
                }
                Control::RepeatedTap {
                    x, y, rate_hz, ..
                } => {
                    if down {
                        let id = self.finger();
                        out.push(TouchEvent::Down { id, x: *x, y: *y });
                        out.push(TouchEvent::Up { id });
                        let period = (1000.0 / rate_hz.max(0.5)) as u64;
                        self.active.push((
                            format!("rep{i}"),
                            Active::Repeated {
                                x: *x,
                                y: *y,
                                period_ms: period,
                                next_ms: now_ms + period,
                            },
                        ));
                    } else {
                        self.active.retain(|(tag, _)| tag != &format!("rep{i}"));
                    }
                }
                Control::DPad {
                    keys,
                    x,
                    y,
                    radius,
                } => {
                    // Recompute the direction from all pressed d-pad keys.
                    let mut dx = 0.0f32;
                    let mut dy = 0.0f32;
                    if self.pressed.get(&keys[0]).copied().unwrap_or(false) {
                        dy -= 1.0;
                    }
                    if self.pressed.get(&keys[1]).copied().unwrap_or(false) {
                        dy += 1.0;
                    }
                    if self.pressed.get(&keys[2]).copied().unwrap_or(false) {
                        dx -= 1.0;
                    }
                    if self.pressed.get(&keys[3]).copied().unwrap_or(false) {
                        dx += 1.0;
                    }
                    let tag = format!("dpad{i}");
                    if dx == 0.0 && dy == 0.0 {
                        if let Some(pos) = self.active.iter().position(|(t, _)| t == &tag) {
                            if let (_, Active::DPad { id, .. }) = &self.active[pos] {
                                out.push(TouchEvent::Up { id: *id });
                            }
                            self.active.remove(pos);
                        }
                    } else {
                        // normalize diagonals
                        let len = (dx * dx + dy * dy).sqrt().max(1.0);
                        let tx = x + dx / len * radius;
                        let ty = y + dy / len * radius;
                        match self.active.iter_mut().find(|(t, _)| t == &tag) {
                            Some((_, Active::DPad { id, target })) => {
                                *target = (tx, ty);
                                out.push(TouchEvent::Move { id: *id, x: tx, y: ty });
                            }
                            Some(_) => {}
                            None => {
                                let id = self.finger();
                                out.push(TouchEvent::Down { id, x: *x, y: *y });
                                out.push(TouchEvent::Move { id, x: tx, y: ty });
                                self.active.push((tag, Active::DPad { id, target: (tx, ty) }));
                            }
                        }
                    }
                }
                Control::PanAim {
                    key: _,
                    x,
                    y,
                    sensitivity,
                } => {
                    let tag = format!("pan{i}");
                    if down {
                        let id = self.finger();
                        out.push(TouchEvent::Down { id, x: *x, y: *y });
                        self.active.push((
                            tag,
                            Active::PanAim {
                                id,
                                x: *x,
                                y: *y,
                            },
                        ));
                        let _ = sensitivity;
                    } else if let Some(pos) = self.active.iter().position(|(t, _)| t == &tag) {
                        if let (_, Active::PanAim { id, .. }) = &self.active[pos] {
                            out.push(TouchEvent::Up { id: *id });
                        }
                        self.active.remove(pos);
                    }
                }
                Control::SkillPad {
                    key: _,
                    x,
                    y,
                    sensitivity: _,
                } => {
                    let tag = format!("skill{i}");
                    if down {
                        let id = self.finger();
                        out.push(TouchEvent::Down { id, x: *x, y: *y });
                        self.active.push((
                            tag,
                            Active::SkillPad {
                                id,
                                x: *x,
                                y: *y,
                                tx: *x,
                                ty: *y,
                            },
                        ));
                    } else if let Some(pos) = self.active.iter().position(|(t, _)| t == &tag) {
                        if let (_, Active::SkillPad { id, .. }) = &self.active[pos] {
                            out.push(TouchEvent::Up { id: *id });
                        }
                        self.active.remove(pos);
                    }
                }
                Control::Swipe {
                    key: _,
                    x1,
                    y1,
                    x2,
                    y2,
                } => {
                    if down {
                        let id = self.finger();
                        out.push(TouchEvent::Down { id, x: *x1, y: *y1 });
                        out.push(TouchEvent::Move { id, x: *x2, y: *y2 });
                        out.push(TouchEvent::Up { id });
                    }
                }
                Control::Zoom {
                    key_in,
                    key_out,
                    x,
                    y,
                    distance,
                } => {
                    let is_in = key == *key_in;
                    let is_out = key == *key_out;
                    if down && (is_in || is_out) {
                        let d = if is_in {
                            *distance * 0.4
                        } else {
                            *distance
                        };
                        let (id1, id2) = (self.finger(), self.finger());
                        // pinch: two fingers expand outward from the anchor
                        out.push(TouchEvent::Down {
                            id: id1,
                            x: x - d,
                            y: *y,
                        });
                        out.push(TouchEvent::Down {
                            id: id2,
                            x: x + d,
                            y: *y,
                        });
                        let end = if is_in { d * 0.2 } else { d * 1.8 };
                        out.push(TouchEvent::Move {
                            id: id1,
                            x: x - end,
                            y: *y,
                        });
                        out.push(TouchEvent::Move {
                            id: id2,
                            x: x + end,
                            y: *y,
                        });
                        out.push(TouchEvent::Up { id: id1 });
                        out.push(TouchEvent::Up { id: id2 });
                    }
                }
            }
        }

        // Passthrough: unbound left-button press-and-hold (or drag).
        if !bound && self.scheme.tap_passthrough && key == "MouseLeft" {
            if down {
                let id = self.finger();
                let (x, y) = self.cursor;
                out.push(TouchEvent::Down { id, x, y });
                self.active.push((
                    "passthrough".into(),
                    Active::Passthrough { id },
                ));
            } else if let Some(pos) = self
                .active
                .iter()
                .position(|(t, _)| t == "passthrough")
            {
                if let (_, Active::Passthrough { id }) = &self.active[pos] {
                    out.push(TouchEvent::Up { id: *id });
                }
                self.active.remove(pos);
            }
        }

        out
    }

    /// Feed pointer motion into active pan-aim / skill-pad drags.
    /// (Pointer events are handled in `handle`; this helper exists for
    /// tests and direct embedding.)
    pub fn pointer_move(&mut self, x: f32, y: f32) -> Vec<TouchEvent> {
        self.handle(&HostEvent::Pointer { x, y }, 0)
    }

    /// Apply mouse-look deltas to an active pan-aim drag.
    pub fn apply_look(&mut self, dx: f32, dy: f32) -> Vec<TouchEvent> {
        let sens = self.scheme.mouse_sensitivity * 0.0016;
        let mut out = Vec::new();
        for (_, a) in self.active.iter_mut() {
            match a {
                Active::PanAim { id, x, y } => {
                    *x = (*x + dx * sens).clamp(0.0, 1.0);
                    *y = (*y + dy * sens).clamp(0.0, 1.0);
                    out.push(TouchEvent::Move {
                        id: *id,
                        x: *x,
                        y: *y,
                    });
                }
                Active::SkillPad { id, x, y, tx, ty } => {
                    *tx = (*tx + dx * sens).clamp(0.0, 1.0);
                    *ty = (*ty + dy * sens).clamp(0.0, 1.0);
                    // skill drag is relative to the pad origin
                    out.push(TouchEvent::Move {
                        id: *id,
                        x: (*x + (*tx - *x)).clamp(0.0, 1.0),
                        y: (*y + (*ty - *y)).clamp(0.0, 1.0),
                    });
                }
                Active::Passthrough { id } => {
                    out.push(TouchEvent::Move {
                        id: *id,
                        x: self.cursor.0,
                        y: self.cursor.1,
                    });
                }
                _ => {}
            }
        }
        out
    }
}
