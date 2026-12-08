use emu_input::*;

fn tap_scheme() -> Scheme {
    Scheme {
        controls: vec![Control::Tap {
            key: "T".into(),
            x: 0.25,
            y: 0.75,
        }],
        ..Scheme::default()
    }
}

#[test]
fn tap_control_produces_down_up() {
    let mut e = KeymapEngine::new(tap_scheme());
    let out = e.handle(&HostEvent::Key { key: "T".into(), down: true }, 0);
    assert_eq!(
        out,
        vec![
            TouchEvent::Down { id: 1, x: 0.25, y: 0.75 },
            TouchEvent::Up { id: 1 },
        ]
    );
    assert!(e.handle(&HostEvent::Key { key: "T".into(), down: false }, 0).is_empty());
}

#[test]
fn dpad_drag_and_release() {
    let scheme = Scheme {
        controls: vec![Control::DPad {
            keys: ["W".into(), "S".into(), "A".into(), "D".into()],
            x: 0.2,
            y: 0.8,
            radius: 0.1,
        }],
        ..Scheme::default()
    };
    let mut e = KeymapEngine::new(scheme);
    let out = e.handle(&HostEvent::Key { key: "W".into(), down: true }, 0);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0], TouchEvent::Down { id: 1, x: 0.2, y: 0.8 });
    assert_eq!(out[1], TouchEvent::Move { id: 1, x: 0.2, y: 0.7 });
    let out = e.handle(&HostEvent::Key { key: "D".into(), down: true }, 0);
    assert_eq!(out.len(), 1);
    match &out[0] {
        TouchEvent::Move { id: 1, x, y } => {
            assert!((*x - 0.2707).abs() < 1e-3 && (*y - 0.7293).abs() < 1e-3, "{x},{y}");
        }
        other => panic!("{:?}", other),
    }
    e.handle(&HostEvent::Key { key: "W".into(), down: false }, 0);
    let out = e.handle(&HostEvent::Key { key: "D".into(), down: false }, 0);
    assert_eq!(out, vec![TouchEvent::Up { id: 1 }]);
}

#[test]
fn pan_aim_drag_stream() {
    let scheme = Scheme {
        controls: vec![Control::PanAim {
            key: "MouseRight".into(),
            x: 0.5,
            y: 0.5,
            sens_x: 1.0,
            sens_y: 1.0,
            fire: None,
            suspend_key: None,
        }],
        mouse_sensitivity: 1.0,
        ..Scheme::default()
    };
    let mut e = KeymapEngine::new(scheme);
    let out = e.handle(&HostEvent::Key { key: "MouseRight".into(), down: true }, 0);
    assert_eq!(out, vec![TouchEvent::Down { id: 1, x: 0.5, y: 0.5 }]);
    let out = e.apply_look(100.0, -50.0);
    assert_eq!(out.len(), 1);
    match &out[0] {
        TouchEvent::Move { id: 1, x, y } => {
            assert!(*x > 0.5 && *y < 0.5);
        }
        other => panic!("{:?}", other),
    }
    let out = e.handle(&HostEvent::Key { key: "MouseRight".into(), down: false }, 0);
    assert_eq!(out, vec![TouchEvent::Up { id: 1 }]);
}

#[test]
fn fire_with_left_click_in_aim_mode() {
    // BlueStacks shooting mode: LMB taps the fire button while aim is on
    let scheme = Scheme {
        controls: vec![Control::PanAim {
            key: "MouseRight".into(),
            x: 0.5,
            y: 0.5,
            sens_x: 1.0,
            sens_y: 1.0,
            fire: Some((0.9, 0.7)),
            suspend_key: None,
        }],
        tap_passthrough: true,
        ..Scheme::default()
    };
    let mut e = KeymapEngine::new(scheme);
    e.handle(&HostEvent::Key { key: "MouseRight".into(), down: true }, 0);
    let out = e.handle(&HostEvent::Key { key: "MouseLeft".into(), down: true }, 0);
    // fire tap at (0.9, 0.7), NOT at the cursor
    assert_eq!(out, vec![TouchEvent::Down { id: 2, x: 0.9, y: 0.7 }, TouchEvent::Up { id: 2 }]);
}

#[test]
fn moba_dpad_steer_follows_cursor() {
    let scheme = Scheme {
        controls: vec![Control::MobaDPad {
            key: "MouseRight".into(),
            x: 0.3,
            y: 0.7,
            radius: 0.1,
        }],
        ..Scheme::default()
    };
    let mut e = KeymapEngine::new(scheme);
    let out = e.handle(&HostEvent::Key { key: "MouseRight".into(), down: true }, 0);
    assert_eq!(out[0], TouchEvent::Down { id: 1, x: 0.3, y: 0.7 });
    // cursor way right of the anchor: tip capped at radius
    let out = e.handle(&HostEvent::Pointer { x: 0.9, y: 0.7 }, 0);
    match &out[0] {
        TouchEvent::Move { id: 1, x, y } => {
            assert!((*x - 0.4).abs() < 1e-3 && (*y - 0.7).abs() < 1e-3, "{x},{y}");
        }
        other => panic!("{:?}", other),
    }
}

#[test]
fn skill_pad_quick_and_auto() {
    let scheme = Scheme {
        controls: vec![
            Control::SkillPad {
                key: "Q".into(),
                x: 0.8,
                y: 0.8,
                sensitivity: 1.0,
                cast: CastMode::Quick,
                cancel_key: Some("X".into()),
                stop_movement: true,
                dead_zone: 0.05,
            },
            Control::SkillPad {
                key: "W".into(),
                x: 0.9,
                y: 0.9,
                sensitivity: 1.0,
                cast: CastMode::Auto,
                cancel_key: None,
                stop_movement: false,
                dead_zone: 0.0,
            },
        ],
        ..Scheme::default()
    };
    let mut e = KeymapEngine::new(scheme);
    // quick: down on keydown, drag with cursor, up on keyup
    let out = e.handle(&HostEvent::Key { key: "Q".into(), down: true }, 0);
    assert_eq!(out, vec![TouchEvent::Down { id: 1, x: 0.8, y: 0.8 }]);
    // inside the dead zone: stays on the pad
    let out = e.handle(&HostEvent::Pointer { x: 0.82, y: 0.82 }, 0);
    assert_eq!(out, vec![TouchEvent::Move { id: 1, x: 0.8, y: 0.8 }]);
    // outside: drags toward the cursor
    let out = e.handle(&HostEvent::Pointer { x: 0.6, y: 0.8 }, 0);
    assert_eq!(out, vec![TouchEvent::Move { id: 1, x: 0.6, y: 0.8 }]);
    // cancel key kills the cast
    let out = e.handle(&HostEvent::Key { key: "X".into(), down: true }, 0);
    assert_eq!(out, vec![TouchEvent::Up { id: 1 }]);
    // auto: single tap
    let out = e.handle(&HostEvent::Key { key: "W".into(), down: true }, 0);
    assert_eq!(out.len(), 2);
}

#[test]
fn script_runs_taps_on_poll() {
    let scheme = Scheme {
        controls: vec![Control::Script {
            key: "G".into(),
            steps: vec![
                ScriptStep { x: 0.1, y: 0.1, delay_ms: 50 },
                ScriptStep { x: 0.2, y: 0.2, delay_ms: 50 },
            ],
        }],
        ..Scheme::default()
    };
    let mut e = KeymapEngine::new(scheme);
    e.handle(&HostEvent::Key { key: "G".into(), down: true }, 0);
    let out = e.poll(50);
    assert_eq!(out.len(), 2); // first step
    let out = e.poll(100);
    assert_eq!(out.len(), 2); // second step
    assert!(e.poll(200).is_empty()); // done
}

#[test]
fn rotate_gesture_two_fingers() {
    let scheme = Scheme {
        controls: vec![Control::Rotate {
            key: "R".into(),
            x: 0.5,
            y: 0.5,
            radius: 0.1,
            degrees: 90.0,
        }],
        ..Scheme::default()
    };
    let mut e = KeymapEngine::new(scheme);
    let out = e.handle(&HostEvent::Key { key: "R".into(), down: true }, 0);
    assert_eq!(out.len(), 6); // down x2, move x2, up x2
}

#[test]
fn passthrough_tap_and_drag() {
    let mut e = KeymapEngine::new(Scheme::default());
    e.handle(&HostEvent::Pointer { x: 0.3, y: 0.4 }, 0);
    let out = e.handle(&HostEvent::Key { key: "MouseLeft".into(), down: true }, 0);
    assert_eq!(out, vec![TouchEvent::Down { id: 1, x: 0.3, y: 0.4 }]);
    let out = e.handle(&HostEvent::Pointer { x: 0.6, y: 0.4 }, 0);
    assert_eq!(out, vec![TouchEvent::Move { id: 1, x: 0.6, y: 0.4 }]);
    let out = e.handle(&HostEvent::Key { key: "MouseLeft".into(), down: false }, 0);
    assert_eq!(out, vec![TouchEvent::Up { id: 1 }]);
}

#[test]
fn swipe_zoom_and_repeated() {
    let scheme = Scheme {
        controls: vec![
            Control::Swipe {
                key: "1".into(),
                x1: 0.1,
                y1: 0.2,
                x2: 0.9,
                y2: 0.2,
            },
            Control::Zoom {
                key_in: "WheelUp".into(),
                key_out: "WheelDown".into(),
                x: 0.5,
                y: 0.5,
                distance: 0.1,
            },
            Control::RepeatedTap {
                key: "F".into(),
                x: 0.7,
                y: 0.3,
                rate_hz: 10.0,
                tap_count: 3,
            },
        ],
        ..Scheme::default()
    };
    let mut e = KeymapEngine::new(scheme);
    let out = e.handle(&HostEvent::Key { key: "1".into(), down: true }, 0);
    assert_eq!(out.len(), 3);
    let out = e.handle(&HostEvent::Scroll { dy: -1 }, 0);
    assert_eq!(out.len(), 6);
    e.handle(&HostEvent::Key { key: "F".into(), down: true }, 0); // tap 1 of 3
    let out = e.poll(250); // taps 2 and 3 of 3
    assert_eq!(out.len(), 4);
    assert!(e.poll(1000).is_empty()); // count exhausted
}

#[test]
fn scheme_json_roundtrip() {
    for s in presets::all() {
        let text = s.to_string();
        let back = Scheme::parse(&text).unwrap();
        assert_eq!(s, back, "scheme {} roundtrip", s.name);
    }
}

#[test]
fn combo_binding_ctrl_digit() {
    // BlueStacks binds modifier combos like "Ctrl + 8"
    let scheme = Scheme {
        controls: vec![
            Control::Tap {
                key: "Ctrl+8".into(),
                x: 0.3,
                y: 0.3,
            },
            Control::Tap {
                key: "8".into(),
                x: 0.9,
                y: 0.9,
            },
        ],
        ..Scheme::default()
    };
    let mut e = KeymapEngine::new(scheme);
    // bare 8 -> the bare binding
    let out = e.handle(&HostEvent::Key { key: "8".into(), down: true }, 0);
    assert_eq!(out[0], TouchEvent::Down { id: 1, x: 0.9, y: 0.9 });
    // hold Ctrl, press 8 -> the combo binding
    e.handle(&HostEvent::Key { key: "Ctrl".into(), down: true }, 0);
    let out = e.handle(&HostEvent::Key { key: "8".into(), down: true }, 0);
    assert_eq!(out[0], TouchEvent::Down { id: 2, x: 0.3, y: 0.3 });
    // releases resolve through the same combo while Ctrl is held
    let out = e.handle(&HostEvent::Key { key: "8".into(), down: false }, 0);
    assert!(out.is_empty());
    e.handle(&HostEvent::Key { key: "Ctrl".into(), down: false }, 0);
}
