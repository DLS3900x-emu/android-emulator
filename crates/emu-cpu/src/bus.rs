//! Memory bus abstraction shared by the CPU core and the machine.
//!
//! The CPU only ever talks to memory through the [`Bus`] trait; the concrete
//! implementation lives in `emu-core` (`SystemBus`) and dispatches physical
//! addresses to RAM or MMIO devices.

/// Access width of a single bus transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemSize {
    B1,
    B2,
    B4,
    B8,
}

impl MemSize {
    /// Width in bytes.
    pub fn bytes(self) -> u64 {
        match self {
            MemSize::B1 => 1,
            MemSize::B2 => 2,
            MemSize::B4 => 4,
            MemSize::B8 => 8,
        }
    }

    /// `log2(bytes)` — the size encoding used by many instruction fields.
    pub fn log2(self) -> u32 {
        match self {
            MemSize::B1 => 0,
            MemSize::B2 => 1,
            MemSize::B4 => 2,
            MemSize::B8 => 3,
        }
    }

    /// Mask covering `bytes` worth of bits.
    pub fn mask(self) -> u64 {
        match self {
            MemSize::B1 => 0xff,
            MemSize::B2 => 0xffff,
            MemSize::B4 => 0xffff_ffff,
            MemSize::B8 => u64::MAX,
        }
    }

    /// Build a size from a `log2` encoding (0..=3).
    pub fn from_log2(log2: u32) -> Option<MemSize> {
        match log2 {
            0 => Some(MemSize::B1),
            1 => Some(MemSize::B2),
            2 => Some(MemSize::B4),
            3 => Some(MemSize::B8),
            _ => None,
        }
    }
}

/// A failed bus transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusError {
    /// The physical address is not backed by RAM or a device.
    Unmapped { addr: u64, size: MemSize },
    /// The access is not naturally aligned and the target requires alignment.
    Unaligned { addr: u64, size: MemSize },
    /// A device rejected the access.
    Device { device: String, msg: String },
}

impl std::fmt::Display for BusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BusError::Unmapped { addr, size } => {
                write!(f, "unmapped {}-byte access at {:#018x}", size.bytes(), addr)
            }
            BusError::Unaligned { addr, size } => {
                write!(f, "unaligned {}-byte access at {:#018x}", size.bytes(), addr)
            }
            BusError::Device { device, msg } => write!(f, "device '{device}': {msg}"),
        }
    }
}

impl std::error::Error for BusError {}

/// Physical memory interface as seen by the CPU.
///
/// All values are little-endian. RAM targets accept unaligned accesses
/// (AArch64 with SCTLR_ELx.A = 0); MMIO targets require natural alignment.
pub trait Bus {
    fn read(&mut self, addr: u64, size: MemSize) -> Result<u64, BusError>;
    fn write(&mut self, addr: u64, size: MemSize, val: u64) -> Result<(), BusError>;
}
