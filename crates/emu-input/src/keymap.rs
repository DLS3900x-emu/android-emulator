//! BlueStacks-style game-controls model: a scheme maps host keys/mouse to
//! on-screen touch controls (tap spots, d-pads, aim/pan, swipes, zoom,
//! MOBA skill pads). Positions are normalized (0..1) over the guest screen.

use crate::json::Json;

/// A single on-screen control widget with its key binding.
#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    /// Single key -> quick tap at (x, y).
    Tap { key: String, x: f32, y: f32 },
    /// Key held -> repeated taps (rapid fire).
    RepeatedTap {
        key: String,
        x: f32,
        y: f32,
        rate_hz: f32,
    },
    /// WASD-style virtual joystick: drag from center toward the pressed
    /// direction (games read a d-pad as a center-anchored swipe).
    DPad {
        keys: [String; 4], // up, down, left, right
        x: f32,
        y: f32,
        radius: f32,
    },
    /// Aim / camera look: while `key` is held, mouse motion drags the camera
    /// (relative swipe deltas), FPS-style.
    PanAim {
        key: String,
        x: f32,
        y: f32,
        sensitivity: f32,
    },
    /// Key -> swipe drag from (x1,y1) to (x2,y2).
    Swipe {
        key: String,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
    },
    /// Two-finger pinch anchored at (x, y): `key_in` pinches in, `key_out`
    /// out (or scroll wheel is routed here by the UI).
    Zoom {
        key_in: String,
        key_out: String,
        x: f32,
        y: f32,
        distance: f32,
    },
    /// MOBA skill pad: key down touches the skill button, mouse motion drags
    /// toward the aim direction, key up casts.
    SkillPad {
        key: String,
        x: f32,
        y: f32,
        sensitivity: f32,
    },
}

/// A named keymapping scheme (a BlueStacks "controls preset").
#[derive(Debug, Clone, PartialEq)]
pub struct Scheme {
    pub name: String,
    pub controls: Vec<Control>,
    /// Mouse-look sensitivity multiplier.
    pub mouse_sensitivity: f32,
    /// Overlay opacity for the on-screen hints (0..1).
    pub opacity: f32,
    /// Unbound left-click / drag touches the game at the cursor.
    pub tap_passthrough: bool,
}

impl Default for Scheme {
    fn default() -> Self {
        Scheme {
            name: "Default".into(),
            controls: Vec::new(),
            mouse_sensitivity: 1.0,
            opacity: 0.8,
            tap_passthrough: true,
        }
    }
}

impl Control {
    /// The keys this control consumes (so the engine can route events).
    pub fn keys(&self) -> Vec<&str> {
        match self {
            Control::Tap { key, .. } | Control::RepeatedTap { key, .. } => vec![key],
            Control::DPad { keys, .. } => keys.iter().map(|s| s.as_str()).collect(),
            Control::PanAim { key, .. } | Control::SkillPad { key, .. } => vec![key],
            Control::Swipe { key, .. } => vec![key],
            Control::Zoom { key_in, key_out, .. } => vec![key_in, key_out],
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Control::Tap { .. } => "tap",
            Control::RepeatedTap { .. } => "repeated-tap",
            Control::DPad { .. } => "dpad",
            Control::PanAim { .. } => "pan-aim",
            Control::Swipe { .. } => "swipe",
            Control::Zoom { .. } => "zoom",
            Control::SkillPad { .. } => "skill-pad",
        }
    }

    pub fn to_json(&self) -> Json {
        let mut o: Vec<(String, Json)> = vec![("type".into(), Json::Str(self.type_name().into()))];
        let s = |v: &str| Json::Str(v.to_string());
        let n = |v: f32| Json::Num((v as f64 * 10000.0).round() / 10000.0);
        match self {
            Control::Tap { key, x, y } => {
                o.push(("key".into(), s(key)));
                o.push(("x".into(), n(*x)));
                o.push(("y".into(), n(*y)));
            }
            Control::RepeatedTap { key, x, y, rate_hz } => {
                o.push(("key".into(), s(key)));
                o.push(("x".into(), n(*x)));
                o.push(("y".into(), n(*y)));
                o.push(("rate_hz".into(), n(*rate_hz)));
            }
            Control::DPad { keys, x, y, radius } => {
                o.push((
                    "keys".into(),
                    Json::Arr(keys.iter().map(|k| s(k)).collect()),
                ));
                o.push(("x".into(), n(*x)));
                o.push(("y".into(), n(*y)));
                o.push(("radius".into(), n(*radius)));
            }
            Control::PanAim {
                key,
                x,
                y,
                sensitivity,
            }
            | Control::SkillPad {
                key,
                x,
                y,
                sensitivity,
            } => {
                o.push(("key".into(), s(key)));
                o.push(("x".into(), n(*x)));
                o.push(("y".into(), n(*y)));
                o.push(("sensitivity".into(), n(*sensitivity)));
            }
            Control::Swipe {
                key,
                x1,
                y1,
                x2,
                y2,
            } => {
                o.push(("key".into(), s(key)));
                o.push(("x1".into(), n(*x1)));
                o.push(("y1".into(), n(*y1)));
                o.push(("x2".into(), n(*x2)));
                o.push(("y2".into(), n(*y2)));
            }
            Control::Zoom {
                key_in,
                key_out,
                x,
                y,
                distance,
            } => {
                o.push(("key_in".into(), s(key_in)));
                o.push(("key_out".into(), s(key_out)));
                o.push(("x".into(), n(*x)));
                o.push(("y".into(), n(*y)));
                o.push(("distance".into(), n(*distance)));
            }
        }
        Json::Obj(o)
    }

    pub fn from_json(j: &Json) -> Result<Control, String> {
        let ty = j.get("type").and_then(|t| t.as_str()).unwrap_or("");
        let key = j.get_str("key", "");
        let f = |k: &str, d: f32| j.get_num(k, d as f64) as f32;
        match ty {
            "tap" => Ok(Control::Tap {
                key,
                x: f("x", 0.5),
                y: f("y", 0.5),
            }),
            "repeated-tap" => Ok(Control::RepeatedTap {
                key,
                x: f("x", 0.5),
                y: f("y", 0.5),
                rate_hz: f("rate_hz", 8.0),
            }),
            "dpad" => {
                let keys = j
                    .get("keys")
                    .and_then(|k| k.as_arr())
                    .map(|a| {
                        let mut ks = [String::new(), String::new(), String::new(), String::new()];
                        for (i, v) in a.iter().take(4).enumerate() {
                            ks[i] = v.as_str().unwrap_or("").to_string();
                        }
                        ks
                    })
                    .unwrap_or_else(|| {
                        [
                            "W".into(),
                            "S".into(),
                            "A".into(),
                            "D".into(),
                        ]
                    });
                Ok(Control::DPad {
                    keys,
                    x: f("x", 0.25),
                    y: f("y", 0.75),
                    radius: f("radius", 0.08),
                })
            }
            "pan-aim" => Ok(Control::PanAim {
                key,
                x: f("x", 0.5),
                y: f("y", 0.5),
                sensitivity: f("sensitivity", 1.0),
            }),
            "swipe" => Ok(Control::Swipe {
                key,
                x1: f("x1", 0.4),
                y1: f("y1", 0.5),
                x2: f("x2", 0.6),
                y2: f("y2", 0.5),
            }),
            "zoom" => Ok(Control::Zoom {
                key_in: j.get_str("key_in", "Minus"),
                key_out: j.get_str("key_out", "Equal"),
                x: f("x", 0.5),
                y: f("y", 0.5),
                distance: f("distance", 0.1),
            }),
            "skill-pad" => Ok(Control::SkillPad {
                key,
                x: f("x", 0.8),
                y: f("y", 0.8),
                sensitivity: f("sensitivity", 1.0),
            }),
            other => Err(format!("unknown control type '{}'", other)),
        }
    }
}

impl Scheme {
    pub fn to_json(&self) -> Json {
        Json::Obj(vec![
            ("name".into(), Json::Str(self.name.clone())),
            (
                "controls".into(),
                Json::Arr(self.controls.iter().map(|c| c.to_json()).collect()),
            ),
            (
                "mouse_sensitivity".into(),
                Json::Num(self.mouse_sensitivity as f64),
            ),
            ("opacity".into(), Json::Num(self.opacity as f64)),
            ("tap_passthrough".into(), Json::Bool(self.tap_passthrough)),
        ])
    }

    pub fn from_json(j: &Json) -> Result<Scheme, String> {
        let mut controls = Vec::new();
        if let Some(Json::Arr(a)) = j.get("controls") {
            for c in a {
                controls.push(Control::from_json(c)?);
            }
        }
        Ok(Scheme {
            name: j.get_str("name", "Unnamed"),
            controls,
            mouse_sensitivity: j.get_num("mouse_sensitivity", 1.0) as f32,
            opacity: j.get_num("opacity", 0.8) as f32,
            tap_passthrough: j.get_bool("tap_passthrough", true),
        })
    }

    pub fn to_string(&self) -> String {
        self.to_json().to_string()
    }

    pub fn parse(s: &str) -> Result<Scheme, String> {
        Scheme::from_json(&crate::json::parse(s)?)
    }
}
