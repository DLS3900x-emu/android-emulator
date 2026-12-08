//! Test finisher device.
//!
//! A 32-bit write to this device ends the VM run with the written exit code.
//! Used by firmware tests and CI to report pass/fail without semihosting.

use emu_core::{BusError, MemSize, MmioDevice, SharedExit};
use std::sync::atomic::Ordering;

pub struct TestFinisher {
    exit: SharedExit,
}

impl TestFinisher {
    pub fn new(exit: SharedExit) -> Self {
        TestFinisher { exit }
    }
}

impl MmioDevice for TestFinisher {
    fn name(&self) -> &str {
        "finisher"
    }

    fn read(&mut self, _offset: u64, _size: MemSize) -> Result<u64, BusError> {
        let v = self.exit.load(Ordering::Relaxed);
        Ok(if v == u64::MAX { 0 } else { v })
    }

    fn write(&mut self, _offset: u64, _size: MemSize, val: u64) -> Result<(), BusError> {
        self.exit.store(val & 0xffff_ffff, Ordering::Relaxed);
        Ok(())
    }
}
