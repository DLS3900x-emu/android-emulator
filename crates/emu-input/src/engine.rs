//! Keymapping engine: translates host key/mouse events into guest touch
//! events through the active [`Scheme`](crate::keymap::Scheme).
//!
//! Coordinates are normalized (0..1) over the guest display. Touch streams
//! are per-finger (multi-touch ids) so d-pads, skill pads, pinch, aim
//! drags and passthrough taps can run simultaneously.

use crate::keymap::{CastMode, Control, Scheme, ScriptStep};
use std::collections::HashMap;

/// A host-side input event (from the UI window / web client).
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    /// Key or mouse button: canonical name ("W", "Space", "MouseLeft"...).
    Key { key: String, down: bool },
    /// Pointer moved over the screen (normalized, free cursor).
    Pointer { x: f32, y: f32 },
    /// Raw mouse-look delta while the cursor is captured (aim mode).
    Look { dx: f32, dy: f32 },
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
    /// Aim mode: camera drag anchored at (x, y).
    PanAim {
        id: u32,
        x: f32,
        y: f32,
        fire: Option<(f32, f32)>,
        sens: (f32, f32),
        suspended: bool,
    },
    /// Free look: drag on the game's look-around button.
    FreeLook { id: u32, x: f32, y: f32 },
    /// MOBA 360-degree steering: anchor + radius.
    MobaDPad { id: u32, anchor: (f32, f32), radius: f32 },
    /// Skill pad drag: anchor (drag tip follows the cursor/look).
    SkillPad {
        id: u32,
        anchor: (f32, f32),
        dead_zone: f32,
    },
    /// Held tilt drag.
    Tilt { id: u32 },
    /// Repeated tap timer (remaining = 0 means infinite).
    Repeated {
        x: f32,
        y: f32,
        period_ms: u64,
        next_ms: u64,
        remaining: u32,
    },
    /// Script runner.
    Script {
        steps: Vec<ScriptStep>,
        next: usize,
        next_ms: u64,
    },
}

pub struct KeymapEngine {
    scheme: Scheme,
    /// key -> indices of controls bound to it.
    bindings: HashMap<String, Vec<usize>>,
    active: Vec<(String, Active)>,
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
                self.bindings.entry(k.to_string()).or_default().push(i);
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
        // Work on a scratch copy (simple borrow discipline), then sync back.
        let mut tmp = self.clone_state();
        let out = tmp.dispatch(ev, now_ms);
        self.sync_from(&mut tmp);
        out
    }

    /// Periodic drive (repeated taps, scripts).
    pub fn poll(&mut self, now_ms: u64) -> Vec<TouchEvent> {
        let mut tmp = self.clone_state();
        let out = tmp.dispatch_poll(now_ms);
        self.sync_from(&mut tmp);
        out
    }

    /// Mouse-look deltas against active aim/free-look/skill drags.
    pub fn apply_look(&mut self, dx: f32, dy: f32) -> Vec<TouchEvent> {
        self.handle(&HostEvent::Look { dx, dy }, 0)
    }

    // ---- internals ----------------------------------------------------

    fn clone_state(&self) -> KeymapEngine {
        KeymapEngine {
            scheme: self.scheme.clone(),
            bindings: self.bindings.clone(),
            active: self.active.clone(),
            pressed: self.pressed.clone(),
            cursor: self.cursor,
            next_finger: self.next_finger,
        }
    }

    fn sync_from(&mut self, tmp: &mut KeymapEngine) {
        self.active = std::mem::take(&mut tmp.active);
        self.pressed = std::mem::take(&mut tmp.pressed);
        self.next_finger = tmp.next_finger;
        self.cursor = tmp.cursor;
    }

    fn dispatch(&mut self, ev: &HostEvent, now_ms: u64) -> Vec<TouchEvent> {
        match ev {
            HostEvent::Pointer { x, y } => self.on_pointer(*x, *y),
            HostEvent::Look { dx, dy } => self.on_look(*dx, *dy),
            HostEvent::Scroll { dy } => {
                let key = if *dy > 0 { "WheelUp" } else { "WheelDown" };
                self.on_key(&key.to_string(), true, now_ms)
            }
            HostEvent::Key { key, down } => self.on_key(key, *down, now_ms),
        }
    }

    fn on_pointer(&mut self, x: f32, y: f32) -> Vec<TouchEvent> {
        self.cursor = (x, y);
        let mut out = Vec::new();
        for (_, a) in self.active.iter_mut() {
            match a {
                Active::Passthrough { id } | Active::FreeLook { id, .. } => {
                    out.push(TouchEvent::Move { id: *id, x, y });
                }
                Active::MobaDPad {
                    id,
                    anchor,
                    radius,
                } => {
                    let (tx, ty) = steer_target(anchor, (x, y), *radius);
                    out.push(TouchEvent::Move { id: *id, x: tx, y: ty });
                }
                Active::SkillPad {
                    id,
                    anchor,
                    dead_zone,
                } => {
                    let (tx, ty) = skill_target(anchor, (x, y), *dead_zone);
                    out.push(TouchEvent::Move { id: *id, x: tx, y: ty });
                }
                _ => {}
            }
        }
        out
    }

    fn on_look(&mut self, dx: f32, dy: f32) -> Vec<TouchEvent> {
        let sens = self.scheme.mouse_sensitivity;
        let mut out = Vec::new();
        for (_, a) in self.active.iter_mut() {
            match a {
                Active::PanAim {
                    id,
                    x,
                    y,
                    sens: (sx, sy),
                    suspended,
                    ..
                } => {
                    if *suspended {
                        continue;
                    }
                    let (sx, sy) = (*sx, *sy);
                    *x = (*x + dx * sens * sx * 0.0016).clamp(0.0, 1.0);
                    *y = (*y + dy * sens * sy * 0.0016).clamp(0.0, 1.0);
                    out.push(TouchEvent::Move {
                        id: *id,
                        x: *x,
                        y: *y,
                    });
                }
                Active::FreeLook { id, x, y } => {
                    *x = (*x + dx * sens * 0.0016).clamp(0.0, 1.0);
                    *y = (*y + dy * sens * 0.0016).clamp(0.0, 1.0);
                    out.push(TouchEvent::Move {
                        id: *id,
                        x: *x,
                        y: *y,
                    });
                }
                _ => {}
            }
        }
        out
    }

    fn on_key(&mut self, key: &str, down: bool, now_ms: u64) -> Vec<TouchEvent> {
        self.pressed.insert(key.to_string(), down);
        let mut out = Vec::new();
        // BlueStacks combo bindings ("Ctrl + 8"): a modifier held alongside
        // the key resolves to the combo binding first.
        let mut idxs: Vec<usize> = Vec::new();
        if !matches!(key, "Ctrl" | "Alt" | "Shift" | "Meta") {
            for m in ["Ctrl", "Alt", "Shift", "Meta"] {
                if self.pressed.get(m).copied().unwrap_or(false) {
                    if let Some(v) = self.bindings.get(&format!("{m}+{key}")) {
                        idxs = v.clone();
                        break;
                    }
                }
            }
        }
        if idxs.is_empty() {
            idxs = self.bindings.get(key).cloned().unwrap_or_default();
        }
        let mut bound = false;
        let mut fire_tap: Option<(f32, f32)> = None;
        let mut manual_cast = false;

        // global aim-mode behavior: left click fires; manual-cast click casts
        if down && key == "MouseLeft" {
            for (_, a) in self.active.iter() {
                if let Active::PanAim {
                    fire: Some((fx, fy)),
                    suspended: false,
                    ..
                } = a
                {
                    fire_tap = Some((*fx, *fy));
                }
                if matches!(a, Active::SkillPad { .. }) {
                    manual_cast = true;
                }
            }
        }

        for i in idxs {
            bound = true;
            let ctl = self.scheme.controls[i].clone();
            let tag = format!("c{i}");
            match &ctl {
                Control::Tap { x, y, .. } => {
                    if down {
                        let id = self.finger();
                        out.push(TouchEvent::Down { id, x: *x, y: *y });
                        out.push(TouchEvent::Up { id });
                    }
                }
                Control::RepeatedTap {
                    x,
                    y,
                    rate_hz,
                    tap_count,
                    ..
                } => {
                    if down {
                        let id = self.finger();
                        out.push(TouchEvent::Down { id, x: *x, y: *y });
                        out.push(TouchEvent::Up { id });
                        let period = (1000.0 / rate_hz.max(0.5)) as u64;
                        // u32::MAX = repeat until released (tap_count 0)
                        let remaining = if *tap_count == 0 {
                            u32::MAX
                        } else {
                            tap_count.saturating_sub(1)
                        };
                        self.active.retain(|(t, _)| t != &tag);
                        self.active.push((
                            tag,
                            Active::Repeated {
                                x: *x,
                                y: *y,
                                period_ms: period,
                                next_ms: now_ms + period,
                                remaining,
                            },
                        ));
                    } else {
                        self.active.retain(|(t, _)| t != &tag);
                    }
                }
                Control::DPad {
                    keys, x, y, radius, ..
                } => {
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
                    if dx == 0.0 && dy == 0.0 {
                        if let Some(pos) = self.active.iter().position(|(t, _)| t == &tag) {
                            if let (_, Active::DPad { id, .. }) = &self.active[pos] {
                                out.push(TouchEvent::Up { id: *id });
                            }
                            self.active.remove(pos);
                        }
                    } else {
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
                    sens_x,
                    sens_y,
                    fire,
                    suspend_key,
                } => {
                    if Some(key) == suspend_key.as_deref() {
                        if let Some((_, a)) = self.active.iter_mut().find(|(t, _)| t == &tag) {
                            if let Active::PanAim { suspended, .. } = a {
                                *suspended = down;
                            }
                        }
                    } else if down {
                        self.active.retain(|(t, _)| t != &tag);
                        let id = self.finger();
                        out.push(TouchEvent::Down { id, x: *x, y: *y });
                        self.active.push((
                            tag,
                            Active::PanAim {
                                id,
                                x: *x,
                                y: *y,
                                fire: *fire,
                                sens: (*sens_x, *sens_y),
                                suspended: false,
                            },
                        ));
                    } else if let Some(pos) = self.active.iter().position(|(t, _)| t == &tag) {
                        if let (_, Active::PanAim { id, .. }) = &self.active[pos] {
                            out.push(TouchEvent::Up { id: *id });
                        }
                        self.active.remove(pos);
                    }
                }
                Control::FreeLook { key: _, x, y, .. } => {
                    if down {
                        self.active.retain(|(t, _)| t != &tag);
                        let id = self.finger();
                        out.push(TouchEvent::Down { id, x: *x, y: *y });
                        self.active
                            .push((tag, Active::FreeLook { id, x: *x, y: *y }));
                    } else if let Some(pos) = self.active.iter().position(|(t, _)| t == &tag) {
                        if let (_, Active::FreeLook { id, .. }) = &self.active[pos] {
                            out.push(TouchEvent::Up { id: *id });
                        }
                        self.active.remove(pos);
                    }
                }
                Control::MobaDPad {
                    key: _,
                    x,
                    y,
                    radius,
                } => {
                    if down {
                        self.active.retain(|(t, _)| t != &tag);
                        let id = self.finger();
                        out.push(TouchEvent::Down { id, x: *x, y: *y });
                        self.active.push((
                            tag,
                            Active::MobaDPad {
                                id,
                                anchor: (*x, *y),
                                radius: *radius,
                            },
                        ));
                    } else if let Some(pos) = self.active.iter().position(|(t, _)| t == &tag) {
                        if let (_, Active::MobaDPad { id, .. }) = &self.active[pos] {
                            out.push(TouchEvent::Up { id: *id });
                        }
                        self.active.remove(pos);
                    }
                }
                Control::SkillPad {
                    key: _,
                    x,
                    y,
                    cast,
                    cancel_key,
                    dead_zone,
                    ..
                } => {
                    if Some(key) == cancel_key.as_deref() && down {
                        // cancel an armed/aimed cast
                        if let Some(pos) = self.active.iter().position(|(t, _)| t == &tag) {
                            if let (_, Active::SkillPad { id, .. }) = &self.active[pos] {
                                out.push(TouchEvent::Up { id: *id });
                            }
                            self.active.remove(pos);
                        }
                    } else if down {
                        self.active.retain(|(t, _)| t != &tag);
                        match cast {
                            CastMode::Auto => {
                                let id = self.finger();
                                out.push(TouchEvent::Down { id, x: *x, y: *y });
                                out.push(TouchEvent::Up { id });
                            }
                            CastMode::Quick | CastMode::Manual => {
                                let id = self.finger();
                                out.push(TouchEvent::Down { id, x: *x, y: *y });
                                self.active.push((
                                    tag,
                                    Active::SkillPad {
                                        id,
                                        anchor: (*x, *y),
                                        dead_zone: *dead_zone,
                                    },
                                ));
                            }
                        }
                    } else if matches!(cast, CastMode::Quick) {
                        if let Some(pos) = self.active.iter().position(|(t, _)| t == &tag) {
                            if let (_, Active::SkillPad { id, .. }) = &self.active[pos] {
                                out.push(TouchEvent::Up { id: *id });
                            }
                            self.active.remove(pos);
                        }
                    }
                    // Manual: release arms; the left click finishes the cast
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
                Control::Tilt {
                    key: _, x, y, dx, dy, ..
                } => {
                    if down {
                        self.active.retain(|(t, _)| t != &tag);
                        let id = self.finger();
                        out.push(TouchEvent::Down { id, x: *x, y: *y });
                        out.push(TouchEvent::Move {
                            id,
                            x: x + dx,
                            y: y + dy,
                        });
                        self.active.push((tag, Active::Tilt { id }));
                    } else if let Some(pos) = self.active.iter().position(|(t, _)| t == &tag) {
                        if let (_, Active::Tilt { id }) = &self.active[pos] {
                            out.push(TouchEvent::Up { id: *id });
                        }
                        self.active.remove(pos);
                    }
                }
                Control::Rotate {
                    key: _,
                    x,
                    y,
                    radius,
                    degrees,
                } => {
                    if down {
                        // two fingers orbiting the anchor by `degrees`
                        let (id1, id2) = (self.finger(), self.finger());
                        let a0 = 0.0f32;
                        let a1 = std::f32::consts::PI;
                        let rot = degrees.to_radians();
                        out.push(TouchEvent::Down {
                            id: id1,
                            x: x + radius * a0.cos(),
                            y: y + radius * a0.sin(),
                        });
                        out.push(TouchEvent::Down {
                            id: id2,
                            x: x + radius * a1.cos(),
                            y: y + radius * a1.sin(),
                        });
                        out.push(TouchEvent::Move {
                            id: id1,
                            x: x + radius * (a0 + rot).cos(),
                            y: y + radius * (a0 + rot).sin(),
                        });
                        out.push(TouchEvent::Move {
                            id: id2,
                            x: x + radius * (a1 + rot).cos(),
                            y: y + radius * (a1 + rot).sin(),
                        });
                        out.push(TouchEvent::Up { id: id1 });
                        out.push(TouchEvent::Up { id: id2 });
                    }
                }
                Control::Script { key: _, steps } => {
                    if down && !steps.is_empty() {
                        self.active.retain(|(t, _)| t != &tag);
                        self.active.push((
                            tag,
                            Active::Script {
                                steps: steps.clone(),
                                next: 0,
                                next_ms: now_ms + steps[0].delay_ms,
                            },
                        ));
                    } else if !down {
                        self.active.retain(|(t, _)| t != &tag);
                    }
                }
            }
        }

        // Manual-cast completion: left click releases the aimed skill.
        if manual_cast && down && key == "MouseLeft" {
            bound = true;
            for i in 0..self.scheme.controls.len() {
                let tag = format!("c{i}");
                if let Some(pos) = self.active.iter().position(|(t, _)| t == &tag) {
                    if let (_, Active::SkillPad { id, anchor, .. }) = &self.active[pos] {
                        let (tx, ty) = skill_target(anchor, self.cursor, 0.0);
                        out.push(TouchEvent::Move { id: *id, x: tx, y: ty });
                        out.push(TouchEvent::Up { id: *id });
                        self.active.remove(pos);
                        break;
                    }
                }
            }
        }

        // Fire-with-left-click: a tap on the fire button (aim mode).
        if let Some((fx, fy)) = fire_tap {
            bound = true;
            if down {
                let id = self.finger();
                out.push(TouchEvent::Down { id, x: fx, y: fy });
                out.push(TouchEvent::Up { id });
            }
        }

        // Passthrough: unbound left-button press-and-hold (or drag).
        if !bound && self.scheme.tap_passthrough && key == "MouseLeft" {
            if down {
                let id = self.finger();
                let (x, y) = self.cursor;
                out.push(TouchEvent::Down { id, x, y });
                self.active.push(("passthrough".into(), Active::Passthrough { id }));
            } else if let Some(pos) = self.active.iter().position(|(t, _)| t == "passthrough") {
                if let (_, Active::Passthrough { id }) = &self.active[pos] {
                    out.push(TouchEvent::Up { id: *id });
                }
                self.active.remove(pos);
            }
        }

        out
    }

    fn dispatch_poll(&mut self, now_ms: u64) -> Vec<TouchEvent> {
        let mut due: Vec<(f32, f32)> = Vec::new();
        let mut script_taps: Vec<(String, (f32, f32))> = Vec::new();
        for (tag, a) in self.active.iter_mut() {
            match a {
                Active::Repeated {
                    x,
                    y,
                    period_ms,
                    next_ms,
                    remaining,
                } => {
                    let mut count = 0u32;
                    while now_ms >= *next_ms && count < 64 {
                        if *remaining == 0 {
                            *next_ms = u64::MAX;
                            break;
                        }
                        count += 1;
                        *remaining -= 1;
                        *next_ms += (*period_ms).max(16);
                    }
                    for _ in 0..count {
                        due.push((*x, *y));
                    }
                }
                Active::Script {
                    steps,
                    next,
                    next_ms,
                } => {
                    while *next < steps.len() && now_ms >= *next_ms {
                        let st = &steps[*next];
                        script_taps.push((tag.clone(), (st.x, st.y)));
                        *next += 1;
                        if *next < steps.len() {
                            *next_ms += steps[*next].delay_ms.max(16);
                        } else {
                            *next_ms = u64::MAX;
                        }
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for (x, y) in due {
            let id = self.finger();
            out.push(TouchEvent::Down { id, x, y });
            out.push(TouchEvent::Up { id });
        }
        for (_, (x, y)) in script_taps {
            let id = self.finger();
            out.push(TouchEvent::Down { id, x, y });
            out.push(TouchEvent::Up { id });
        }
        // scripts finish on their own; drop completed ones
        self.active
            .retain(|(t, a)| !(t.starts_with('c') && matches!(a, Active::Script { next, steps, .. } if *next >= steps.len())));
        out
    }
}

/// MOBA steering: direction from anchor toward the cursor, capped at radius.
fn steer_target(anchor: &(f32, f32), cursor: (f32, f32), radius: f32) -> (f32, f32) {
    let dx = cursor.0 - anchor.0;
    let dy = cursor.1 - anchor.1;
    let d = (dx * dx + dy * dy).sqrt();
    if d < 1e-4 {
        return *anchor;
    }
    let k = d.min(radius) / d;
    (anchor.0 + dx * k, anchor.1 + dy * k)
}

/// Skill-aim: drag tip from the pad toward the cursor, flat inside the
/// dead zone.
fn skill_target(anchor: &(f32, f32), cursor: (f32, f32), dead_zone: f32) -> (f32, f32) {
    let dx = cursor.0 - anchor.0;
    let dy = cursor.1 - anchor.1;
    let d = (dx * dx + dy * dy).sqrt();
    if d <= dead_zone.max(1e-4) {
        return *anchor;
    }
    (anchor.0 + dx, anchor.1 + dy)
}
