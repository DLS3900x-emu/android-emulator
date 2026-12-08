//! # emu-core
//!
//! VM orchestration for the `emu` emulator:
//!
//! * [`MemSize`] / [`Bus`] / [`BusError`] — re-exported from `emu-cpu` so the
//!   whole stack shares one memory vocabulary
//! * [`MmioDevice`] — the trait every device model implements
//! * [`SystemBus`] — physical address decoding: RAM regions + MMIO windows
//! * [`Machine`] — the run loop (CPU step + device ticking + exit reporting)
//!
//! The memory map is `qemu virt`-inspired (see [`memmap`]) so Linux/Android
//! boot code and device trees can be ported with minimal churn.
#![forbid(unsafe_code)]

pub use emu_cpu::bus::{Bus, BusError, MemSize};
pub use emu_cpu::{Exception, StepResult};

use emu_cpu::{Cpu, SharedCounter};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Physical memory map (qemu-virt-inspired).
pub mod memmap {
    /// Generic timer MMIO window (internal shortcut for CNTP_* sysregs).
    pub const TIMER_BASE: u64 = 0x0901_0000;
    pub const TIMER_SIZE: u64 = 0x1000;

    /// PL011 UART0.
    pub const UART0_BASE: u64 = 0x0900_0000;
    pub const UART0_SIZE: u64 = 0x1000;
    /// UART0 SPI interrupt number (GIC SPI 1).
    pub const UART0_IRQ: u32 = 33;

    /// GICv2 distributor.
    pub const GICD_BASE: u64 = 0x0800_0000;
    pub const GICD_SIZE: u64 = 0x1_0000;
    /// GICv2 CPU interface.
    pub const GICC_BASE: u64 = 0x0801_0000;
    pub const GICC_SIZE: u64 = 0x2_0000;
    /// Display framebuffer (regs + XRGB8888 pixel window).
    pub const FB_BASE: u64 = 0x0910_0000;
    pub const FB_SIZE: u64 = 0x80_0000;
    /// Touch/key input event queue.
    pub const INPUT_BASE: u64 = 0x0902_0000;
    pub const INPUT_SIZE: u64 = 0x1000;
    /// GICv3 redistributor (GICR): control + SGI/PPI frames (one CPU).
    pub const GICR_BASE: u64 = 0x0801_0000;
    pub const GICR_SIZE: u64 = 0x2_0000;

    /// Test finisher: a 32-bit write here ends the VM with that exit code.
    pub const FINISHER_BASE: u64 = 0x0010_0000;
    pub const FINISHER_SIZE: u64 = 0x1000;

    /// Default RAM base.
    pub const RAM_BASE: u64 = 0x4000_0000;

    /// PPI 30: EL1 physical generic timer.
    pub const TIMER_IRQ: u32 = 30;
    /// PPI 27: virtual timer.
    pub const VTIMER_IRQ: u32 = 27;
}

/// MMIO device model trait.
pub trait MmioDevice: Send {
    /// Human-readable device name (for diagnostics).
    fn name(&self) -> &str;
    /// Device register read at `offset` from the device base.
    fn read(&mut self, offset: u64, size: MemSize) -> Result<u64, BusError>;
    /// Device register write at `offset` from the device base.
    fn write(&mut self, offset: u64, size: MemSize, val: u64) -> Result<(), BusError>;
    /// Advance device-local time by one machine tick.
    fn tick(&mut self) {}
}

struct RamRegion {
    base: u64,
    data: Vec<u8>,
}

/// Physical address space: RAM regions + MMIO devices.
pub struct SystemBus {
    ram: Vec<RamRegion>,
    mmio: Vec<(Range<u64>, Box<dyn MmioDevice>)>,
}

impl SystemBus {
    pub fn new() -> Self {
        SystemBus {
            ram: Vec::new(),
            mmio: Vec::new(),
        }
    }

    /// Add a RAM region. Regions must not overlap.
    pub fn add_ram(&mut self, base: u64, size: u64) {
        self.ram.push(RamRegion {
            base,
            data: vec![0; size as usize],
        });
    }

    /// Add an MMIO device window. Windows must not overlap.
    pub fn add_device(&mut self, base: u64, size: u64, dev: Box<dyn MmioDevice>) {
        self.mmio.push((base..base + size, dev));
    }

    /// Borrow an MMIO device by name (for host-side plumbing).
    pub fn device_mut(&mut self, name: &str) -> Option<&mut dyn MmioDevice> {
        for (_, d) in self.mmio.iter_mut() {
            if d.name() == name {
                return Some(d.as_mut());
            }
        }
        None
    }

    /// Copy a byte blob into RAM (used by loaders).
    pub fn write_bytes(&mut self, addr: u64, bytes: &[u8]) -> Result<(), BusError> {
        for region in self.ram.iter_mut() {
            if addr >= region.base && (addr - region.base) as usize + bytes.len() <= region.data.len()
            {
                let off = (addr - region.base) as usize;
                region.data[off..off + bytes.len()].copy_from_slice(bytes);
                return Ok(());
            }
        }
        // Write across nothing: fall back to per-byte writes (which can span
        // regions and devices).
        for (i, b) in bytes.iter().enumerate() {
            self.write(addr + i as u64, MemSize::B1, *b as u64)?;
        }
        Ok(())
    }

    /// Zero a RAM range (used by loaders for .bss).
    pub fn zero_bytes(&mut self, addr: u64, len: u64) -> Result<(), BusError> {
        for region in self.ram.iter_mut() {
            if addr >= region.base && (addr - region.base) as usize + len as usize <= region.data.len()
            {
                let off = (addr - region.base) as usize;
                for b in region.data[off..off + len as usize].iter_mut() {
                    *b = 0;
                }
                return Ok(());
            }
        }
        for i in 0..len {
            self.write(addr + i, MemSize::B1, 0)?;
        }
        Ok(())
    }

    /// Tick all devices one quantum (called every CPU step).
    pub fn tick(&mut self) {
        for (_, d) in self.mmio.iter_mut() {
            d.tick();
        }
    }

    /// Debug: dump the physical memory map.
    pub fn describe(&self) -> String {
        let mut s = String::new();
        for r in &self.ram {
            s.push_str(&format!(
                "RAM  {:#018x} - {:#018x} ({} KiB)\n",
                r.base,
                r.base + r.data.len() as u64,
                r.data.len() / 1024
            ));
        }
        for (range, d) in &self.mmio {
            s.push_str(&format!(
                "MMIO {:#018x} - {:#018x}  {}\n",
                range.start,
                range.end,
                d.name()
            ));
        }
        s
    }
}

impl Default for SystemBus {
    fn default() -> Self {
        Self::new()
    }
}

impl Bus for SystemBus {
    fn read(&mut self, addr: u64, size: MemSize) -> Result<u64, BusError> {
        for region in self.ram.iter() {
            if addr >= region.base {
                let off = (addr - region.base) as usize;
                let n = size.bytes() as usize;
                if off + n <= region.data.len() {
                    let mut val = 0u64;
                    for i in 0..n {
                        val |= (region.data[off + i] as u64) << (8 * i);
                    }
                    return Ok(val);
                }
            }
        }
        for (range, d) in self.mmio.iter_mut() {
            if range.contains(&addr) {
                if addr & (size.bytes() - 1) != 0 {
                    return Err(BusError::Unaligned { addr, size });
                }
                return d.read(addr - range.start, size);
            }
        }
        Err(BusError::Unmapped { addr, size })
    }

    fn write(&mut self, addr: u64, size: MemSize, val: u64) -> Result<(), BusError> {
        for region in self.ram.iter_mut() {
            if addr >= region.base {
                let off = (addr - region.base) as usize;
                let n = size.bytes() as usize;
                if off + n <= region.data.len() {
                    for i in 0..n {
                        region.data[off + i] = ((val >> (8 * i)) & 0xff) as u8;
                    }
                    return Ok(());
                }
            }
        }
        for (range, d) in self.mmio.iter_mut() {
            if range.contains(&addr) {
                if addr & (size.bytes() - 1) != 0 {
                    return Err(BusError::Unaligned { addr, size });
                }
                return d.write(addr - range.start, size, val);
            }
        }
        Err(BusError::Unmapped { addr, size })
    }
}

/// Why the run loop stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitReason {
    /// The guest executed `HLT`.
    Halted,
    /// A device requested exit (test finisher) with a code.
    Device { code: u64 },
    /// A synchronous exception with no vector installed.
    Exception(Exception),
    /// The step budget was exhausted.
    BudgetExhausted,
}

/// Report returned by [`Machine::run`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunReport {
    /// Instructions retired during this run.
    pub steps: u64,
    pub reason: ExitReason,
}

/// The test-finisher shared exit flag (u64::MAX = no exit requested).
pub type SharedExit = Arc<AtomicU64>;

/// A machine: one CPU + one system bus + exit plumbing.
pub struct Machine {
    pub cpu: Cpu,
    pub bus: SystemBus,
    pub counter: SharedCounter,
    pub exit: SharedExit,
}

impl Machine {
    /// Build a machine around a CPU and bus. `counter` is the free-running
    /// timer counter shared with the CPU and devices; `exit` is set by the
    /// test-finisher device.
    pub fn new(cpu: Cpu, bus: SystemBus, counter: SharedCounter, exit: SharedExit) -> Self {
        Machine {
            cpu,
            bus,
            counter,
            exit,
        }
    }

    /// Run until the guest halts, exits, faults, or `max_steps` is reached.
    pub fn run(&mut self, max_steps: u64) -> RunReport {
        let mut steps = 0u64;
        while steps < max_steps {
            match self.cpu.step(&mut self.bus) {
                StepResult::Continue => {}
                StepResult::Halt => {
                    return RunReport {
                        steps: steps + 1,
                        reason: ExitReason::Halted,
                    }
                }
                StepResult::Exception(e) => {
                    return RunReport {
                        steps: steps + 1,
                        reason: ExitReason::Exception(e),
                    }
                }
            }
            self.bus.tick();
            self.counter.fetch_add(1, Ordering::Relaxed);
            let code = self.exit.load(Ordering::Relaxed);
            if code != u64::MAX {
                return RunReport {
                    steps: steps + 1,
                    reason: ExitReason::Device { code },
                };
            }
            steps += 1;
        }
        RunReport {
            steps,
            reason: ExitReason::BudgetExhausted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emu_cpu::{SharedTimer, SysRegs, TimerRegs};

    struct DeadDevice;
    impl MmioDevice for DeadDevice {
        fn name(&self) -> &str {
            "dead"
        }
        fn read(&mut self, _o: u64, _s: MemSize) -> Result<u64, BusError> {
            Ok(0)
        }
        fn write(&mut self, _o: u64, _s: MemSize, _v: u64) -> Result<(), BusError> {
            Ok(())
        }
    }

    #[test]
    fn ram_roundtrip() {
        let mut bus = SystemBus::new();
        bus.add_ram(0x1000, 0x1000);
        bus.write(0x1000, MemSize::B8, 0x0123_4567_89ab_cdef)
            .unwrap();
        assert_eq!(bus.read(0x1000, MemSize::B8).unwrap(), 0x0123_4567_89ab_cdef);
        assert_eq!(bus.read(0x1004, MemSize::B4).unwrap(), 0x0123_4567);
    }

    #[test]
    fn unmapped_faults() {
        let mut bus = SystemBus::new();
        assert!(matches!(
            bus.read(0xdead_0000, MemSize::B4),
            Err(BusError::Unmapped { .. })
        ));
    }

    #[test]
    fn mmio_dispatch_and_alignment() {
        let mut bus = SystemBus::new();
        bus.add_device(0x2000, 0x1000, Box::new(DeadDevice));
        assert_eq!(bus.read(0x2008, MemSize::B4).unwrap(), 0);
        assert!(matches!(
            bus.read(0x2002, MemSize::B4),
            Err(BusError::Unaligned { .. })
        ));
    }

    #[test]
    fn machine_runs_and_halts() {
        let counter: SharedCounter = Arc::new(AtomicU64::new(0));
        let timer: SharedTimer = Arc::new(std::sync::Mutex::new(TimerRegs::default()));
        let exit: SharedExit = Arc::new(AtomicU64::new(u64::MAX));
        let mut cpu = Cpu::new(SysRegs::new(counter.clone(), timer));
        let mut bus = SystemBus::new();
        bus.add_ram(memmap::RAM_BASE, 0x1000);
        // Program: NOP; HLT
        let prog = [0xD503_201Fu32, 0xD440_0000];
        for (i, w) in prog.iter().enumerate() {
            bus.write(memmap::RAM_BASE + (i as u64) * 4, MemSize::B4, *w as u64)
                .unwrap();
        }
        cpu.pc = memmap::RAM_BASE;
        let mut m = Machine::new(cpu, bus, counter, exit);
        let report = m.run(100);
        assert_eq!(report.reason, ExitReason::Halted);
        assert_eq!(report.steps, 2);
    }
}
