//! Simple display framebuffer device + shared screen buffer.
//!
//! MMIO (4 KiB register page + pixel window):
//! * `0x00` WIDTH  (RO)   `0x04` HEIGHT (RO)   `0x08` STRIDE (RO, bytes)
//! * `0x0c` FORMAT (RO, 1 = XRGB8888)         `0x10` ENABLE (RW)
//! * `0x14` VERSION (RO, bumped on flush)
//! * `0x20` FLUSH (write any value to bump the version)
//! * `0x1000..` pixel data (B,G,R,X per pixel, row-major)
//!
//! The pixel buffer is shared with the UI server, which serves it to the
//! web shell (and performs the initial wallpaper paint when no guest is
//! attached).

use emu_core::{BusError, MemSize, MmioDevice};
use std::sync::{Arc, Mutex};

/// The guest display surface (XRGB8888) shared between the device and the
/// UI layer.
pub struct Screen {
    pub w: u32,
    pub h: u32,
    /// 4 bytes per pixel, row-major, stored B,G,R,X (little-endian XRGB).
    pub pixels: Vec<u8>,
    /// Bumped on flush so clients can skip unchanged frames.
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

    /// Idle wallpaper: gradient + device chrome card (host-side decoration
    /// shown until a guest draws).
    pub fn paint_wallpaper(&mut self) {
        let (w, h) = (self.w, self.h);
        for y in 0..h {
            for x in 0..w {
                let fx = x as f32 / w as f32;
                let fy = y as f32 / h as f32;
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
        let (cw, ch) = (180u32.min(w), 120u32.min(h));
        let (cx, cy) = (w / 2 - cw / 2, h / 2 - ch / 2);
        for y in cy..cy + ch {
            for x in cx..cx + cw {
                let edge = x == cx || x == cx + cw - 1 || y == cy || y == cy + ch - 1;
                let i = ((y * w + x) * 4) as usize;
                if edge {
                    self.pixels[i] = 180;
                    self.pixels[i + 1] = 120;
                    self.pixels[i + 2] = 140;
                } else {
                    self.pixels[i] = 70;
                    self.pixels[i + 1] = 80;
                    self.pixels[i + 2] = 110;
                }
            }
        }
        self.version += 1;
    }

    /// Swap width/height (90-degree rotation) with pixel remap.
    pub fn rotate(&mut self) {
        let (w, h) = (self.w, self.h);
        let mut out = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let src = ((y * w + x) * 4) as usize;
                let dst = (((w - 1 - x) as u64 * h as u64 + y as u64) * 4) as usize;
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

pub type SharedScreen = Arc<Mutex<Screen>>;

/// The MMIO framebuffer device.
pub struct FrameBuffer {
    screen: SharedScreen,
    enable: u32,
}

impl FrameBuffer {
    pub fn new(screen: SharedScreen) -> Self {
        FrameBuffer { screen, enable: 1 }
    }

    pub fn shared(&self) -> SharedScreen {
        Arc::clone(&self.screen)
    }
}

const REG_PIXELS: u64 = 0x1000;

impl MmioDevice for FrameBuffer {
    fn name(&self) -> &str {
        "framebuffer"
    }

    fn read(&mut self, offset: u64, _size: MemSize) -> Result<u64, BusError> {
        let s = self.screen.lock().unwrap();
        Ok(match offset {
            0x00 => s.w as u64,
            0x04 => s.h as u64,
            0x08 => s.w as u64 * 4,
            0x0c => 1, // XRGB8888
            0x10 => self.enable as u64,
            0x14 => s.version,
            r if r >= REG_PIXELS => {
                let idx = (r - REG_PIXELS) as usize;
                if idx + 8 <= s.pixels.len() {
                    u64::from_le_bytes(s.pixels[idx..idx + 8].try_into().unwrap())
                } else if idx < s.pixels.len() {
                    let mut v = [0u8; 8];
                    v[..s.pixels.len() - idx].copy_from_slice(&s.pixels[idx..]);
                    u64::from_le_bytes(v)
                } else {
                    0
                }
            }
            _ => 0,
        })
    }

    fn write(&mut self, offset: u64, _size: MemSize, val: u64) -> Result<(), BusError> {
        let mut s = self.screen.lock().unwrap();
        match offset {
            0x10 => self.enable = val as u32 & 1,
            0x20 => s.version += 1, // FLUSH
            r if r >= REG_PIXELS => {
                let idx = (r - REG_PIXELS) as usize;
                let bytes = val.to_le_bytes();
                for (k, b) in bytes.iter().enumerate() {
                    if idx + k < s.pixels.len() {
                        s.pixels[idx + k] = *b;
                    }
                }
                s.version += 1;
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regs_and_pixel_writes() {
        let screen: SharedScreen = Arc::new(Mutex::new(Screen::new(640, 360)));
        let mut dev = FrameBuffer::new(screen.clone());
        assert_eq!(dev.read(0x00, MemSize::B4).unwrap(), 640);
        assert_eq!(dev.read(0x04, MemSize::B4).unwrap(), 360);
        assert_eq!(dev.read(0x08, MemSize::B4).unwrap(), 2560);
        assert_eq!(dev.read(0x0c, MemSize::B4).unwrap(), 1);
        let v0 = dev.read(0x14, MemSize::B8).unwrap();
        // write a pixel via MMIO (B,G,R,X = 1,2,3,ff)
        dev.write(0x1000, MemSize::B4, 0xff03_0201).unwrap();
        let v1 = dev.read(0x14, MemSize::B8).unwrap();
        assert!(v1 > v0, "flush must bump the version");
        let s = screen.lock().unwrap();
        assert_eq!(&s.pixels[0..4], &[1, 2, 3, 0xff]);
    }

    #[test]
    fn rotate_swaps_dims() {
        let mut s = Screen::new(4, 2);
        for i in 0..8 {
            s.pixels[i * 4] = i as u8; // mark pixel i in the B channel
        }
        s.rotate();
        assert_eq!((s.w, s.h), (2, 4));
        // pixel (0,0) = 0 moved to (0, w-1)... check bijection preserved values
        let mut vals: Vec<u8> = (0..8).map(|i| s.pixels[i * 4]).collect();
        vals.sort();
        assert_eq!(vals, (0..8).collect::<Vec<u8>>());
    }
}
