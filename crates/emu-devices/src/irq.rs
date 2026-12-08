//! Shared interrupt line bitmap.
//!
//! Devices assert GIC SPI/PPI lines by setting a bit; the GIC samples the
//! bitmap when acknowledging. Lines are level-sensitive in this model.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Bitset of up to 64 interrupt lines (0..63), shared between devices and GIC.
#[derive(Clone)]
pub struct IrqLines {
    bits: Arc<AtomicU64>,
}

impl IrqLines {
    pub fn new() -> Self {
        IrqLines {
            bits: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Assert or deassert a line.
    pub fn set(&self, irq: u32, level: bool) {
        assert!(irq < 64);
        if level {
            self.bits.fetch_or(1u64 << irq, Ordering::Relaxed);
        } else {
            self.bits.fetch_and(!(1u64 << irq), Ordering::Relaxed);
        }
    }

    /// Current level of one line.
    pub fn get(&self, irq: u32) -> bool {
        self.bits.load(Ordering::Relaxed) & (1u64 << irq) != 0
    }

    /// Raw bitmap.
    pub fn mask(&self) -> u64 {
        self.bits.load(Ordering::Relaxed)
    }
}

impl Default for IrqLines {
    fn default() -> Self {
        Self::new()
    }
}
