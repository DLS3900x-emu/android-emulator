//! ARM GICv2 interrupt controller (distributor + CPU interface).
//!
//! Register model per the GICv2 architecture specification: 96 interrupt
//! lines (SGI 0-15, PPI 16-31, SPI 32-95), level-sensitive sampling from the
//! shared [`IrqLines`] bitmap, priority-based acknowledge.
//!
//! MMIO layout (one window covering both frames):
//! * `0x00000..0x0ffff` — GICD (distributor)
//! * `0x10000..0x1ffff` — GICC (CPU interface)

use crate::irq::IrqLines;
use emu_core::{BusError, MemSize, MmioDevice};

pub const NUM_IRQS: usize = 96;

pub struct GicV2 {
    irqs: IrqLines,
    /// GICD_CTLR: bit 0 = enable group 0.
    gicd_ctlr: u32,
    /// GICC_CTLR: bit 0 = enable signaling.
    gicc_ctlr: u32,
    /// GICC_PMR: priority mask (interrupts with priority < pmr pass).
    gicc_pmr: u32,
    gicc_bpr: u32,
    enabled: [bool; NUM_IRQS],
    pending: [bool; NUM_IRQS],
    active: [bool; NUM_IRQS],
    /// Priority per interrupt (lower value = higher priority).
    priority: [u8; NUM_IRQS],
    /// Interrupt configuration: 0 = level, 1 = edge (ICFGR).
    edge: [bool; NUM_IRQS],
}

impl GicV2 {
    pub fn new(irqs: IrqLines) -> Self {
        let mut priority = [0u8; NUM_IRQS];
        priority.fill(0xa0);
        GicV2 {
            irqs,
            gicd_ctlr: 0,
            gicc_ctlr: 0,
            gicc_pmr: 0,
            gicc_bpr: 0,
            enabled: [false; NUM_IRQS],
            pending: [false; NUM_IRQS],
            active: [false; NUM_IRQS],
            priority,
            edge: [false; NUM_IRQS],
        }
    }

    /// Latch level-sensitive lines into the pending state (called each tick).
    fn sample_lines(&mut self) {
        let mask = self.irqs.mask();
        for irq in 0..NUM_IRQS.min(64) {
            if mask & (1u64 << irq) != 0 {
                self.pending[irq] = true;
            } else if !self.edge[irq] {
                // Level deasserted: drop pending unless already active.
                if !self.active[irq] {
                    self.pending[irq] = false;
                }
            }
        }
    }

    /// Find the best interrupt to acknowledge: pending, enabled, not active,
    /// priority passing the PMR. Lowest priority value wins; ties by id.
    fn best_irq(&self) -> Option<usize> {
        let pmr = self.gicc_pmr as u8;
        let mut best: Option<usize> = None;
        for irq in 0..NUM_IRQS {
            if self.pending[irq] && self.enabled[irq] && !self.active[irq] {
                let prio = self.priority[irq];
                if prio < pmr || pmr == 0 {
                    best = match best {
                        Some(b) if self.priority[b] <= prio => Some(b),
                        _ => Some(irq),
                    };
                }
            }
        }
        best
    }

    fn read_gicd(&mut self, offset: u64) -> u64 {
        match offset {
            0x000 => self.gicd_ctlr as u64,
            0x004 => 2, // TYPER: ITLinesNumber = 2 (96 IRQs)
            0x008 => 0x043b, // IIDR
            0x100..=0x11c => {
                // ISENABLER (read = enabled bits)
                let reg = ((offset - 0x100) / 4) as usize;
                let mut v = 0u32;
                for bit in 0..32 {
                    let irq = reg * 32 + bit;
                    if irq < NUM_IRQS && self.enabled[irq] {
                        v |= 1 << bit;
                    }
                }
                v as u64
            }
            0x200..=0x21c => {
                // ISPENDR
                let reg = ((offset - 0x200) / 4) as usize;
                let mut v = 0u32;
                for bit in 0..32 {
                    let irq = reg * 32 + bit;
                    if irq < NUM_IRQS && self.pending[irq] {
                        v |= 1 << bit;
                    }
                }
                v as u64
            }
            0x400..=0x45f => self.priority[offset as usize - 0x400] as u64,
            0xc00..=0xc17 => {
                let byte = (offset - 0xc00) as usize;
                let mut v = 0u32;
                for i in 0..8 {
                    let irq = byte * 8 + i;
                    if irq < NUM_IRQS && self.edge[irq] {
                        v |= 1 << (i * 2 + 1);
                    }
                }
                v as u64
            }
            _ => 0,
        }
    }

    fn write_gicd(&mut self, offset: u64, val: u64) {
        let val = val as u32;
        match offset {
            0x000 => self.gicd_ctlr = val & 1,
            0x100..=0x11c => {
                let reg = ((offset - 0x100) / 4) as usize;
                for bit in 0..32 {
                    let irq = reg * 32 + bit;
                    if irq < NUM_IRQS && val & (1 << bit) != 0 {
                        self.enabled[irq] = true;
                    }
                }
            }
            0x180..=0x19c => {
                let reg = ((offset - 0x180) / 4) as usize;
                for bit in 0..32 {
                    let irq = reg * 32 + bit;
                    if irq < NUM_IRQS && val & (1 << bit) != 0 {
                        self.enabled[irq] = false;
                    }
                }
            }
            0x200..=0x21c => {
                let reg = ((offset - 0x200) / 4) as usize;
                for bit in 0..32 {
                    let irq = reg * 32 + bit;
                    if irq < NUM_IRQS && val & (1 << bit) != 0 {
                        self.pending[irq] = true;
                    }
                }
            }
            0x280..=0x29c => {
                let reg = ((offset - 0x280) / 4) as usize;
                for bit in 0..32 {
                    let irq = reg * 32 + bit;
                    if irq < NUM_IRQS && val & (1 << bit) != 0 {
                        self.pending[irq] = false;
                    }
                }
            }
            0x300..=0x31c => {
                let reg = ((offset - 0x300) / 4) as usize;
                for bit in 0..32 {
                    let irq = reg * 32 + bit;
                    if irq < NUM_IRQS && val & (1 << bit) != 0 {
                        self.active[irq] = true;
                    }
                }
            }
            0x380..=0x39c => {
                let reg = ((offset - 0x380) / 4) as usize;
                for bit in 0..32 {
                    let irq = reg * 32 + bit;
                    if irq < NUM_IRQS && val & (1 << bit) != 0 {
                        self.active[irq] = false;
                    }
                }
            }
            0x400..=0x45f => {
                self.priority[offset as usize - 0x400] = val as u8;
            }
            0xc00..=0xc17 => {
                let byte = (offset - 0xc00) as usize;
                for i in 0..8 {
                    let irq = byte * 8 + i;
                    if irq < NUM_IRQS {
                        self.edge[irq] = val & (1 << (i * 2 + 1)) != 0;
                    }
                }
            }
            _ => {}
        }
    }

    fn read_gicc(&mut self, offset: u64) -> u64 {
        match offset {
            0x00 => self.gicc_ctlr as u64,
            0x04 => self.gicc_pmr as u64,
            0x08 => self.gicc_bpr as u64,
            0x0c => {
                // IAR: acknowledge
                match self.best_irq() {
                    Some(irq) => {
                        self.active[irq] = true;
                        self.pending[irq] = false;
                        irq as u64
                    }
                    None => 1023, // spurious
                }
            }
            _ => 0,
        }
    }

    fn write_gicc(&mut self, offset: u64, val: u64) {
        let val = val as u32;
        match offset {
            0x00 => self.gicc_ctlr = val & 1,
            0x04 => self.gicc_pmr = val & 0xff,
            0x08 => self.gicc_bpr = val & 7,
            0x10 => {
                // EOIR: complete
                let irq = (val & 0x3ff) as usize;
                if irq < NUM_IRQS {
                    self.active[irq] = false;
                    // Level-triggered: re-pend if the line is still asserted.
                    if !self.edge[irq] && self.irqs.get(irq as u32) {
                        self.pending[irq] = true;
                    }
                }
            }
            _ => {}
        }
    }
}

impl MmioDevice for GicV2 {
    fn name(&self) -> &str {
        "gicv2"
    }

    fn read(&mut self, offset: u64, size: MemSize) -> Result<u64, BusError> {
        let _ = size;
        self.sample_lines();
        Ok(if offset < 0x1_0000 {
            self.read_gicd(offset)
        } else {
            self.read_gicc(offset - 0x1_0000)
        })
    }

    fn write(&mut self, offset: u64, size: MemSize, val: u64) -> Result<(), BusError> {
        let _ = size;
        if offset < 0x1_0000 {
            self.write_gicd(offset, val);
        } else {
            self.write_gicc(offset - 0x1_0000, val);
        }
        Ok(())
    }

    fn tick(&mut self) {
        self.sample_lines();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acknowledge_priority_order() {
        let irqs = IrqLines::new();
        let mut gic = GicV2::new(irqs.clone());
        gic.write(0x000, MemSize::B4, 1).unwrap(); // enable distributor
        gic.write(0x10000, MemSize::B4, 1).unwrap(); // enable CPU iface
        gic.write(0x10004, MemSize::B4, 0xff).unwrap(); // PMR: allow all

        // Enable irq 40 and 33, assert both, prio: 40 wins (lower value).
        gic.write(0x104, MemSize::B4, 1 << 8).unwrap(); // ISENABLER1 bit 8 = irq 40
        gic.write(0x104, MemSize::B4, 1 << 1).unwrap(); // ISENABLER1 bit 1 = irq 33
        gic.write(0x428, MemSize::B4, 0x20).unwrap(); // IPRIORITYR irq 40 = 0x20
        gic.write(0x421, MemSize::B4, 0x80).unwrap(); // IPRIORITYR irq 33 = 0x80

        irqs.set(40, true);
        irqs.set(33, true);
        gic.tick();

        let iar = gic.read(0x1000c, MemSize::B4).unwrap();
        assert_eq!(iar, 40);
        irqs.set(40, false); // device drops its level once serviced
        gic.write(0x10010, MemSize::B4, 40).unwrap(); // EOIR
        let iar2 = gic.read(0x1000c, MemSize::B4).unwrap();
        assert_eq!(iar2, 33);
    }

    #[test]
    fn spurious_when_empty() {
        let irqs = IrqLines::new();
        let mut gic = GicV2::new(irqs);
        gic.write(0x10004, MemSize::B4, 0xff).unwrap();
        assert_eq!(gic.read(0x1000c, MemSize::B4).unwrap(), 1023);
    }
}
