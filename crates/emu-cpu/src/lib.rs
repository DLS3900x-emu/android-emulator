//! # emu-cpu
//!
//! AArch64 interpreter core for the `emu` emulator.
//!
//! The engine is a pure-Rust interpreter ("TCG-style" without codegen yet):
//! each instruction is fetched through the [`Bus`], decoded and executed
//! against the architectural state in [`Cpu`]. There is no `unsafe` code
//! anywhere in the pipeline.
//!
//! Major pieces:
//! * [`Cpu`] — architectural state (X0-X30, SP, PC, PSTATE, EL) and the step loop
//! * [`exec`] — the decoder / executor (the instruction implementation)
//! * [`sysreg`] — system registers + generic timer state
//! * [`asm`] — a small AArch64 assembler used by firmware tests and tooling
//! * [`bus`] — the memory interface trait implemented by `emu-core`
#![forbid(unsafe_code)]

pub mod asm;
pub mod bus;
pub mod exec;
pub mod fp;
pub mod mmu;
pub mod simd;
pub mod sysreg;

pub use bus::{Bus, BusError, MemSize};
pub use sysreg::{SharedCounter, SharedTimer, SysRegs, TimerRegs};

/// PSTATE bit positions (AArch64).
pub mod pstate {
    pub const N: u64 = 1 << 31;
    pub const Z: u64 = 1 << 30;
    pub const C: u64 = 1 << 29;
    pub const V: u64 = 1 << 28;
    pub const D: u64 = 1 << 9;
    pub const A: u64 = 1 << 8;
    pub const I: u64 = 1 << 7;
    pub const F: u64 = 1 << 6;
}

/// ESR_ELx exception class values used by the interpreter.
pub mod ec {
    pub const UNKNOWN: u16 = 0x00;
    pub const FP_ACCESS_TRAP: u16 = 0x07;
    pub const SVC_A64: u16 = 0x15;
    pub const HVC_A64: u16 = 0x16;
    pub const SMC_A64: u16 = 0x17;
    pub const SYSREG_TRAP: u16 = 0x18;
    pub const INSN_ABORT_SAME_EL: u16 = 0x21;
    pub const PC_ALIGN: u16 = 0x22;
    pub const DATA_ABORT_SAME_EL: u16 = 0x25;
    pub const HLT_A64: u16 = 0x2C;
    pub const BRK_A64: u16 = 0x3C;
}

/// A synchronous exception (see ESR_ELx / ELR_ELx / SPSR_ELx).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exception {
    /// ESR_ELx EC field (bits 31:26).
    pub class: u16,
    /// ESR_ELx ISS field (bits 24:0).
    pub iss: u32,
    /// Preferred return address (ELR_ELx).
    pub elr: u64,
    /// Exception level the exception is taken to.
    pub target_el: u8,
}

impl Exception {
    /// Full ESR_ELx value.
    pub fn esr(&self) -> u64 {
        ((self.class as u64) << 26) | (self.iss as u64)
    }
}

impl std::fmt::Display for Exception {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "exception EC={:#04x} ISS={:#011x} ELR={:#018x} (target EL{})",
            self.class, self.iss, self.elr, self.target_el
        )
    }
}

/// Outcome of executing one instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepResult {
    /// The instruction completed normally.
    Continue,
    /// `HLT` was executed — treated as a machine halt request.
    Halt,
    /// A synchronous exception occurred and no vector is installed, so the
    /// exception is reported to the caller instead of being taken.
    Exception(Exception),
}

/// AArch64 execution state (EL0/EL1 subset).
///
/// The interpreter models a single processing element with a stage-1 MMU
/// (VMSAv8-64, 4 KiB granule): when SCTLR_EL1.M = 1 all data accesses and
/// instruction fetches translate through the TTBR0/TTBR1 tables and faults
/// surface as data/instruction aborts with proper ESR/FAR syndrome values.
pub struct Cpu {
    /// General-purpose registers X0-X30.
    pub x: [u64; 31],
    /// Stack pointer (current SP).
    pub sp: u64,
    /// Program counter.
    pub pc: u64,
    /// PSTATE (NZCV + interrupt masks + ...).
    pub pstate: u64,
    /// Current exception level (0 or 1).
    pub el: u8,
    /// Per-EL stack pointers (SP_ELx), used on SPSel/EL switches.
    pub sp_el: [u64; 4],
    /// System registers.
    pub sysregs: SysRegs,
    /// Stage-1 address translation (MMU).
    pub mmu: mmu::Mmu,
    /// SIMD&FP registers V0-V31 (raw 128-bit values).
    pub fpr: [u128; 32],
    /// Floating-point control register.
    pub fpcr: u64,
    /// Floating-point status register (cumulative exception flags).
    pub fpsr: u64,
    /// Exclusive monitor: address of the open exclusive access, if any.
    pub exclusive: Option<u64>,
    /// Instructions retired by this CPU.
    pub steps: u64,
}

impl Cpu {
    /// A fresh CPU with a given system register file.
    pub fn new(sysregs: SysRegs) -> Self {
        Cpu {
            x: [0; 31],
            sp: 0,
            pc: 0,
            pstate: pstate::D | pstate::A | pstate::I | pstate::F,
            el: 1,
            sp_el: [0; 4],
            sysregs,
            mmu: mmu::Mmu::new(),
            fpr: [0; 32],
            fpcr: 0,
            fpsr: 0,
            exclusive: None,
            steps: 0,
        }
    }

    /// Read X0-X30 / XZR.
    #[inline]
    pub fn gpr(&self, idx: u32) -> u64 {
        if idx == 31 {
            0
        } else {
            self.x[idx as usize]
        }
    }

    /// Write X0-X30 (XZR writes discarded).
    #[inline]
    pub fn set_gpr(&mut self, idx: u32, val: u64) {
        if idx != 31 {
            self.x[idx as usize] = val;
        }
    }

    /// Write a 32-bit result (zero-extends into the 64-bit register).
    #[inline]
    pub fn set_gpr_w(&mut self, idx: u32, val: u32) {
        self.set_gpr(idx, val as u64);
    }

    /// Read X0-X30 / SP (register field 31 selects SP in some forms).
    #[inline]
    pub fn gpr_sp(&self, idx: u32) -> u64 {
        if idx == 31 {
            self.sp
        } else {
            self.x[idx as usize]
        }
    }

    /// Write X0-X30 / SP.
    #[inline]
    pub fn set_gpr_sp(&mut self, idx: u32, val: u64) {
        if idx == 31 {
            self.sp = val;
        } else {
            self.x[idx as usize] = val;
        }
    }

    // ---- flag helpers ----------------------------------------------------

    #[inline]
    pub fn flag_n(&self) -> bool {
        self.pstate & pstate::N != 0
    }
    #[inline]
    pub fn flag_z(&self) -> bool {
        self.pstate & pstate::Z != 0
    }
    #[inline]
    pub fn flag_c(&self) -> bool {
        self.pstate & pstate::C != 0
    }
    #[inline]
    pub fn flag_v(&self) -> bool {
        self.pstate & pstate::V != 0
    }

    /// Set NZCV from an already-computed result and carry/overflow bits.
    #[inline]
    pub fn set_nzcv(&mut self, result: u64, c: bool, v: bool) {
        self.pstate &= !(pstate::N | pstate::Z | pstate::C | pstate::V);
        if result >> 63 != 0 {
            self.pstate |= pstate::N;
        }
        if result == 0 {
            self.pstate |= pstate::Z;
        }
        if c {
            self.pstate |= pstate::C;
        }
        if v {
            self.pstate |= pstate::V;
        }
    }

    /// Set only N and Z (logical operations clear C and V).
    #[inline]
    pub fn set_nz_clear_cv(&mut self, result: u64) {
        self.pstate &= !(pstate::N | pstate::Z | pstate::C | pstate::V);
        if result >> 63 != 0 {
            self.pstate |= pstate::N;
        }
        if result == 0 {
            self.pstate |= pstate::Z;
        }
    }

    // ---- exception helpers ----------------------------------------------

    /// Raise a synchronous exception.
    ///
    /// If `VBAR_EL1` is set the exception is architecturally taken (ELR/ESR/
    /// SPSR stored, PC redirected to the vector). Otherwise the exception is
    /// reported to the caller so bare-metal tests can observe it.
    pub fn raise_sync(&mut self, class: u16, iss: u32, elr: u64) -> StepResult {
        let exc = Exception {
            class,
            iss,
            elr,
            target_el: 1,
        };
        let vbar = self.sysregs.vbar_el1();
        if vbar == 0 {
            return StepResult::Exception(exc);
        }
        let old_el = self.el;
        // Store the exception state (ELR/ESR/SPSR) — architectural on exception
        // entry to EL1.
        let key_elr = sysreg::keys::ELR_EL1;
        let key_esr = sysreg::keys::ESR_EL1;
        let key_spsr = sysreg::keys::SPSR_EL1;
        self.sysregs.write(key_elr, elr);
        self.sysregs.write(key_esr, exc.esr());
        let spsr = (self.pstate & 0xffff_ffff) | ((old_el as u64) << 2) | 1; // SPSel = 1
        self.sysregs.write(key_spsr, spsr);
        self.el = 1;
        // Vector offsets (AArch64, VBAR + offset):
        //   0x200: Synchronous, current EL with SPx
        //   0x400: Synchronous, lower EL using AArch64
        let offset: u64 = if old_el == 0 { 0x400 } else { 0x200 };
        self.pc = vbar.wrapping_add(offset);
        StepResult::Continue
    }

    /// Take a pending IRQ exception (asynchronous): ELR = next instruction,
    /// no ESR update, PSTATE.{D,A,I} set, PC redirected to VBAR + 0x280.
    ///
    /// Only taken when VBAR_EL1 is installed; otherwise the interrupt stays
    /// pending (bare-metal tests can observe it via the GIC state).
    pub fn raise_irq(&mut self) {
        let vbar = self.sysregs.vbar_el1();
        if vbar == 0 {
            return;
        }
        let elr = self.pc;
        let old_el = self.el;
        let key_elr = sysreg::keys::ELR_EL1;
        let key_spsr = sysreg::keys::SPSR_EL1;
        self.sysregs.write(key_elr, elr);
        let spsr = (self.pstate & 0xffff_ffff) | ((old_el as u64) << 2) | 1; // SPSel = 1
        self.sysregs.write(key_spsr, spsr);
        self.el = 1;
        self.pstate |= pstate::D | pstate::A | pstate::I;
        // Vector offsets (AArch64, VBAR + offset):
        //   0x280: IRQ, current EL with SPx
        //   0x480: IRQ, lower EL using AArch64
        let offset: u64 = if old_el == 0 { 0x480 } else { 0x280 };
        self.pc = vbar.wrapping_add(offset);
    }

    /// Fetch, decode and execute one instruction.
    pub fn step(&mut self, bus: &mut dyn Bus) -> StepResult {
        // Asynchronous IRQ delivery, checked before each instruction.
        if self.pstate & pstate::I == 0 && self.sysregs.gic.lock().unwrap().irq_signal() {
            self.raise_irq();
        }
        let insn_addr = self.pc;
        if insn_addr & 0x3 != 0 {
            return self.raise_sync(ec::PC_ALIGN, 0, insn_addr);
        }
        let word = match self.fetch(bus, insn_addr) {
            Ok(v) => v,
            Err(f) => return self.raise_fault(f, insn_addr),
        };
        self.pc = insn_addr.wrapping_add(4);
        self.steps += 1;
        exec::execute(self, bus, word, insn_addr)
    }

    // ---- translated memory access --------------------------------------

    /// Translate + read `size` bytes at `va` (byte-wise across page splits).
    pub fn load(&mut self, bus: &mut dyn Bus, va: u64, size: MemSize) -> Result<u64, mmu::Fault> {
        let n = size.bytes();
        if (va & 0xfff) + n > 0x1000 {
            let mut val = 0u64;
            for i in 0..n {
                let b = self.load(bus, va.wrapping_add(i), MemSize::B1)?;
                val |= b << (8 * i);
            }
            return Ok(val);
        }
        let pa = self.mmu.translate(bus, &mut self.sysregs, self.el, va, mmu::Access::Read)?;
        bus.read(pa, size)
            .map_err(|_| mmu::Fault::external(va, mmu::Access::Read))
    }

    /// Translate + write `size` bytes at `va`.
    pub fn store(
        &mut self,
        bus: &mut dyn Bus,
        va: u64,
        size: MemSize,
        val: u64,
    ) -> Result<(), mmu::Fault> {
        let n = size.bytes();
        if (va & 0xfff) + n > 0x1000 {
            for i in 0..n {
                self.store(
                    bus,
                    va.wrapping_add(i),
                    MemSize::B1,
                    (val >> (8 * i)) & 0xff,
                )?;
            }
            return Ok(());
        }
        let pa = self.mmu.translate(bus, &mut self.sysregs, self.el, va, mmu::Access::Write)?;
        bus.write(pa, size, val)
            .map_err(|_| mmu::Fault::external(va, mmu::Access::Write))
    }

    /// Translate + fetch one instruction word.
    fn fetch(&mut self, bus: &mut dyn Bus, va: u64) -> Result<u32, mmu::Fault> {
        let pa = self
            .mmu
            .translate(bus, &mut self.sysregs, self.el, va, mmu::Access::Exec)?;
        bus.read(pa, MemSize::B4)
            .map(|v| v as u32)
            .map_err(|_| mmu::Fault::external(va, mmu::Access::Exec))
    }

    /// Convert a translation fault into a synchronous exception (sets FAR).
    pub fn raise_fault(&mut self, f: mmu::Fault, elr: u64) -> StepResult {
        self.sysregs.write(sysreg::keys::FAR_EL1, f.far);
        let (class, iss) = if f.exec {
            (ec::INSN_ABORT_SAME_EL, f.fsc as u32)
        } else {
            (ec::DATA_ABORT_SAME_EL, ((f.write as u32) << 6) | f.fsc as u32)
        };
        self.raise_sync(class, iss, elr)
    }

    // ---- SIMD & FP state -------------------------------------------------

    /// Raw 128-bit SIMD&FP register.
    pub fn vreg(&self, idx: u32) -> u128 {
        self.fpr[idx as usize & 31]
    }

    /// Scalar writes to V registers zero the upper bits (AArch64 behaviour).
    pub fn set_vreg(&mut self, idx: u32, v: u128) {
        self.fpr[idx as usize & 31] = v;
    }

    /// Double precision view of Vd (low 64 bits).
    pub fn freg64(&self, idx: u32) -> f64 {
        f64::from_bits(self.vreg(idx) as u64)
    }

    pub fn set_freg64(&mut self, idx: u32, v: f64) {
        self.set_vreg(idx, v.to_bits() as u128);
    }

    /// Single precision view of Vd (low 32 bits).
    pub fn freg32(&self, idx: u32) -> f32 {
        f32::from_bits(self.vreg(idx) as u32)
    }

    pub fn set_freg32(&mut self, idx: u32, v: f32) {
        self.set_vreg(idx, v.to_bits() as u128);
    }

    /// Is FP/SIMD access allowed at the current EL? (CPACR_EL1.FPEN)
    pub fn fp_allowed(&mut self) -> bool {
        let fpen = (self.sysregs.read(sysreg::keys::CPACR_EL1) >> 20) & 3;
        match fpen {
            0b11 => true,
            0b01 => self.el == 1,
            _ => false,
        }
    }

    /// Raise the FP/SIMD access trap (EC 0x07).
    pub fn fp_trap(&mut self, elr: u64) -> StepResult {
        self.raise_sync(ec::FP_ACCESS_TRAP, 0, elr)
    }
}

impl Default for Cpu {
    fn default() -> Self {
        let counter: SharedCounter = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let timer: SharedTimer = std::sync::Arc::new(std::sync::Mutex::new(TimerRegs::default()));
        Cpu::new(SysRegs::new(counter, timer))
    }
}

/// A tiny in-memory bus used by unit tests.
#[cfg(test)]
pub(crate) struct TestBus {
    pub mem: std::collections::HashMap<u64, u8>,
}

#[cfg(test)]
impl TestBus {
    pub fn new() -> Self {
        TestBus {
            mem: std::collections::HashMap::new(),
        }
    }

    #[allow(dead_code)] // handy for upcoming decode/executor tests
    pub fn load_words(&mut self, base: u64, words: &[u32]) {
        for (i, w) in words.iter().enumerate() {
            for b in 0..4u64 {
                self.mem.insert(base + i as u64 * 4 + b, ((w >> (8 * b)) & 0xff) as u8);
            }
        }
    }
}

#[cfg(test)]
impl Bus for TestBus {
    fn read(&mut self, addr: u64, size: MemSize) -> Result<u64, BusError> {
        let mut val = 0u64;
        for i in 0..size.bytes() {
            let b = *self.mem.get(&(addr + i)).unwrap_or(&0) as u64;
            val |= b << (8 * i);
        }
        Ok(val)
    }

    fn write(&mut self, addr: u64, size: MemSize, val: u64) -> Result<(), BusError> {
        for i in 0..size.bytes() {
            self.mem.insert(addr + i, ((val >> (8 * i)) & 0xff) as u8);
        }
        Ok(())
    }
}
