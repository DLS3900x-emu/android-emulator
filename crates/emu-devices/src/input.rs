//! Guest input device: a queue of touch events injected by the UI layer.
//!
//! MMIO registers:
//! * `0x00` STATUS (RO) — number of queued events
//! * `0x08` POP (RO) — returns the next packed event and dequeues it
//!   (0 when empty)
//!
//! Packed event (u64):
//! `type:8 | id:8 | x:12 | y:12 | aux:24` — type 1 = touch down,
//! 2 = touch move, 3 = touch up; x/y normalized 0..4095 over the display.

use emu_core::{BusError, MemSize, MmioDevice};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

pub type SharedInput = Arc<Mutex<VecDeque<u64>>>;

pub fn new_queue() -> SharedInput {
    Arc::new(Mutex::new(VecDeque::new()))
}

/// Pack a touch event. `x`/`y` are normalized (0..1).
pub fn pack_touch(kind: u32, id: u32, x: f32, y: f32) -> u64 {
    let px = ((x.clamp(0.0, 1.0)) * 4095.0) as u64;
    let py = ((y.clamp(0.0, 1.0)) * 4095.0) as u64;
    ((kind as u64) & 0xff) << 56 | ((id as u64) & 0xff) << 48 | px << 36 | py << 24
}

pub const KIND_DOWN: u32 = 1;
pub const KIND_MOVE: u32 = 2;
pub const KIND_UP: u32 = 3;

pub struct InputDevice {
    queue: SharedInput,
}

impl InputDevice {
    pub fn new(queue: SharedInput) -> Self {
        InputDevice { queue }
    }

    pub fn shared(&self) -> SharedInput {
        Arc::clone(&self.queue)
    }
}

impl MmioDevice for InputDevice {
    fn name(&self) -> &str {
        "input"
    }

    fn read(&mut self, offset: u64, _size: MemSize) -> Result<u64, BusError> {
        let mut q = self.queue.lock().unwrap();
        Ok(match offset {
            0x00 => q.len() as u64,
            0x08 => q.pop_front().unwrap_or(0),
            _ => 0,
        })
    }

    fn write(&mut self, offset: u64, _size: MemSize, _val: u64) -> Result<(), BusError> {
        if offset == 0x0c {
            // CLEAR: drop all queued events
            self.queue.lock().unwrap().clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fb::{Screen, SharedScreen};
    use std::sync::Mutex;

    #[test]
    fn queue_pop_and_clear() {
        let q = new_queue();
        let mut dev = InputDevice::new(q.clone());
        assert_eq!(dev.read(0x00, MemSize::B8).unwrap(), 0);
        assert_eq!(dev.read(0x08, MemSize::B8).unwrap(), 0);
        q.lock().unwrap().push_back(pack_touch(KIND_DOWN, 1, 0.5, 0.25));
        q.lock().unwrap().push_back(pack_touch(KIND_UP, 1, 0.0, 0.0));
        assert_eq!(dev.read(0x00, MemSize::B8).unwrap(), 2);
        let ev = dev.read(0x08, MemSize::B8).unwrap();
        assert_eq!(ev >> 56, KIND_DOWN as u64);
        assert_eq!((ev >> 48) & 0xff, 1); // id
        let x = ((ev >> 36) & 0xfff) as f32 / 4095.0;
        assert!((x - 0.5).abs() < 0.002, "{x}");
        assert_eq!(dev.read(0x00, MemSize::B8).unwrap(), 1);
        dev.write(0x0c, MemSize::B8, 0).unwrap();
        assert_eq!(dev.read(0x00, MemSize::B8).unwrap(), 0);
    }

    #[test]
    fn machine_shares_screen_and_input() {
        use crate::default_machine_with_io;
        use emu_core::Bus;
        let screen: SharedScreen = Arc::new(Mutex::new(Screen::new(640, 360)));
        let input = new_queue();
        let (mut m, _h) = default_machine_with_io(8 * 1024 * 1024, screen.clone(), input.clone());
        // guest writes a pixel through the bus at FB_BASE + 0x1000
        m.bus
            .write(emu_core::memmap::FB_BASE + 0x1000, emu_core::MemSize::B4, 0xff112233)
            .unwrap();
        assert_eq!(screen.lock().unwrap().pixels[0], 0x33);
        // UI pushes a touch; the guest reads it from the input device
        input.lock().unwrap().push_back(pack_touch(KIND_DOWN, 2, 1.0, 1.0));
        let status = m.bus.read(emu_core::memmap::INPUT_BASE, emu_core::MemSize::B8).unwrap();
        assert_eq!(status, 1);
    }
}
