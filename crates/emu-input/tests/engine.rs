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
            sensitivity: 1.0,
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
            },
        ],
        ..Scheme::default()
    };
    let mut e = KeymapEngine::new(scheme);
    let out = e.handle(&HostEvent::Key { key: "1".into(), down: true }, 0);
    assert_eq!(out.len(), 3);
    let out = e.handle(&HostEvent::Scroll { dy: -1 }, 0);
    assert_eq!(out.len(), 6);
    e.handle(&HostEvent::Key { key: "F".into(), down: true }, 0);
    let out = e.poll(250);
    assert!(!out.is_empty());
    e.handle(&HostEvent::Key { key: "F".into(), down: false }, 250);
    assert!(e.poll(1000).is_empty());
}

#[test]
fn scheme_json_roundtrip() {
    for s in presets::all() {
        let text = s.to_string();
        let back = Scheme::parse(&text).unwrap();
        assert_eq!(s, back, "scheme {} roundtrip", s.name);
    }
}
