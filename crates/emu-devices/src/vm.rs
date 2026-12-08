//! Default machine assembly: wires CPU, bus, and all default devices together
//! using the memory map in `emu_core::memmap`.

use crate::fb::{FrameBuffer, Screen, SharedScreen};
use crate::finisher::TestFinisher;
use crate::input::{InputDevice, SharedInput};
use crate::gic::GicV3;
use crate::irq::IrqLines;
use crate::timer::GenericTimer;
use crate::uart::{UartIn, UartOut, UartPl011};
use emu_core::{memmap, Machine, SharedExit, SystemBus};
use emu_cpu::sysreg::{GicRegs, SharedCounter, SharedGic, SharedTimer, TimerRegs};
use emu_cpu::{Cpu, SysRegs};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Host-side handles to a running VM.
pub struct VmHandles {
    /// Bytes the guest transmitted on UART0.
    pub uart_out: UartOut,
    /// Bytes available for the guest to receive on UART0.
    pub uart_in: UartIn,
    /// Test-finisher exit flag (u64::MAX = still running).
    pub exit: SharedExit,
    /// Free-running counter backing CNTPCT_EL0.
    pub counter: SharedCounter,
    /// Generic timer state (shared with the CPU's sysregs).
    pub timer: SharedTimer,
    /// Interrupt lines.
    pub irqs: IrqLines,
    /// Display framebuffer (shared with the UI layer).
    pub screen: SharedScreen,
    /// Touch/key input queue (driven by the UI layer).
    pub input: SharedInput,
}

impl VmHandles {
    /// Drain all UART output produced so far.
    pub fn take_uart_output(&self) -> Vec<u8> {
        std::mem::take(&mut *self.uart_out.lock().unwrap())
    }

    /// Push bytes for the guest to read from UART0.
    pub fn push_uart_input(&self, bytes: &[u8]) {
        let mut rx = self.uart_in.lock().unwrap();
        for b in bytes {
            rx.push_back(*b);
        }
    }

    /// True if the test finisher fired.
    pub fn exit_code(&self) -> Option<u64> {
        let v = self.exit.load(Ordering::Relaxed);
        if v == u64::MAX {
            None
        } else {
            Some(v)
        }
    }
}

/// Build the default machine: CPU + RAM + PL011 + GICv3 + generic timer +
/// framebuffer + input queue + test finisher. Returns the machine and the
/// host-side handles.
pub fn default_machine(mem_bytes: u64) -> (Machine, VmHandles) {
    let screen: SharedScreen = Arc::new(Mutex::new(Screen::new(640, 360)));
    let input = crate::input::new_queue();
    default_machine_with_io(mem_bytes, screen, input)
}

/// Like [`default_machine`] but with externally-owned display/input state
/// (the UI server keeps the same handles).
pub fn default_machine_with_io(
    mem_bytes: u64,
    screen: SharedScreen,
    input: SharedInput,
) -> (Machine, VmHandles) {
    let counter: SharedCounter = Arc::new(AtomicU64::new(0));
    let timer: SharedTimer = Arc::new(Mutex::new(TimerRegs::default()));
    let exit: SharedExit = Arc::new(AtomicU64::new(u64::MAX));
    let irqs = IrqLines::new();

    let uart_out: UartOut = Arc::new(Mutex::new(Vec::new()));
    let uart_in: UartIn = Arc::new(Mutex::new(VecDeque::new()));

    let gic_core: SharedGic = Arc::new(Mutex::new(GicRegs::default()));
    let mut sysregs = SysRegs::new(counter.clone(), timer.clone());
    sysregs.attach_gic(gic_core.clone());
    let cpu = Cpu::new(sysregs);

    let mut bus = SystemBus::new();
    bus.add_ram(memmap::RAM_BASE, mem_bytes);
    bus.add_device(
        memmap::FINISHER_BASE,
        memmap::FINISHER_SIZE,
        Box::new(TestFinisher::new(exit.clone())),
    );
    bus.add_device(
        memmap::GICD_BASE,
        memmap::GICD_SIZE + memmap::GICR_SIZE,
        Box::new(GicV3::new(irqs.clone(), gic_core.clone())),
    );
    bus.add_device(
        memmap::UART0_BASE,
        memmap::UART0_SIZE,
        Box::new(UartPl011::new(
            uart_out.clone(),
            uart_in.clone(),
            irqs.clone(),
            memmap::UART0_IRQ,
        )),
    );
    bus.add_device(
        memmap::TIMER_BASE,
        memmap::TIMER_SIZE,
        Box::new(GenericTimer::new(
            counter.clone(),
            timer.clone(),
            irqs.clone(),
            memmap::TIMER_IRQ,
            memmap::VTIMER_IRQ,
        )),
    );
    bus.add_device(
        memmap::FB_BASE,
        memmap::FB_SIZE,
        Box::new(FrameBuffer::new(screen.clone())),
    );
    bus.add_device(
        memmap::INPUT_BASE,
        memmap::INPUT_SIZE,
        Box::new(InputDevice::new(input.clone())),
    );

    let machine = Machine::new(cpu, bus, counter.clone(), exit.clone());
    let handles = VmHandles {
        uart_out,
        uart_in,
        exit,
        counter,
        timer,
        irqs,
        screen,
        input,
    };
    (machine, handles)
}
