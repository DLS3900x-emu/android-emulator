//! Built-in BlueStacks-style controls presets.

use crate::keymap::{Control, Scheme};

/// WASD movement + mouse-look + fire — the classic FPS preset.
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
                sensitivity: 1.0,
            },
            Control::Tap {
                key: "MouseLeft".into(),
                x: 0.88,
                y: 0.72,
            }, // fire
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
            }, // rapid use
        ],
        mouse_sensitivity: 1.2,
        opacity: 0.75,
        tap_passthrough: false,
    }
}

/// D-pad + four skill pads with mouse-aimed casts — the MOBA preset.
pub fn moba_skills() -> Scheme {
    Scheme {
        name: "MOBA (Smart Cast)".into(),
        controls: vec![
            Control::DPad {
                keys: ["W".into(), "S".into(), "A".into(), "D".into()],
                x: 0.2,
                y: 0.7,
                radius: 0.1,
            },
            Control::SkillPad {
                key: "Q".into(),
                x: 0.78,
                y: 0.78,
                sensitivity: 1.0,
            },
            Control::SkillPad {
                key: "E".into(),
                x: 0.88,
                y: 0.66,
                sensitivity: 1.0,
            },
            Control::SkillPad {
                key: "R".into(),
                x: 0.88,
                y: 0.54,
                sensitivity: 1.0,
            },
            Control::SkillPad {
                key: "F".into(),
                x: 0.92,
                y: 0.42,
                sensitivity: 1.0,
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
    }
}

/// Movement on the arrow keys, scroll to zoom, swipes for gestures — for
/// casual / puzzle games.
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
            Control::Swipe {
                key: "2".into(),
                x1: 0.7,
                y1: 0.5,
                x2: 0.3,
                y2: 0.5,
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
    }
}

pub fn all() -> Vec<Scheme> {
    vec![fps_shooter(), moba_skills(), casual_swipes(), Scheme::default()]
}
