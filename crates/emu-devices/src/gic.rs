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

// ========================================================================
// GICv3: distributor (v3) + redistributor (GICR), CPU interface via the
// ICC_* system registers in emu-cpu. Interrupt state lives in the shared
// `GicRegs` so sysreg accesses and MMIO see one consistent picture.
// ========================================================================

use emu_cpu::sysreg::SharedGic;
use std::sync::Arc;

/// GICv3 MMIO window: GICD (64K) then GICR control + SGI frames (128K):
/// * `0x00000..0x0ffff` — GICD
/// * `0x10000..0x1ffff` — GICR control frame (per-CPU)
/// * `0x20000..0x2ffff` — GICR SGI/PPI frame (per-CPU)
pub struct GicV3 {
    gic: SharedGic,
    irqs: IrqLines,
    /// GICD_IROUTER storage (routed to this core anyway).
    irouter: [u64; NUM_IRQS],
}

impl GicV3 {
    pub fn new(irqs: IrqLines, gic: SharedGic) -> Self {
        GicV3 {
            gic,
            irqs,
            irouter: [0; NUM_IRQS],
        }
    }

    /// Access the shared core state.
    pub fn shared(&self) -> SharedGic {
        Arc::clone(&self.gic)
    }

    fn sample(&self) {
        self.gic.lock().unwrap().sample_lines(self.irqs.mask());
    }

    fn bits_of<T: Copy, const N: usize>(
        arr: &[T; N],
        reg: usize,
        get: impl Fn(T) -> bool,
    ) -> u32 {
        let mut v = 0u32;
        for bit in 0..32 {
            let irq = reg * 32 + bit;
            if irq < N && get(arr[irq]) {
                v |= 1 << bit;
            }
        }
        v
    }

    fn set_bits<T, const N: usize>(arr: &mut [T; N], reg: usize, val: u32, set: impl Fn(&mut T, bool)) {
        for bit in 0..32 {
            let irq = reg * 32 + bit;
            if irq < N {
                set(&mut arr[irq], val & (1 << bit) != 0);
            }
        }
    }
}

impl MmioDevice for GicV3 {
    fn name(&self) -> &str {
        "gic-v3"
    }

    fn read(&mut self, offset: u64, _size: MemSize) -> Result<u64, BusError> {
        self.sample();
        let g = self.gic.lock().unwrap();
        let v = match offset {
            // ---- GICD ----
            0x0000 => g.gicd_ctlr as u64,
            0x004 => 2,    // TYPER: ITLinesNumber = 2 (96 IRQs)
            0x008 => 0x043b, // IIDR
            0x080..=0x09c => {
                // IGROUPR: all interrupts are Group 1 in this model
                0xffff_ffff
            }
            0x100..=0x11c => {
                let reg = ((offset - 0x100) / 4) as usize;
                Self::bits_of(&g.enabled, reg, |b| b) as u64
            }
            0x180..=0x19c => {
                let reg = ((offset - 0x180) / 4) as usize;
                Self::bits_of(&g.enabled, reg, |b| b) as u64
            }
            0x200..=0x21c => {
                let reg = ((offset - 0x200) / 4) as usize;
                Self::bits_of(&g.pending, reg, |b| b) as u64
            }
            0x280..=0x29c => {
                let reg = ((offset - 0x280) / 4) as usize;
                Self::bits_of(&g.pending, reg, |b| b) as u64
            }
            0x300..=0x31c => {
                let reg = ((offset - 0x300) / 4) as usize;
                Self::bits_of(&g.active, reg, |b| b) as u64
            }
            0x380..=0x39c => {
                let reg = ((offset - 0x380) / 4) as usize;
                Self::bits_of(&g.active, reg, |b| b) as u64
            }
            0x400..=0x45f => g.priority[(offset - 0x400) as usize] as u64,
            0xc00..=0xc2f => {
                // ICFGR: 2 bits per interrupt
                let reg = ((offset - 0xc00) / 4) as usize;
                let mut v = 0u32;
                for bit in 0..16 {
                    let irq = reg * 16 + bit;
                    if irq < NUM_IRQS && g.edge[irq] {
                        v |= 2 << (bit * 2);
                    }
                }
                v as u64
            }
            0x6000..=0x62fc if (offset - 0x6000) % 8 == 0 => {
                let irq = ((offset - 0x6000) / 8) as usize;
                self.irouter.get(irq).copied().unwrap_or(0)
            }
            // ---- GICR control frame ----
            0x10000 => g.gicr_ctlr as u64,
            0x10004 => 0x043b, // GICR_IIDR
            0x10008 => {
                // GICR_TYPER: Last = 1 (single redistributor), CPU0
                0x10
            }
            0x1000c => 0, // GICR_TYPER high
            0x10014 => (g.gicr_waker & 2) as u64, // CA mirrors PS
            0x10070 | 0x10078 => 0, // PROPBASE / PENDBASER
            // ---- GICR SGI/PPI frame ----
            0x20080 => 0xffff_ffff, // GICR_IGROUPR0: all Group 1
            0x20100 => Self::bits_of(&g.enabled, 0, |b| b) as u64,
            0x20180 => Self::bits_of(&g.enabled, 0, |b| b) as u64,
            0x20200 => Self::bits_of(&g.pending, 0, |b| b) as u64,
            0x20280 => Self::bits_of(&g.pending, 0, |b| b) as u64,
            0x20300 => Self::bits_of(&g.active, 0, |b| b) as u64,
            0x20380 => Self::bits_of(&g.active, 0, |b| b) as u64,
            0x20400..=0x2041f => g.priority[(offset - 0x20400) as usize] as u64,
            0x20c00..=0x20c07 => {
                let reg = ((offset - 0x20c00) / 4) as usize;
                let mut v = 0u32;
                for bit in 0..16 {
                    let irq = reg * 16 + bit;
                    if irq < NUM_IRQS && g.edge[irq] {
                        v |= 2 << (bit * 2);
                    }
                }
                v as u64
            }
            0x20d00 => 0, // GICR_IGRPMODR0
            0x20e00 => 0, // GICR_NSACR
            _ => 0,
        };
        Ok(v)
    }

    fn write(&mut self, offset: u64, _size: MemSize, val: u64) -> Result<(), BusError> {
        self.sample();
        let mut g = self.gic.lock().unwrap();
        match offset {
            // ---- GICD ----
            0x000 => g.gicd_ctlr = val as u32 & 0x7f, // RWP (bit 31) reads 0
            0x080..=0x09c => {} // IGROUPR: fixed Group 1
            0x100..=0x11c => {
                let reg = ((offset - 0x100) / 4) as usize;
                Self::set_bits(&mut g.enabled, reg, val as u32, |b, v| *b |= v);
            }
            0x180..=0x19c => {
                let reg = ((offset - 0x180) / 4) as usize;
                Self::set_bits(&mut g.enabled, reg, val as u32, |b, v| {
                    if v {
                        *b = false
                    }
                });
            }
            0x200..=0x21c => {
                let reg = ((offset - 0x200) / 4) as usize;
                Self::set_bits(&mut g.pending, reg, val as u32, |b, v| *b |= v);
            }
            0x280..=0x29c => {
                let reg = ((offset - 0x280) / 4) as usize;
                Self::set_bits(&mut g.pending, reg, val as u32, |b, v| {
                    if v {
                        *b = false
                    }
                });
            }
            0x300..=0x31c => {
                let reg = ((offset - 0x300) / 4) as usize;
                Self::set_bits(&mut g.active, reg, val as u32, |b, v| *b |= v);
            }
            0x380..=0x39c => {
                let reg = ((offset - 0x380) / 4) as usize;
                Self::set_bits(&mut g.active, reg, val as u32, |b, v| {
                    if v {
                        *b = false
                    }
                });
            }
            0x400..=0x45f => g.priority[(offset - 0x400) as usize] = val as u8,
            0xc00..=0xc2f => {
                let reg = ((offset - 0xc00) / 4) as usize;
                for bit in 0..16 {
                    let irq = reg * 16 + bit;
                    if irq < NUM_IRQS {
                        g.edge[irq] = (val >> (bit * 2)) & 2 != 0;
                    }
                }
            }
            0x6000..=0x62fc if (offset - 0x6000) % 8 == 0 => {
                let irq = ((offset - 0x6000) / 8) as usize;
                if irq < NUM_IRQS {
                    self.irouter[irq] = val;
                }
            }
            // ---- GICR control frame ----
            0x10000 => g.gicr_ctlr = val as u32,
            0x10014 => g.gicr_waker = val as u32 & 2, // ProcessorSleep
            0x10070 | 0x10078 => {} // PROPBASE / PENDBASER: RAZ
            // ---- GICR SGI/PPI frame ----
            0x20080 => {} // GICR_IGROUPR0: fixed Group 1
            0x20100 => Self::set_bits(&mut g.enabled, 0, val as u32, |b, v| *b |= v),
            0x20180 => Self::set_bits(&mut g.enabled, 0, val as u32, |b, v| {
                if v {
                    *b = false
                }
            }),
            0x20200 => Self::set_bits(&mut g.pending, 0, val as u32, |b, v| *b |= v),
            0x20280 => Self::set_bits(&mut g.pending, 0, val as u32, |b, v| {
                if v {
                    *b = false
                }
            }),
            0x20300 => Self::set_bits(&mut g.active, 0, val as u32, |b, v| *b |= v),
            0x20380 => Self::set_bits(&mut g.active, 0, val as u32, |b, v| {
                if v {
                    *b = false
                }
            }),
            0x20400..=0x2041f => g.priority[(offset - 0x20400) as usize] = val as u8,
            0x20c00..=0x20c07 => {
                let reg = ((offset - 0x20c00) / 4) as usize;
                for bit in 0..16 {
                    let irq = reg * 16 + bit;
                    if irq < NUM_IRQS {
                        g.edge[irq] = (val >> (bit * 2)) & 2 != 0;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn tick(&mut self) {
        self.sample();
    }
}

#[cfg(test)]
mod gicv3_tests {
    use super::*;
    use crate::vm::default_machine;
    use emu_core::ExitReason;
    use emu_cpu::sysreg::GicRegs;
    use std::sync::Mutex;

    fn gic3() -> (GicV3, SharedGic) {
        let core: SharedGic = Arc::new(Mutex::new(GicRegs::default()));
        let dev = GicV3::new(IrqLines::new(), core.clone());
        (dev, core)
    }

    #[test]
    fn gicr_typer_last_and_waker() {
        let (mut dev, core) = gic3();
        // single redistributor, Last = 1, CPU 0
        assert_eq!(dev.read(0x10008, MemSize::B8).unwrap(), 0x10);
        // WAKER: write ProcessorSleep = 0 -> ChildrenAsleep reads 0
        dev.write(0x10014, MemSize::B4, 0).unwrap();
        assert_eq!(dev.read(0x10014, MemSize::B4).unwrap(), 0);
        drop(core);
    }

    #[test]
    fn gicr_sgippi_enable_and_prio() {
        let (mut dev, core) = gic3();
        // enable PPI 30 via GICR_ISENABLER0
        dev.write(0x20100, MemSize::B4, 1 << 30).unwrap();
        assert!(core.lock().unwrap().enabled[30]);
        assert_eq!(dev.read(0x20100, MemSize::B4).unwrap(), 1 << 30);
        // priority byte
        dev.write(0x2041e, MemSize::B1, 0x40).unwrap();
        assert_eq!(core.lock().unwrap().priority[30], 0x40);
        // disable again via ICENABLER0
        dev.write(0x20180, MemSize::B4, 1 << 30).unwrap();
        assert!(!core.lock().unwrap().enabled[30]);
    }

    #[test]
    fn gicd_ctlr_and_ipriority_spi() {
        let (mut dev, core) = gic3();
        dev.write(0x0, MemSize::B4, 0x23).unwrap();
        assert_eq!(dev.read(0x0, MemSize::B4).unwrap(), 0x23); // no RWP stickiness
        dev.write(0x400 + 33, MemSize::B1, 0x80).unwrap();
        assert_eq!(core.lock().unwrap().priority[33], 0x80);
    }

    #[test]
    fn irq_delivery_sgi_end_to_end() {
        // Full chain: program enables the GIC via GICR/GICD-less ICC paths,
        // pends SGI 15 to itself, unmasks PSTATE.I — the CPU must vector to
        // VBAR + 0x280, where the handler writes exit code 0 to the finisher.
        let (mut m, _h) = default_machine(2 * 1024 * 1024);
        #[allow(clippy::unusual_byte_groupings)]
        let prog: [u32; 16] = [
            0xD2A8_0000, // movz x0, #0x4000, lsl #16
            0xF282_0000, // movk x0, #0x1000          -> x0 = 0x40001000
            0xD518_C000, // msr vbar_el1, x0
            0xD280_1E01, // movz x1, #0xf0
            0xD518_4601, // msr icc_pmr_el1, x1
            0xD280_0021, // movz x1, #1
            0xD518_CCE1, // msr icc_igrpen1_el1, x1
            0xD2A1_0044, // movz x4, #0x0802, lsl #16
            0xF280_2004, // movk x4, #0x0100          -> x4 = GICR_ISENABLER0 (0x08020100)
            0xD290_0005, // movz x5, #0x8000          -> SGI 15
            0xF900_0085, // str x5, [x4]              -> enable SGI 15
            0xD280_01E1, // movz x1, #15
            0xF2A0_0021, // movk x1, #1, lsl #16      -> x1 = 0x1000f
            0xD518_CBA1, // msr icc_sgi1r_el1, x1     -> pend SGI 15
            0xD503_42FF, // msr daifclr, #2           -> unmask IRQ
            0x1400_0000, // b .                       (fail path spins)
        ];
        let handler: [u32; 3] = [
            0xD2A0_0202, // movz x2, #0x10, lsl #16   -> finisher @ 0x100000
            0xD280_0003, // movz x3, #0               -> pass code
            0xF900_0043, // str x3, [x2]
        ];
        for (i, w) in prog.iter().enumerate() {
            m.bus
                .write_bytes(0x4000_0000 + (i as u64) * 4, &w.to_le_bytes())
                .unwrap();
        }
        for (i, w) in handler.iter().enumerate() {
            m.bus
                .write_bytes(0x4000_1280 + (i as u64) * 4, &w.to_le_bytes())
                .unwrap();
        }
        m.cpu.pc = 0x4000_0000;
        let r = m.run(1000);
        match r.reason {
            ExitReason::Device { code } => assert_eq!(code, 0, "IRQ handler did not run"),
            other => panic!("machine stopped early: {:?}", other),
        }
    }
}

