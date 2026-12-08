//! Built-in BlueStacks-style controls presets.

use crate::keymap::{CastMode, Control, Scheme, ScriptStep};

/// WASD movement + aim mode + fire-with-left-click — the classic FPS preset
/// (BlueStacks "shooting mode" with a custom fire point).
pub fn fps_shooter() -> Scheme {
    Scheme {
        name: "FPS Shooter (WASD)".into(),
        controls: vec![
            Control::DPad {
                keys: ["W".into(), "S".into(), "A".into(), "D".into()],
                x: 0.22,
                y: 0.72,
                radius: 0.09,
            },
            Control::PanAim {
                key: "MouseRight".into(),
                x: 0.5,
                y: 0.5,
                sens_x: 1.2,
                sens_y: 1.0,
                fire: Some((0.88, 0.72)), // fire button position
                suspend_key: Some("LeftAlt".into()),
            },
            Control::FreeLook {
                key: "V".into(),
                x: 0.95,
                y: 0.35,
                sensitivity: 1.0,
            },
            Control::Tap {
                key: "Space".into(),
                x: 0.88,
                y: 0.55,
            }, // jump
            Control::Tap {
                key: "Shift".into(),
                x: 0.72,
                y: 0.85,
            }, // crouch
            Control::Tap {
                key: "R".into(),
                x: 0.82,
                y: 0.85,
            }, // reload
            Control::RepeatedTap {
                key: "F".into(),
                x: 0.62,
                y: 0.62,
                rate_hz: 6.0,
                tap_count: 0,
            }, // rapid use
            Control::Script {
                key: "G".into(),
                steps: vec![
                    ScriptStep { x: 0.95, y: 0.9, delay_ms: 120 },  // medkit
                    ScriptStep { x: 0.90, y: 0.9, delay_ms: 260 },  // shield
                ],
            },
        ],
        mouse_sensitivity: 1.0,
        opacity: 0.75,
        tap_passthrough: false,
        show_keys: true,
    }
}

/// MOBA D-pad (360° right-click steering) + quick-cast skill pads with a
/// cancel key — the BlueStacks "MOBA mode" preset.
pub fn moba_skills() -> Scheme {
    Scheme {
        name: "MOBA (Smart Cast)".into(),
        controls: vec![
            Control::MobaDPad {
                key: "MouseRight".into(),
                x: 0.25,
                y: 0.68,
                radius: 0.12,
            },
            Control::SkillPad {
                key: "Q".into(),
                x: 0.78,
                y: 0.78,
                sensitivity: 1.0,
                cast: CastMode::Quick,
                cancel_key: Some("X".into()),
                stop_movement: true,
                dead_zone: 0.02,
            },
            Control::SkillPad {
                key: "E".into(),
                x: 0.88,
                y: 0.66,
                sensitivity: 1.0,
                cast: CastMode::Quick,
                cancel_key: Some("X".into()),
                stop_movement: true,
                dead_zone: 0.02,
            },
            Control::SkillPad {
                key: "R".into(),
                x: 0.88,
                y: 0.54,
                sensitivity: 1.0,
                cast: CastMode::Auto,
                cancel_key: None,
                stop_movement: false,
                dead_zone: 0.0,
            },
            Control::SkillPad {
                key: "F".into(),
                x: 0.92,
                y: 0.42,
                sensitivity: 1.0,
                cast: CastMode::Manual,
                cancel_key: Some("X".into()),
                stop_movement: false,
                dead_zone: 0.02,
            },
            Control::Tap {
                key: "B".into(),
                x: 0.5,
                y: 0.9,
            }, // recall
            Control::Tap {
                key: "Space".into(),
                x: 0.62,
                y: 0.86,
            }, // attack
        ],
        mouse_sensitivity: 1.0,
        opacity: 0.8,
        tap_passthrough: true,
        show_keys: true,
    }
}

/// Movement on the arrow keys, scroll to zoom, swipes / tilt / rotate
/// gestures — for casual games.
pub fn casual_swipes() -> Scheme {
    Scheme {
        name: "Casual (Swipes & Taps)".into(),
        controls: vec![
            Control::DPad {
                keys: [
                    "ArrowUp".into(),
                    "ArrowDown".into(),
                    "ArrowLeft".into(),
                    "ArrowRight".into(),
                ],
                x: 0.2,
                y: 0.8,
                radius: 0.08,
            },
            Control::Zoom {
                key_in: "WheelUp".into(),
                key_out: "WheelDown".into(),
                x: 0.5,
                y: 0.5,
                distance: 0.12,
            },
            Control::Swipe {
                key: "1".into(),
                x1: 0.3,
                y1: 0.5,
                x2: 0.7,
                y2: 0.5,
            },
            Control::Tilt {
                key: "Q".into(),
                x: 0.5,
                y: 0.5,
                dx: -0.12,
                dy: 0.0,
            },
            Control::Tilt {
                key: "E".into(),
                x: 0.5,
                y: 0.5,
                dx: 0.12,
                dy: 0.0,
            },
            Control::Rotate {
                key: "R".into(),
                x: 0.5,
                y: 0.5,
                radius: 0.1,
                degrees: 90.0,
            },
            Control::Tap {
                key: "Space".into(),
                x: 0.5,
                y: 0.5,
            },
        ],
        mouse_sensitivity: 1.0,
        opacity: 0.85,
        tap_passthrough: true,
        show_keys: true,
    }
}

pub fn all() -> Vec<Scheme> {
    vec![
        fps_shooter(),
        moba_skills(),
        casual_swipes(),
        Scheme::default(),
    ]
}
