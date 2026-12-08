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

    // ---- GICv3 CPU interface (ICC_*) -------------------------------------
    // Encodings verified against the Arm ARM register pseudocode: the
    // Group 0 block lives at CRm=8 and the Group 1 block at CRm=12
    // (IAR1=0, EOIR1=1, HPPIR1=2, BPR1=3, CTLR=4, SRE=5, IGRPEN0=6,
    // IGRPEN1=7).
    pub const ICC_PMR_EL1: SysRegKey = (3, 0, 4, 6, 0);
    pub const ICC_IAR0_EL1: SysRegKey = (3, 0, 12, 8, 0);
    pub const ICC_EOIR0_EL1: SysRegKey = (3, 0, 12, 8, 1);
    pub const ICC_HPPIR0_EL1: SysRegKey = (3, 0, 12, 8, 2);
    pub const ICC_BPR0_EL1: SysRegKey = (3, 0, 12, 8, 3);
    pub const ICC_AP0R0_EL1: SysRegKey = (3, 0, 12, 8, 4);
    pub const ICC_AP1R0_EL1: SysRegKey = (3, 0, 12, 9, 0);
    pub const ICC_AP1R1_EL1: SysRegKey = (3, 0, 12, 9, 1);
    pub const ICC_AP1R2_EL1: SysRegKey = (3, 0, 12, 9, 2);
    pub const ICC_AP1R3_EL1: SysRegKey = (3, 0, 12, 9, 3);
    pub const ICC_DIR_EL1: SysRegKey = (3, 0, 12, 11, 1);
    pub const ICC_RPR_EL1: SysRegKey = (3, 0, 12, 11, 3);
    pub const ICC_SGI1R_EL1: SysRegKey = (3, 0, 12, 11, 5);
    pub const ICC_ASGI1R_EL1: SysRegKey = (3, 0, 12, 11, 6);
    pub const ICC_SGI0R_EL1: SysRegKey = (3, 0, 12, 11, 7);
    pub const ICC_IAR1_EL1: SysRegKey = (3, 0, 12, 12, 0);
    pub const ICC_EOIR1_EL1: SysRegKey = (3, 0, 12, 12, 1);
    pub const ICC_HPPIR1_EL1: SysRegKey = (3, 0, 12, 12, 2);
    pub const ICC_BPR1_EL1: SysRegKey = (3, 0, 12, 12, 3);
    pub const ICC_CTLR_EL1: SysRegKey = (3, 0, 12, 12, 4);
    pub const ICC_SRE_EL1: SysRegKey = (3, 0, 12, 12, 5);
    pub const ICC_IGRPEN0_EL1: SysRegKey = (3, 0, 12, 12, 6);
    pub const ICC_IGRPEN1_EL1: SysRegKey = (3, 0, 12, 12, 7);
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
/// AdvSIMD=0b0001), GIC CPU interface via system registers (GIC=0b0001).
pub const ID_AA64PFR0_EL1_VALUE: u64 = 0x0000_0000_0111_0011;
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

/** Number of interrupt lines modelled (SGI 0-15, PPI 16-31, SPI 32-95). */
pub const NUM_IRQS: usize = 96;

/// GICv3 core state shared between the CPU's system-register interface
/// (ICC_*) and the GIC device (GICD/GICR MMIO). Single-core, non-secure only:
/// every interrupt is Group 1 and acknowledges happen through ICC_IAR1_EL1.
#[derive(Debug)]
pub struct GicRegs {
    pub enabled: [bool; NUM_IRQS],
    pub pending: [bool; NUM_IRQS],
    pub active: [bool; NUM_IRQS],
    /// Priority per interrupt (lower value = higher priority).
    pub priority: [u8; NUM_IRQS],
    /// Interrupt configuration: 0 = level, 1 = edge.
    pub edge: [bool; NUM_IRQS],
    /// GICD_CTLR (v3): enable bits, ARE, DS; bit 31 (RWP) reads as 0.
    pub gicd_ctlr: u32,
    /// GICR_CTLR.
    pub gicr_ctlr: u32,
    /// GICR_WAKER: bit 1 = ProcessorSleep, bit 2 = ChildrenAsleep (= PS).
    pub gicr_waker: u32,
    // ICC CPU interface state
    pub sre: u32,
    pub ctlr: u32,
    pub pmr: u8,
    pub bpr0: u8,
    pub bpr1: u8,
    pub igrpen0: bool,
    pub igrpen1: bool,
    pub apr0: u32,
    pub ap1r: [u32; 4],
}

impl Default for GicRegs {
    fn default() -> Self {
        GicRegs {
            enabled: [false; NUM_IRQS],
            pending: [false; NUM_IRQS],
            active: [false; NUM_IRQS],
            priority: [0xa0; NUM_IRQS],
            edge: [false; NUM_IRQS],
            gicd_ctlr: 0,
            gicr_ctlr: 0,
            gicr_waker: 0,
            sre: 0x7, // SRE|DFB|DIB reset as implemented
            ctlr: 0,
            pmr: 0,
            bpr0: 0,
            bpr1: 0,
            igrpen0: false,
            igrpen1: false,
            apr0: 0,
            ap1r: [0; 4],
        }
    }
}

impl GicRegs {
    /// Latch level-sensitive lines into the pending state. SGIs (0-15) have
    /// no hardware line and are pended by ICC_SGI1R writes only.
    pub fn sample_lines(&mut self, mask: u64) {
        for irq in 16..NUM_IRQS.min(64) {
            if mask & (1u64 << irq) != 0 {
                self.pending[irq] = true;
            } else if !self.edge[irq] && !self.active[irq] {
                self.pending[irq] = false;
            }
        }
    }

    /// Highest-priority interrupt eligible for signaling: pending, enabled,
    /// not active, priority strictly passing the PMR.
    pub fn best(&self) -> Option<usize> {
        let mut best: Option<usize> = None;
        for irq in 0..NUM_IRQS {
            if self.pending[irq] && self.enabled[irq] && !self.active[irq] {
                let prio = self.priority[irq];
                if prio < self.pmr {
                    best = match best {
                        Some(b) if self.priority[b] <= prio => Some(b),
                        _ => Some(irq),
                    };
                }
            }
        }
        best
    }

    /// True when the CPU interface asserts the IRQ signal to the PE.
    pub fn irq_signal(&self) -> bool {
        self.igrpen1 && self.best().is_some()
    }

    /// ICC_IAR1_EL1 read side effect: acknowledge the best Group 1 interrupt.
    pub fn ack(&mut self) -> u64 {
        match self.best() {
            Some(id) => {
                self.pending[id] = false;
                self.active[id] = true;
                id as u64
            }
            None => 1023,
        }
    }

    /// ICC_HPPIR1_EL1: report without acknowledging.
    pub fn hppir(&self) -> u64 {
        self.best().map(|id| id as u64).unwrap_or(1023)
    }

    /// ICC_EOIR1_EL1 / ICC_DIR_EL1: deactivate.
    pub fn deactivate(&mut self, id: u64) {
        if (id as usize) < NUM_IRQS {
            self.active[id as usize] = false;
        }
    }

    /// ICC_SGI1R_EL1: pend SGIs on this core (single core: IRM or bit 0 of
    /// TargetList selects us).
    pub fn sgi(&mut self, val: u64) {
        let id = (val & 0xf) as usize;
        let irm = (val >> 40) & 1;
        let tlist = (val >> 16) & 0xffff;
        if irm == 1 || tlist & 1 != 0 {
            self.pending[id] = true;
        }
    }

    /// Running priority: lowest priority value among active interrupts,
    /// 0xff when nothing is active (matches the 8-priority-bit model).
    pub fn running_priority(&self) -> u8 {
        (0..NUM_IRQS)
            .filter(|&i| self.active[i])
            .map(|i| self.priority[i])
            .min()
            .unwrap_or(0xff)
    }
}

pub type SharedGic = Arc<Mutex<GicRegs>>;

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
    /// GICv3 core state shared with the GIC device.
    pub gic: SharedGic,
}

impl SysRegs {
    pub fn new(counter: SharedCounter, timer: SharedTimer) -> Self {
        SysRegs {
            regs: HashMap::new(),
            counter,
            timer,
            gic: Arc::new(Mutex::new(GicRegs::default())),
        }
    }

    /// Attach the machine's GIC core state (shared with the GIC device).
    pub fn attach_gic(&mut self, gic: SharedGic) {
        self.gic = gic;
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
            ICC_PMR_EL1 => self.gic.lock().unwrap().pmr as u64,
            ICC_BPR0_EL1 => self.gic.lock().unwrap().bpr0 as u64 & 7,
            ICC_BPR1_EL1 => self.gic.lock().unwrap().bpr1 as u64 & 7,
            ICC_CTLR_EL1 => self.gic.lock().unwrap().ctlr as u64,
            ICC_SRE_EL1 => self.gic.lock().unwrap().sre as u64,
            ICC_IGRPEN0_EL1 => self.gic.lock().unwrap().igrpen0 as u64,
            ICC_IGRPEN1_EL1 => self.gic.lock().unwrap().igrpen1 as u64,
            ICC_IAR0_EL1 | ICC_HPPIR0_EL1 => 1023, // no Group 0 interrupts
            ICC_IAR1_EL1 => self.gic.lock().unwrap().ack(),
            ICC_HPPIR1_EL1 => self.gic.lock().unwrap().hppir(),
            ICC_RPR_EL1 => self.gic.lock().unwrap().running_priority() as u64,
            ICC_AP0R0_EL1 => self.gic.lock().unwrap().apr0 as u64,
            ICC_AP1R0_EL1 => self.gic.lock().unwrap().ap1r[0] as u64,
            ICC_AP1R1_EL1 => self.gic.lock().unwrap().ap1r[1] as u64,
            ICC_AP1R2_EL1 => self.gic.lock().unwrap().ap1r[2] as u64,
            ICC_AP1R3_EL1 => self.gic.lock().unwrap().ap1r[3] as u64,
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
            ICC_PMR_EL1 => self.gic.lock().unwrap().pmr = val as u8,
            ICC_BPR0_EL1 => self.gic.lock().unwrap().bpr0 = (val & 7) as u8,
            ICC_BPR1_EL1 => self.gic.lock().unwrap().bpr1 = (val & 7) as u8,
            ICC_CTLR_EL1 => self.gic.lock().unwrap().ctlr = val as u32,
            ICC_SRE_EL1 => {
                // SRE is not disableable once implemented; keep it set.
                let mut g = self.gic.lock().unwrap();
                g.sre = (val as u32 & 0x6) | 0x1;
            }
            ICC_IGRPEN0_EL1 => self.gic.lock().unwrap().igrpen0 = val & 1 != 0,
            ICC_IGRPEN1_EL1 => self.gic.lock().unwrap().igrpen1 = val & 1 != 0,
            ICC_EOIR0_EL1 => {} // no Group 0 interrupts
            ICC_EOIR1_EL1 => {
                let mut g = self.gic.lock().unwrap();
                if g.ctlr & 0x2 == 0 {
                    // EOImode = 0: priority drop + deactivation
                    g.deactivate(val);
                }
                // EOImode = 1: priority drop only; ICC_DIR_EL1 deactivates
            }
            ICC_DIR_EL1 => self.gic.lock().unwrap().deactivate(val),
            ICC_SGI1R_EL1 => self.gic.lock().unwrap().sgi(val),
            ICC_SGI0R_EL1 | ICC_ASGI1R_EL1 => {} // Group 0 / secure SGIs: none
            ICC_AP0R0_EL1 => self.gic.lock().unwrap().apr0 = val as u32,
            ICC_AP1R0_EL1 => self.gic.lock().unwrap().ap1r[0] = val as u32,
            ICC_AP1R1_EL1 => self.gic.lock().unwrap().ap1r[1] = val as u32,
            ICC_AP1R2_EL1 => self.gic.lock().unwrap().ap1r[2] = val as u32,
            ICC_AP1R3_EL1 => self.gic.lock().unwrap().ap1r[3] = val as u32,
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
    fn icc_register_map() {
        let counter = Arc::new(AtomicU64::new(0));
        let timer = Arc::new(Mutex::new(TimerRegs::default()));
        let mut sr = SysRegs::new(counter, timer);

        // SRE reads as implemented (SRE|DFB|DIB)
        assert_eq!(sr.read(keys::ICC_SRE_EL1), 0x7);
        // PMR / BPR1 / CTLR / IGRPEN1 roundtrip
        sr.write(keys::ICC_PMR_EL1, 0xf0);
        assert_eq!(sr.read(keys::ICC_PMR_EL1), 0xf0);
        sr.write(keys::ICC_BPR1_EL1, 5);
        assert_eq!(sr.read(keys::ICC_BPR1_EL1), 5);
        sr.write(keys::ICC_CTLR_EL1, 0);
        sr.write(keys::ICC_IGRPEN1_EL1, 1);
        assert_eq!(sr.read(keys::ICC_IGRPEN1_EL1), 1);

        // nothing pending: IAR1 = 1023, HPPIR1 = 1023
        assert_eq!(sr.read(keys::ICC_IAR1_EL1), 1023);
        assert_eq!(sr.read(keys::ICC_HPPIR1_EL1), 1023);

        // SGI 15 to this core, then ack + EOIR flow (SGIs must be enabled
        // first, as the kernel does via GICR_ISENABLER0)
        sr.gic.lock().unwrap().enabled[15] = true;
        sr.write(keys::ICC_SGI1R_EL1, 15 | (1 << 16));
        assert_eq!(sr.read(keys::ICC_HPPIR1_EL1), 15); // peek, not acked
        assert_eq!(sr.read(keys::ICC_IAR1_EL1), 15); // ack
        assert!(!sr.gic.lock().unwrap().irq_signal()); // active now
        assert_eq!(sr.read(keys::ICC_HPPIR1_EL1), 1023);
        sr.write(keys::ICC_EOIR1_EL1, 15);
        assert!(!sr.gic.lock().unwrap().active[15]);
    }

    #[test]
    fn icc_irq_signal_tracks_group_enable_and_pmr() {
        let counter = Arc::new(AtomicU64::new(0));
        let timer = Arc::new(Mutex::new(TimerRegs::default()));
        let mut sr = SysRegs::new(counter, timer);
        sr.gic.lock().unwrap().enabled[33] = true;
        sr.gic.lock().unwrap().pending[33] = true;
        assert!(!sr.gic.lock().unwrap().irq_signal()); // igrpen1 off
        sr.write(keys::ICC_IGRPEN1_EL1, 1);
        assert!(!sr.gic.lock().unwrap().irq_signal()); // pmr = 0 masks
        sr.write(keys::ICC_PMR_EL1, 0xf0);
        assert!(sr.gic.lock().unwrap().irq_signal());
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
