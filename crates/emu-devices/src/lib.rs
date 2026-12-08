//! Device models for the `emu` emulator.
//!
//! | device       | model                                | MMIO base (see `emu_core::memmap`) |
//! |--------------|--------------------------------------|------------------------------------|
//! | `uart0`      | ARM PL011 UART (console)             | 0x0900_0000                        |
//! | `gicv2`      | GICv2 distributor + CPU interface    | 0x0800_0000                        |
//! | `timer`      | ARM generic timer (CNTP/CNTV + PPI)  | 0x0901_0000                        |
//! | `finisher`   | test exit device                     | 0x0010_0000                        |
#![forbid(unsafe_code)]

pub mod finisher;
pub mod gic;
pub mod irq;
pub mod timer;
pub mod uart;
pub mod vm;

pub use finisher::TestFinisher;
pub use gic::GicV2;
pub use irq::IrqLines;
pub use timer::GenericTimer;
pub use uart::UartPl011;
pub use vm::{default_machine, VmHandles};
