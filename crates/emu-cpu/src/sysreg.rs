//! AArch64 system register model.
//!
//! Covers the registers firmware, boot loaders and the Linux kernel touch
//! during early boot. Unknown registers are RAZ/WI (read-as-zero, writes
//! ignored) with readback tracking, which is the pragmatic emulator default.
//!
//! The generic timer (CNTP_*) state is shared with the timer device through
//! [`TimerRegs`] so the device can raise its interrupt line.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// System register key: `(op0, op1, CRn, CRm, op2)` as in the MRS/MSR encoding.
pub type SysRegKey = (u8, u8, u8, u8, u8);

/// Architectural identifiers for well-known registers.
pub mod keys {
    use super::SysRegKey;

    pub const MIDR_EL1: SysRegKey = (3, 0, 0, 0, 0);
    pub const MPIDR_EL1: SysRegKey = (3, 0, 0, 0, 5);
    pub const REVIDR_EL1: SysRegKey = (3, 0, 0, 0, 6);
    pub const ID_AA64PFR0_EL1: SysRegKey = (3, 0, 0, 4, 0);
    pub const ID_AA64PFR1_EL1: SysRegKey = (3, 0, 0, 4, 1);
    pub const ID_AA64DFR0_EL1: SysRegKey = (3, 0, 0, 5, 0);
    pub const ID_AA64DFR1_EL1: SysRegKey = (3, 0, 0, 5, 1);
    pub const ID_AA64ISAR0_EL1: SysRegKey = (3, 0, 0, 6, 0);
    pub const ID_AA64ISAR1_EL1: SysRegKey = (3, 0, 0, 6, 1);
    pub const ID_AA64ISAR2_EL1: SysRegKey = (3, 0, 0, 6, 2);
    pub const ID_AA64MMFR0_EL1: SysRegKey = (3, 0, 0, 7, 0);
    pub const ID_AA64MMFR1_EL1: SysRegKey = (3, 0, 0, 7, 1);
    pub const ID_AA64MMFR2_EL1: SysRegKey = (3, 0, 0, 7, 2);
    pub const ID_AA64ZFR0_EL1: SysRegKey = (3, 0, 0, 4, 4);
    pub const ID_AA64SMFR0_EL1: SysRegKey = (3, 0, 0, 4, 6);

    /// 32-bit ID registers (read by the kernel's cpufeature setup).
    pub const ID_PFR0_EL1: SysRegKey = (3, 0, 0, 1, 0);
    pub const ID_PFR1_EL1: SysRegKey = (3, 0, 0, 1, 1);
    pub const ID_DFR0_EL1: SysRegKey = (3, 0, 0, 1, 2);
    pub const ID_MMFR0_EL1: SysRegKey = (3, 0, 0, 1, 4);
    pub const ID_MMFR1_EL1: SysRegKey = (3, 0, 0, 1, 5);
    pub const ID_MMFR2_EL1: SysRegKey = (3, 0, 0, 1, 6);
    pub const ID_MMFR3_EL1: SysRegKey = (3, 0, 0, 1, 7);
    pub const ID_ISAR0_EL1: SysRegKey = (3, 0, 0, 2, 0);
    pub const ID_ISAR1_EL1: SysRegKey = (3, 0, 0, 2, 1);
    pub const ID_ISAR2_EL1: SysRegKey = (3, 0, 0, 2, 2);
    pub const ID_ISAR3_EL1: SysRegKey = (3, 0, 0, 2, 3);
    pub const ID_ISAR4_EL1: SysRegKey = (3, 0, 0, 2, 4);
    pub const ID_ISAR5_EL1: SysRegKey = (3, 0, 0, 2, 5);
    pub const MVFR0_EL1: SysRegKey = (3, 0, 0, 3, 0);
    pub const MVFR1_EL1: SysRegKey = (3, 0, 0, 3, 1);
    pub const MVFR2_EL1: SysRegKey = (3, 0, 0, 3, 2);

    /// FP status/control — live in the CPU (executor-managed), not this map.
    pub const FPCR: SysRegKey = (3, 3, 4, 4, 0);
    pub const FPSR: SysRegKey = (3, 3, 4, 4, 1);

    pub const CTR_EL0: SysRegKey = (3, 3, 0, 0, 1);
    pub const DCZID_EL0: SysRegKey = (3, 3, 0, 0, 7);

    pub const CCSIDR_EL1: SysRegKey = (3, 1, 0, 0, 0);
    pub const CLIDR_EL1: SysRegKey = (3, 1, 0, 0, 1);
    pub const CSSELR_EL1: SysRegKey = (3, 2, 0, 0, 0);

    pub const CPACR_EL1: SysRegKey = (3, 0, 1, 0, 2);
    pub const SCTLR_EL1: SysRegKey = (3, 0, 1, 0, 0);
    pub const TCR_EL1: SysRegKey = (3, 0, 2, 0, 2);
    pub const TTBR0_EL1: SysRegKey = (3, 0, 2, 0, 0);
    pub const TTBR1_EL1: SysRegKey = (3, 0, 2, 0, 1);
    pub const MAIR_EL1: SysRegKey = (3, 0, 10, 2, 0);
    pub const AMAIR_EL1: SysRegKey = (3, 0, 10, 3, 0);
    pub const CONTEXTIDR_EL1: SysRegKey = (3, 0, 13, 0, 1);
    pub const ESR_EL1: SysRegKey = (3, 0, 5, 2, 0);
    pub const FAR_EL1: SysRegKey = (3, 0, 6, 0, 0);
    pub const AFSR0_EL1: SysRegKey = (3, 0, 5, 1, 0);
    pub const AFSR1_EL1: SysRegKey = (3, 0, 5, 1, 1);
    pub const VBAR_EL1: SysRegKey = (3, 0, 12, 0, 0);
    pub const ELR_EL1: SysRegKey = (3, 0, 4, 0, 1);
    pub const SPSR_EL1: SysRegKey = (3, 0, 4, 0, 0);
    pub const PAR_EL1: SysRegKey = (3, 0, 7, 4, 0);

    pub const TPIDR_EL0: SysRegKey = (3, 3, 13, 0, 2);
    pub const TPIDR_EL1: SysRegKey = (3, 0, 13, 0, 4);
    pub const TPIDRRO_EL0: SysRegKey = (3, 3, 13, 0, 3);

    /// PSTATE-state registers handled directly by the executor.
    pub const NZCV: SysRegKey = (3, 3, 4, 2, 0);
    pub const DAIF: SysRegKey = (3, 3, 4, 2, 1);
    pub const CURRENT_EL: SysRegKey = (3, 0, 4, 2, 2);
    pub const SP_EL0: SysRegKey = (3, 0, 4, 1, 0);

    pub const CNTFRQ_EL0: SysRegKey = (3, 3, 14, 0, 0);
    pub const CNTPCT_EL0: SysRegKey = (3, 3, 14, 0, 1);
    pub const CNTVCT_EL0: SysRegKey = (3, 3, 14, 0, 2);
    pub const CNTV_TVAL_EL0: SysRegKey = (3, 3, 14, 3, 0);
    pub const CNTV_CTL_EL0: SysRegKey = (3, 3, 14, 3, 1);
    pub const CNTV_CVAL_EL0: SysRegKey = (3, 3, 14, 3, 2);
    pub const CNTP_TVAL_EL0: SysRegKey = (3, 3, 14, 2, 0);
    pub const CNTP_CTL_EL0: SysRegKey = (3, 3, 14, 2, 1);
    pub const CNTP_CVAL_EL0: SysRegKey = (3, 3, 14, 2, 2);
}

/// MIDR_EL1: a plausible ARM implementer / Cortex-A76-class core value.
pub const MIDR_EL1_VALUE: u64 = 0x414F_D0B1;
/// MPIDR_EL1: single core, affinity0 = 0, U bit set.
pub const MPIDR_EL1_VALUE: u64 = 0x8000_0000;
/// CTR_EL0: 64-byte I/D minimum line sizes, write-back cacheable.
pub const CTR_EL0_VALUE: u64 = 0x8444_C004;
/// DCZID_EL0: 64-byte zeroing blocks, DC ZVA permitted (DZP = 0).
pub const DCZID_EL0_VALUE: u64 = 0x4;
/// Virtual counter frequency: 1 GHz nominal.
pub const CNTFRQ_EL0_VALUE: u64 = 1_000_000_000;

/// ID_AA64PFR0_EL1: EL0/EL1 present, FP + AdvSIMD implemented (FP=0b0001,
/// AdvSIMD=0b0001), no GIC CPU interface (GICv2 via the DT instead).
pub const ID_AA64PFR0_EL1_VALUE: u64 = 0x0000_0000_0011_0011;
/// ID_AA64MMFR0_EL1: PARange = 0b0001 (36-bit physical), 4 KiB granule.
pub const ID_AA64MMFR0_EL1_VALUE: u64 = 0x0000_0000_0000_0001;
/// ID_AA64DFR0_EL1: DebugVer = 0b0110 (v8.0 self-hosted debug).
pub const ID_AA64DFR0_EL1_VALUE: u64 = 0x0000_0000_0000_0006;
/// MVFR0/1/2: A57-style FP/SIMD feature registers.
pub const MVFR0_EL1_VALUE: u64 = 0x0000_0000_1011_0222;
pub const MVFR1_EL1_VALUE: u64 = 0x0000_0000_1111_1111;
pub const MVFR2_EL1_VALUE: u64 = 0x0000_0000_0000_0040;
/// ID_PFR0_EL1: ARM/Thumb states modelled minimally.
pub const ID_PFR0_EL1_VALUE: u64 = 0x0000_0000_0000_0011;
pub const ID_PFR1_EL1_VALUE: u64 = 0x0000_0000_0000_0001;

/// State of the EL1 physical generic timer, shared with the timer device.
#[derive(Debug, Default, Clone, Copy)]
pub struct TimerRegs {
    /// CNTP_CTL_EL0: bit 0 = enable, bit 1 = imask, bit 2 = istatus (derived).
    pub ctl: u64,
    /// CNTP_CVAL_EL0 compare value (absolute counter value).
    pub cval: u64,
    /// CNTV_CTL_EL0 / CNTV_CVAL_EL0 for the virtual timer (PPI 27).
    pub vctl: u64,
    pub vcval: u64,
}

pub type SharedTimer = Arc<Mutex<TimerRegs>>;

/// Free-running physical counter, shared with the timer device and the machine
/// tick source.
pub type SharedCounter = Arc<AtomicU64>;

/// AArch64 system register file (subset + RAZ/WI fallback).
pub struct SysRegs {
    /// Readback storage for unmodelled registers.
    regs: HashMap<SysRegKey, u64>,
    /// Free-running counter backing CNTPCT_EL0 / CNTVCT_EL0.
    pub counter: SharedCounter,
    /// Generic timer state shared with the timer device.
    pub timer: SharedTimer,
}

impl SysRegs {
    pub fn new(counter: SharedCounter, timer: SharedTimer) -> Self {
        SysRegs {
            regs: HashMap::new(),
            counter,
            timer,
        }
    }

    /// MRS. Never faults: unmodelled registers read as zero (or readback).
    pub fn read(&mut self, key: SysRegKey) -> u64 {
        use keys::*;
        match key {
            MIDR_EL1 => MIDR_EL1_VALUE,
            MPIDR_EL1 => MPIDR_EL1_VALUE,
            CTR_EL0 => CTR_EL0_VALUE,
            DCZID_EL0 => DCZID_EL0_VALUE,
            CNTFRQ_EL0 => CNTFRQ_EL0_VALUE,
            ID_AA64PFR0_EL1 => ID_AA64PFR0_EL1_VALUE,
            ID_AA64MMFR0_EL1 => ID_AA64MMFR0_EL1_VALUE,
            ID_AA64DFR0_EL1 => ID_AA64DFR0_EL1_VALUE,
            MVFR0_EL1 => MVFR0_EL1_VALUE,
            MVFR1_EL1 => MVFR1_EL1_VALUE,
            MVFR2_EL1 => MVFR2_EL1_VALUE,
            ID_PFR0_EL1 => ID_PFR0_EL1_VALUE,
            ID_PFR1_EL1 => ID_PFR1_EL1_VALUE,
            CNTPCT_EL0 | CNTVCT_EL0 => self.counter.load(Ordering::Relaxed),
            CNTP_CTL_EL0 => self.timer.lock().unwrap().ctl & 0x7,
            CNTP_CVAL_EL0 => self.timer.lock().unwrap().cval,
            CNTP_TVAL_EL0 => {
                let now = self.counter.load(Ordering::Relaxed);
                let cval = self.timer.lock().unwrap().cval;
                (cval.wrapping_sub(now)) as u32 as u64
            }
            CNTV_CTL_EL0 => self.timer.lock().unwrap().vctl & 0x7,
            CNTV_CVAL_EL0 => self.timer.lock().unwrap().vcval,
            CNTV_TVAL_EL0 => {
                let now = self.counter.load(Ordering::Relaxed);
                let cval = self.timer.lock().unwrap().vcval;
                (cval.wrapping_sub(now)) as u32 as u64
            }
            _ => self.regs.get(&key).copied().unwrap_or(0),
        }
    }

    /// MSR. Unknown registers are ignored except for readback tracking.
    pub fn write(&mut self, key: SysRegKey, val: u64) {
        use keys::*;
        match key {
            MIDR_EL1 | MPIDR_EL1 | REVIDR_EL1 | CTR_EL0 | DCZID_EL0 | CNTFRQ_EL0
            | CNTPCT_EL0 | CNTVCT_EL0 | ID_AA64PFR0_EL1 | ID_AA64PFR1_EL1 | ID_AA64DFR0_EL1
            | ID_AA64DFR1_EL1 | ID_AA64ISAR0_EL1 | ID_AA64ISAR1_EL1 | ID_AA64ISAR2_EL1
            | ID_AA64MMFR0_EL1 | ID_AA64MMFR1_EL1 | ID_AA64MMFR2_EL1 | ID_AA64ZFR0_EL1
            | ID_AA64SMFR0_EL1 | ID_PFR0_EL1 | ID_PFR1_EL1 | ID_DFR0_EL1 | ID_MMFR0_EL1
            | ID_MMFR1_EL1 | ID_MMFR2_EL1 | ID_MMFR3_EL1 | ID_ISAR0_EL1 | ID_ISAR1_EL1
            | ID_ISAR2_EL1 | ID_ISAR3_EL1 | ID_ISAR4_EL1 | ID_ISAR5_EL1 | MVFR0_EL1
            | MVFR1_EL1 | MVFR2_EL1 | TPIDRRO_EL0 | CCSIDR_EL1 => {
                // Read-only: ignore writes.
            }
            CNTP_CTL_EL0 => self.timer.lock().unwrap().ctl = val & 0x7,
            CNTP_CVAL_EL0 => self.timer.lock().unwrap().cval = val,
            CNTP_TVAL_EL0 => {
                let now = self.counter.load(Ordering::Relaxed);
                self.timer.lock().unwrap().cval =
                    now.wrapping_add((val as u32 as i32) as i64 as u64);
            }
            CNTV_CTL_EL0 => self.timer.lock().unwrap().vctl = val & 0x7,
            CNTV_CVAL_EL0 => self.timer.lock().unwrap().vcval = val,
            CNTV_TVAL_EL0 => {
                let now = self.counter.load(Ordering::Relaxed);
                self.timer.lock().unwrap().vcval =
                    now.wrapping_add((val as u32 as i32) as i64 as u64);
            }
            _ => {
                self.regs.insert(key, val);
            }
        }
    }

    /// Convenience: VBAR_EL1 (0 when never written).
    pub fn vbar_el1(&self) -> u64 {
        self.regs.get(&keys::VBAR_EL1).copied().unwrap_or(0)
    }

    /// Convenience: stored ELR_EL1.
    pub fn elr_el1(&self) -> u64 {
        self.regs.get(&keys::ELR_EL1).copied().unwrap_or(0)
    }

    /// Convenience: stored SPSR_EL1.
    pub fn spsr_el1(&self) -> u64 {
        self.regs.get(&keys::SPSR_EL1).copied().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_regs_ignore_writes() {
        let counter = Arc::new(AtomicU64::new(0));
        let timer = Arc::new(Mutex::new(TimerRegs::default()));
        let mut sr = SysRegs::new(counter, timer);
        sr.write(keys::MIDR_EL1, 0xdead);
        assert_eq!(sr.read(keys::MIDR_EL1), MIDR_EL1_VALUE);
    }

    #[test]
    fn timer_tval_roundtrip() {
        let counter = Arc::new(AtomicU64::new(1000));
        let timer = Arc::new(Mutex::new(TimerRegs::default()));
        let mut sr = SysRegs::new(counter.clone(), timer);
        sr.write(keys::CNTP_TVAL_EL0, 500);
        assert_eq!(sr.read(keys::CNTP_CVAL_EL0), 1500);
        assert_eq!(sr.read(keys::CNTP_TVAL_EL0), 500);
        counter.store(1200, Ordering::Relaxed);
        assert_eq!(sr.read(keys::CNTP_TVAL_EL0), 300);
    }

    #[test]
    fn counter_is_visible_through_cntpct() {
        let counter = Arc::new(AtomicU64::new(42));
        let timer = Arc::new(Mutex::new(TimerRegs::default()));
        let mut sr = SysRegs::new(counter, timer);
        assert_eq!(sr.read(keys::CNTPCT_EL0), 42);
        assert_eq!(sr.read(keys::CNTVCT_EL0), 42);
    }
}
