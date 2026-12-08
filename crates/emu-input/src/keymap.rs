//! BlueStacks-style game-controls model (as in the BlueStacks 5 "Controls
//! editor"): a scheme maps host keys/mouse to on-screen touch controls.
//! Positions are normalized (0..1) over the guest screen.

use crate::json::Json;

/// MOBA skill pad cast modes (BlueStacks: quick / auto / manual).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastMode {
    /// Hold to aim with the mouse, release to cast.
    Quick,
    /// Press-release casts toward the nearest enemy (tap only here).
    Auto,
    /// Press-release arms the skill; left-click casts at the cursor.
    Manual,
}

impl CastMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            CastMode::Quick => "quick",
            CastMode::Auto => "auto",
            CastMode::Manual => "manual",
        }
    }
    pub fn parse(s: &str) -> CastMode {
        match s {
            "auto" => CastMode::Auto,
            "manual" => CastMode::Manual,
            _ => CastMode::Quick,
        }
    }
}

/// One step of a Script control (BlueStacks scripts run tap sequences).
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptStep {
    pub x: f32,
    pub y: f32,
    pub delay_ms: u64,
}

/// A single on-screen control widget with its key binding.
#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    /// Single key -> quick tap at (x, y).
    Tap { key: String, x: f32, y: f32 },
    /// Key held -> repeated taps (rapid fire); 0 = until released.
    RepeatedTap {
        key: String,
        x: f32,
        y: f32,
        rate_hz: f32,
        tap_count: u32,
    },
    /// WASD-style virtual joystick: drag from center toward the pressed
    /// direction.
    DPad {
        keys: [String; 4], // up, down, left, right
        x: f32,
        y: f32,
        radius: f32,
    },
    /// Aim, pan and shoot (BlueStacks shooting mode): while `key` toggles
    /// aim mode, mouse motion drags the camera; optional fire-with-left-
    /// click taps the fire button; `suspend_key` temporarily shows the
    /// cursor.
    PanAim {
        key: String,
        x: f32,
        y: f32,
        sens_x: f32,
        sens_y: f32,
        fire: Option<(f32, f32)>,
        suspend_key: Option<String>,
    },
    /// Free look (battle-royale "look around"): hold `key` to drag the
    /// game's free-look/eye button with the mouse.
    FreeLook {
        key: String,
        x: f32,
        y: f32,
        sensitivity: f32,
    },
    /// MOBA D-pad: 360-degree movement — while `key` (right click) is held
    /// the mouse position around the anchor steers the joystick.
    MobaDPad {
        key: String,
        x: f32,
        y: f32,
        radius: f32,
    },
    /// MOBA skill pad: cast a skill toward the mouse direction.
    SkillPad {
        key: String,
        x: f32,
        y: f32,
        sensitivity: f32,
        cast: CastMode,
        cancel_key: Option<String>,
        stop_movement: bool,
        dead_zone: f32,
    },
    /// Key -> swipe drag from (x1,y1) to (x2,y2).
    Swipe {
        key: String,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
    },
    /// Two-finger pinch anchored at (x, y).
    Zoom {
        key_in: String,
        key_out: String,
        x: f32,
        y: f32,
        distance: f32,
    },
    /// Tilt: hold `key` to drag from the anchor toward (dx, dy) — emulates
    /// steering/tilt with a sustained touch drag.
    Tilt {
        key: String,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
    },
    /// Rotate: two-finger orbit gesture around (x, y).
    Rotate {
        key: String,
        x: f32,
        y: f32,
        radius: f32,
        degrees: f32,
    },
    /// Script: run a sequence of taps with delays.
    Script {
        key: String,
        steps: Vec<ScriptStep>,
    },
}

/// A named keymapping scheme (a BlueStacks "control scheme" profile).
#[derive(Debug, Clone, PartialEq)]
pub struct Scheme {
    pub name: String,
    pub controls: Vec<Control>,
    /// Global mouse-look sensitivity multiplier.
    pub mouse_sensitivity: f32,
    /// Overlay opacity for the on-screen key hints (0..1).
    pub opacity: f32,
    /// Unbound left-click / drag touches the game at the cursor.
    pub tap_passthrough: bool,
    /// Show key pills on the game screen (BlueStacks "Show keys on-screen").
    pub show_keys: bool,
}

impl Default for Scheme {
    fn default() -> Self {
        Scheme {
            name: "Default".into(),
            controls: Vec::new(),
            mouse_sensitivity: 1.0,
            opacity: 0.8,
            tap_passthrough: true,
            show_keys: true,
        }
    }
}

impl Control {
    /// All keys this control consumes (routing).
    pub fn keys(&self) -> Vec<&str> {
        let mut v: Vec<&str> = Vec::new();
        match self {
            Control::Tap { key, .. }
            | Control::RepeatedTap { key, .. }
            | Control::FreeLook { key, .. }
            | Control::MobaDPad { key, .. }
            | Control::Tilt { key, .. }
            | Control::Rotate { key, .. }
            | Control::Script { key, .. }
            | Control::SkillPad { key, .. } => v.push(key),
            Control::DPad { keys, .. } => v.extend(keys.iter().map(|s| s.as_str())),
            Control::PanAim {
                key,
                suspend_key,
                ..
            } => {
                v.push(key);
                if let Some(k) = suspend_key {
                    v.push(k);
                }
            }
            Control::Swipe { key, .. } => v.push(key),
            Control::Zoom { key_in, key_out, .. } => {
                v.push(key_in);
                v.push(key_out);
            }
        }
        if let Control::SkillPad {
            cancel_key: Some(k),
            ..
        } = self
        {
            v.push(k);
        }
        v
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Control::Tap { .. } => "tap",
            Control::RepeatedTap { .. } => "repeated-tap",
            Control::DPad { .. } => "dpad",
            Control::PanAim { .. } => "pan-aim",
            Control::FreeLook { .. } => "free-look",
            Control::MobaDPad { .. } => "moba-dpad",
            Control::SkillPad { .. } => "skill-pad",
            Control::Swipe { .. } => "swipe",
            Control::Zoom { .. } => "zoom",
            Control::Tilt { .. } => "tilt",
            Control::Rotate { .. } => "rotate",
            Control::Script { .. } => "script",
        }
    }

    /// UI label (BlueStacks tile names).
    pub fn label(&self) -> &'static str {
        match self {
            Control::Tap { .. } => "Tap spot",
            Control::RepeatedTap { .. } => "Repeated tap",
            Control::DPad { .. } => "D-pad",
            Control::PanAim { .. } => "Aim, pan and shoot",
            Control::FreeLook { .. } => "Free look",
            Control::MobaDPad { .. } => "MOBA D-Pad",
            Control::SkillPad { .. } => "MOBA Skill pad",
            Control::Swipe { .. } => "Swipe",
            Control::Zoom { .. } => "Zoom",
            Control::Tilt { .. } => "Tilt",
            Control::Rotate { .. } => "Rotate",
            Control::Script { .. } => "Script",
        }
    }

    pub fn to_json(&self) -> Json {
        let mut o: Vec<(String, Json)> = vec![("type".into(), Json::Str(self.type_name().into()))];
        let s = |v: &str| Json::Str(v.to_string());
        let n = |v: f32| Json::Num((v as f64 * 10000.0).round() / 10000.0);
        let mut put = |k: &str, v: Json| o.push((k.to_string(), v));
        match self {
            Control::Tap { key, x, y } => {
                put("key", s(key));
                put("x", n(*x));
                put("y", n(*y));
            }
            Control::RepeatedTap {
                key,
                x,
                y,
                rate_hz,
                tap_count,
            } => {
                put("key", s(key));
                put("x", n(*x));
                put("y", n(*y));
                put("rate_hz", n(*rate_hz));
                put("tap_count", Json::Num(*tap_count as f64));
            }
            Control::DPad { keys, x, y, radius } => {
                put("keys", Json::Arr(keys.iter().map(|k| s(k)).collect()));
                put("x", n(*x));
                put("y", n(*y));
                put("radius", n(*radius));
            }
            Control::PanAim {
                key,
                x,
                y,
                sens_x,
                sens_y,
                fire,
                suspend_key,
            } => {
                put("key", s(key));
                put("x", n(*x));
                put("y", n(*y));
                put("sens_x", n(*sens_x));
                put("sens_y", n(*sens_y));
                match fire {
                    Some((fx, fy)) => put("fire", Json::Arr(vec![n(*fx), n(*fy)])),
                    None => put("fire", Json::Null),
                }
                match suspend_key {
                    Some(k) => put("suspend_key", s(k)),
                    None => put("suspend_key", Json::Null),
                }
            }
            Control::FreeLook {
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
                ..
            } => {
                put("key", s(key));
                put("x", n(*x));
                put("y", n(*y));
                put("sensitivity", n(*sensitivity));
                if let Control::SkillPad {
                    cast,
                    cancel_key,
                    stop_movement,
                    dead_zone,
                    ..
                } = self
                {
                    put("cast", s(cast.as_str()));
                    match cancel_key {
                        Some(k) => put("cancel_key", s(k)),
                        None => put("cancel_key", Json::Null),
                    }
                    put("stop_movement", Json::Bool(*stop_movement));
                    put("dead_zone", n(*dead_zone));
                }
            }
            Control::MobaDPad { key, x, y, radius } => {
                put("key", s(key));
                put("x", n(*x));
                put("y", n(*y));
                put("radius", n(*radius));
            }
            Control::Swipe {
                key,
                x1,
                y1,
                x2,
                y2,
            } => {
                put("key", s(key));
                put("x1", n(*x1));
                put("y1", n(*y1));
                put("x2", n(*x2));
                put("y2", n(*y2));
            }
            Control::Zoom {
                key_in,
                key_out,
                x,
                y,
                distance,
            } => {
                put("key_in", s(key_in));
                put("key_out", s(key_out));
                put("x", n(*x));
                put("y", n(*y));
                put("distance", n(*distance));
            }
            Control::Tilt { key, x, y, dx, dy } => {
                put("key", s(key));
                put("x", n(*x));
                put("y", n(*y));
                put("dx", n(*dx));
                put("dy", n(*dy));
            }
            Control::Rotate {
                key,
                x,
                y,
                radius,
                degrees,
            } => {
                put("key", s(key));
                put("x", n(*x));
                put("y", n(*y));
                put("radius", n(*radius));
                put("degrees", n(*degrees));
            }
            Control::Script { key, steps } => {
                put("key", s(key));
                put(
                    "steps",
                    Json::Arr(
                        steps
                            .iter()
                            .map(|st| {
                                Json::Obj(vec![
                                    ("x".into(), n(st.x)),
                                    ("y".into(), n(st.y)),
                                    ("delay_ms".into(), Json::Num(st.delay_ms as f64)),
                                ])
                            })
                            .collect(),
                    ),
                );
            }
        }
        Json::Obj(o)
    }

    pub fn from_json(j: &Json) -> Result<Control, String> {
        let ty = j.get("type").and_then(|t| t.as_str()).unwrap_or("");
        let key = j.get_str("key", "");
        let f = |k: &str, d: f32| j.get_num(k, d as f64) as f32;
        let opt_key = |k: &str| -> Option<String> {
            j.get(k)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        };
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
                tap_count: j.get_num("tap_count", 0.0) as u32,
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
                    .unwrap_or_else(|| ["W".into(), "S".into(), "A".into(), "D".into()]);
                Ok(Control::DPad {
                    keys,
                    x: f("x", 0.25),
                    y: f("y", 0.75),
                    radius: f("radius", 0.08),
                })
            }
            "pan-aim" => {
                let legacy = f("sensitivity", 1.0);
                let fire = match j.get("fire").and_then(|v| v.as_arr()) {
                    Some(a) if a.len() == 2 => Some((
                        a[0].as_num().unwrap_or(0.0) as f32,
                        a[1].as_num().unwrap_or(0.0) as f32,
                    )),
                    _ if j.get("fire_x").and_then(|v| v.as_num()).is_some() => {
                        Some((f("fire_x", 0.9), f("fire_y", 0.7)))
                    }
                    _ => None,
                };
                Ok(Control::PanAim {
                    key,
                    x: f("x", 0.5),
                    y: f("y", 0.5),
                    sens_x: j.get_num("sens_x", j.get_num("sensitivity_x", legacy as f64))
                        as f32,
                    sens_y: j.get_num("sens_y", j.get_num("sensitivity_y", legacy as f64))
                        as f32,
                    fire,
                    suspend_key: opt_key("suspend_key"),
                })
            }
            "free-look" => Ok(Control::FreeLook {
                key,
                x: f("x", 0.5),
                y: f("y", 0.5),
                sensitivity: f("sensitivity", 1.0),
            }),
            "moba-dpad" => Ok(Control::MobaDPad {
                key,
                x: f("x", 0.25),
                y: f("y", 0.7),
                radius: f("radius", 0.1),
            }),
            "skill-pad" => Ok(Control::SkillPad {
                key,
                x: f("x", 0.8),
                y: f("y", 0.8),
                sensitivity: f("sensitivity", 1.0),
                cast: CastMode::parse(j.get_str("cast", "quick").as_str()),
                cancel_key: opt_key("cancel_key"),
                stop_movement: j.get_bool("stop_movement", false),
                dead_zone: f("dead_zone", 0.0),
            }),
            "swipe" => Ok(Control::Swipe {
                key,
                x1: f("x1", 0.4),
                y1: f("y1", 0.5),
                x2: f("x2", 0.6),
                y2: f("y2", 0.5),
            }),
            "zoom" => Ok(Control::Zoom {
                key_in: j.get_str("key_in", "WheelUp"),
                key_out: j.get_str("key_out", "WheelDown"),
                x: f("x", 0.5),
                y: f("y", 0.5),
                distance: f("distance", 0.1),
            }),
            "tilt" => Ok(Control::Tilt {
                key,
                x: f("x", 0.5),
                y: f("y", 0.5),
                dx: f("dx", 0.1),
                dy: f("dy", 0.0),
            }),
            "rotate" => Ok(Control::Rotate {
                key,
                x: f("x", 0.5),
                y: f("y", 0.5),
                radius: f("radius", 0.1),
                degrees: f("degrees", 90.0),
            }),
            "script" => {
                let steps = j
                    .get("steps")
                    .and_then(|s| s.as_arr())
                    .map(|a| {
                        a.iter()
                            .map(|st| ScriptStep {
                                x: st.get_num("x", 0.5) as f32,
                                y: st.get_num("y", 0.5) as f32,
                                delay_ms: st.get_num("delay_ms", 100.0) as u64,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(Control::Script { key, steps })
            }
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
            ("show_keys".into(), Json::Bool(self.show_keys)),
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
            show_keys: j.get_bool("show_keys", true),
        })
    }

    pub fn to_string(&self) -> String {
        self.to_json().to_string()
    }

    pub fn parse(s: &str) -> Result<Scheme, String> {
        Scheme::from_json(&crate::json::parse(s)?)
    }
}
