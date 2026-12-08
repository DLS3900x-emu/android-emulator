//! ARM PL011 UART (console device).
//!
//! Register model follows the PL011 TRM. TX bytes are collected in a shared
//! buffer the host drains; RX bytes are pushed by the host. The interrupt line
//! (SPI 33 by default) asserts while RX data is available and RX interrupts
//! are unmasked.

use crate::irq::IrqLines;
use emu_core::{BusError, MemSize, MmioDevice};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// Shared host-side TX stream.
pub type UartOut = Arc<Mutex<Vec<u8>>>;
/// Shared host-side RX queue.
pub type UartIn = Arc<Mutex<VecDeque<u8>>>;

pub struct UartPl011 {
    tx: UartOut,
    rx: UartIn,
    irqs: IrqLines,
    irq_num: u32,
    /// Control register state (latched; only RX/TX enable matter here).
    cr: u32,
    /// Interrupt mask set/clear (bit 4 = RXIM, bit 5 = TXIM).
    imsc: u32,
    ibrd: u32,
    fbrd: u32,
    lcr: u32,
}

impl UartPl011 {
    pub fn new(tx: UartOut, rx: UartIn, irqs: IrqLines, irq_num: u32) -> Self {
        UartPl011 {
            tx,
            rx,
            irqs,
            irq_num,
            cr: 0x300, // TXE | RXE out of reset
            imsc: 0,
            ibrd: 0,
            fbrd: 0,
            lcr: 0,
        }
    }

    fn update_irq(&mut self) {
        let rx_avail = !self.rx.lock().unwrap().is_empty();
        let rx_int = self.imsc & (1 << 4) != 0;
        self.irqs.set(self.irq_num, rx_avail && rx_int);
    }
}

impl MmioDevice for UartPl011 {
    fn name(&self) -> &str {
        "uart0"
    }

    fn read(&mut self, offset: u64, size: MemSize) -> Result<u64, BusError> {
        let _ = size;
        Ok(match offset {
            0x00 => {
                // DR: pop RX (bit 8-10 = error flags, always 0 here)
                let v = self.rx.lock().unwrap().pop_front().unwrap_or(0) as u64;
                self.update_irq();
                v
            }
            0x18 => {
                // FR: TXFF always clear (host drains instantly), RXFE when empty
                let empty = self.rx.lock().unwrap().is_empty();
                if empty {
                    1 << 4
                } else {
                    0
                }
            }
            0x24 => self.ibrd as u64,
            0x28 => self.fbrd as u64,
            0x2c => self.lcr as u64,
            0x30 => self.cr as u64,
            0x38 => self.imsc as u64,
            0x3c => 0, // RIS
            0x40 => 0, // MIS
            _ => 0,
        })
    }

    fn write(&mut self, offset: u64, size: MemSize, val: u64) -> Result<(), BusError> {
        let _ = size;
        match offset {
            0x00 => {
                // DR: transmit
                if self.cr & 0x100 != 0 {
                    self.tx.lock().unwrap().push(val as u8);
                }
            }
            0x24 => self.ibrd = val as u32,
            0x28 => self.fbrd = val as u32,
            0x2c => self.lcr = val as u32,
            0x30 => self.cr = val as u32,
            0x38 => {
                self.imsc = val as u32;
                self.update_irq();
            }
            0x44 => {
                // ICR: write-1-to-clear, nothing latched in this model
                self.update_irq();
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make() -> (UartPl011, UartOut, UartIn) {
        let tx: UartOut = Arc::new(Mutex::new(Vec::new()));
        let rx: UartIn = Arc::new(Mutex::new(VecDeque::new()));
        let uart = UartPl011::new(tx.clone(), rx.clone(), IrqLines::new(), 33);
        (uart, tx, rx)
    }

    #[test]
    fn tx_collects_bytes() {
        let (mut uart, tx, _) = make();
        for c in b"hi" {
            uart.write(0x00, MemSize::B1, *c as u64).unwrap();
        }
        assert_eq!(&tx.lock().unwrap()[..], b"hi");
    }

    #[test]
    fn rx_reports_empty_flag() {
        let (mut uart, _, rx) = make();
        assert_eq!(uart.read(0x18, MemSize::B4).unwrap(), 1 << 4);
        rx.lock().unwrap().push_back(b'x');
        assert_eq!(uart.read(0x18, MemSize::B4).unwrap(), 0);
        assert_eq!(uart.read(0x00, MemSize::B1).unwrap(), b'x' as u64);
        assert_eq!(uart.read(0x18, MemSize::B4).unwrap(), 1 << 4);
    }
}
