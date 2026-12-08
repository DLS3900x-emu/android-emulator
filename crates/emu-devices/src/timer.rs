//! ARM generic timer (CNTP / CNTV) — interrupt generation device.
//!
//! The counter itself lives in the CPU's system register file (read through
//! CNTPCT_EL0); this device owns the compare/Control state via a shared
//! [`TimerRegs`] and asserts PPI 30 (CNTP) / PPI 27 (CNTV) on expiry.
//! An MMIO view of the same registers is provided for firmware convenience.

use crate::irq::IrqLines;
use emu_core::{BusError, MemSize, MmioDevice};
use emu_cpu::sysreg::{SharedCounter, SharedTimer};
use std::sync::atomic::Ordering;

pub struct GenericTimer {
    counter: SharedCounter,
    regs: SharedTimer,
    irqs: IrqLines,
    irq_ntp: u32,
    irq_vt: u32,
}

impl GenericTimer {
    pub fn new(
        counter: SharedCounter,
        regs: SharedTimer,
        irqs: IrqLines,
        irq_ntp: u32,
        irq_vt: u32,
    ) -> Self {
        GenericTimer {
            counter,
            regs,
            irqs,
            irq_ntp,
            irq_vt,
        }
    }

    fn update_irqs(&mut self) {
        let now = self.counter.load(Ordering::Relaxed);
        let t = self.regs.lock().unwrap();
        let ntp_fired = t.ctl & 1 != 0 && t.ctl & 2 == 0 && now >= t.cval;
        let vt_fired = t.vctl & 1 != 0 && t.vctl & 2 == 0 && now >= t.vcval;
        drop(t);
        self.irqs.set(self.irq_ntp, ntp_fired);
        self.irqs.set(self.irq_vt, vt_fired);
    }
}

impl MmioDevice for GenericTimer {
    fn name(&self) -> &str {
        "timer"
    }

    fn read(&mut self, offset: u64, _size: MemSize) -> Result<u64, BusError> {
        let now = self.counter.load(Ordering::Relaxed);
        let t = self.regs.lock().unwrap();
        Ok(match offset {
            0x00 => (t.cval.wrapping_sub(now)) as u32 as u64, // CNTP_TVAL
            0x08 => t.ctl & 0x7,                              // CNTP_CTL
            0x10 => t.cval,                                   // CNTP_CVAL
            0x18 => (t.vcval.wrapping_sub(now)) as u32 as u64, // CNTV_TVAL
            0x20 => t.vctl & 0x7,
            0x28 => t.vcval,
            _ => 0,
        })
    }

    fn write(&mut self, offset: u64, _size: MemSize, val: u64) -> Result<(), BusError> {
        let now = self.counter.load(Ordering::Relaxed);
        {
            let mut t = self.regs.lock().unwrap();
            match offset {
                0x00 => t.cval = now.wrapping_add((val as u32 as i32) as i64 as u64),
                0x08 => t.ctl = val & 0x7,
                0x10 => t.cval = val,
                0x18 => t.vcval = now.wrapping_add((val as u32 as i32) as i64 as u64),
                0x20 => t.vctl = val & 0x7,
                0x28 => t.vcval = val,
                _ => {}
            }
        }
        self.update_irqs();
        Ok(())
    }

    fn tick(&mut self) {
        self.update_irqs();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emu_cpu::sysreg::TimerRegs;
    use std::sync::{Arc, Mutex};

    #[test]
    fn fires_on_expiry() {
        let counter: SharedCounter = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let regs: SharedTimer = Arc::new(Mutex::new(TimerRegs::default()));
        let irqs = IrqLines::new();
        let mut t = GenericTimer::new(counter.clone(), regs.clone(), irqs.clone(), 30, 27);

        // Program compare at 100, enable, unmask.
        regs.lock().unwrap().cval = 100;
        regs.lock().unwrap().ctl = 1; // enable, not masked
        t.tick();
        assert!(!irqs.get(30));

        counter.store(100, Ordering::Relaxed);
        t.tick();
        assert!(irqs.get(30));
    }
}
