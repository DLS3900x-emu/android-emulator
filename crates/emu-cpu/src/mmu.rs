//! Stage-1 address translation (the MMU).
//!
//! Implements the AArch64 VMSAv8-64 translation regime for EL1/EL0 with
//! 4 KiB granules: TTBR0/TTBR1 regions, up to four table levels, 1 GiB / 2 MiB
//! block descriptors and 4 KiB page descriptors, attribute checks (AF, AP,
//! UXN/PXN) and a small TLB. 16 KiB / 64 KiB granules land later; translation
//! walks access physical memory directly through the [`Bus`].

use crate::bus::{Bus, MemSize};
use crate::sysreg::{self, SysRegs};
use std::collections::HashMap;

/// Kind of memory access being translated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Exec,
}

/// A translation / permission failure (carries the syndrome for ESR_ELx).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault {
    /// Fault Status Code (DFSC/IFSC) for the ESR ISS field.
    pub fsc: u8,
    /// Faulting virtual address (FAR_ELx).
    pub far: u64,
    /// Fault was on a write.
    pub write: bool,
    /// Fault was on an instruction fetch.
    pub exec: bool,
}

impl Fault {
    fn translation(level: u8, far: u64, access: Access) -> Fault {
        Fault {
            fsc: 0x04 | (level & 3),
            far,
            write: access == Access::Write,
            exec: access == Access::Exec,
        }
    }
    fn access_flag(level: u8, far: u64, access: Access) -> Fault {
        Fault {
            fsc: 0x08 | (level & 3),
            far,
            write: access == Access::Write,
            exec: access == Access::Exec,
        }
    }
    fn permission(level: u8, far: u64, access: Access) -> Fault {
        Fault {
            fsc: 0x0C | (level & 3),
            far,
            write: access == Access::Write,
            exec: access == Access::Exec,
        }
    }
    /// External abort on a valid translation (bus error downstream).
    pub fn external(far: u64, access: Access) -> Fault {
        Fault {
            fsc: 0x10,
            far,
            write: access == Access::Write,
            exec: access == Access::Exec,
        }
    }
}

/// Descriptor-derived attributes needed for permission checks.
#[derive(Debug, Clone, Copy)]
struct PageAttrs {
    ap: u8,   // AP[2:1] at descriptor bits 7:6
    af: bool, // access flag, bit 10
    uxn: bool, // bit 54
    pxn: bool, // bit 53
}

impl PageAttrs {
    fn from_desc(desc: u64) -> PageAttrs {
        PageAttrs {
            ap: ((desc >> 6) & 3) as u8,
            af: desc & (1 << 10) != 0,
            uxn: desc & (1 << 54) != 0,
            pxn: desc & (1 << 53) != 0,
        }
    }

    /// Check access permissions; `el` is the current exception level.
    fn check(&self, el: u8, access: Access) -> bool {
        let ro = self.ap & 0b10 != 0;
        let el0_ok = self.ap & 0b01 != 0;
        match access {
            Access::Read => !(el == 0 && !el0_ok),
            Access::Write => {
                if ro {
                    return false;
                }
                !(el == 0 && !el0_ok)
            }
            Access::Exec => {
                if el == 1 {
                    !self.pxn
                } else {
                    !self.uxn && el0_ok
                }
            }
        }
    }
}

/// One cached translation: VA page -> PA page + attrs.
#[derive(Debug, Clone, Copy)]
struct TlbEntry {
    pa_base: u64,
    attrs: PageAttrs,
    level: u8,
}

/// The translation engine.
pub struct Mmu {
    tlb: HashMap<u64, TlbEntry>,
}

impl Mmu {
    pub fn new() -> Self {
        Mmu {
            tlb: HashMap::new(),
        }
    }

    /// Drop all cached translations (TLBI, TTBR/TCR/SCTLR writes).
    pub fn invalidate_all(&mut self) {
        self.tlb.clear();
    }

    /// Translate `va` for `access` at `el`. On success returns the physical
    /// address; on failure a [`Fault`] with the architectural syndrome.
    pub fn translate(
        &mut self,
        bus: &mut dyn Bus,
        sysregs: &mut SysRegs,
        el: u8,
        va: u64,
        access: Access,
    ) -> Result<u64, Fault> {
        // MMU off (SCTLR_EL1.M = 0): flat physical addressing.
        let sctlr = sysregs.read(sysreg::keys::SCTLR_EL1);
        if sctlr & 1 == 0 {
            return Ok(va);
        }

        let tcr = sysregs.read(sysreg::keys::TCR_EL1);
        let t0sz = (tcr & 0x3f) as u32;
        let t1sz = ((tcr >> 16) & 0x3f) as u32;
        let tg0 = (tcr >> 14) & 3;
        let tg1 = (tcr >> 30) & 3;

        // Region select: TTBR0 = [0, 2^(64-T0SZ)), TTBR1 = [2^(64-T1SZ), 2^64).
        let ttbr0_top: u64 = if t0sz == 0 { u64::MAX } else { (1u64 << (64 - t0sz)) - 1 };
        let ttbr1_bottom: u64 = if t1sz == 0 { 0 } else { 1u64 << (64 - t1sz) };
        let (ttbr, tzs, epd, tg) = if va <= ttbr0_top {
            (
                sysregs.read(sysreg::keys::TTBR0_EL1),
                t0sz,
                tcr & (1 << 7) != 0, // EPD0
                tg0,
            )
        } else if va >= ttbr1_bottom {
            (
                sysregs.read(sysreg::keys::TTBR1_EL1),
                t1sz,
                tcr & (1 << 23) != 0, // EPD1
                tg1,
            )
        } else {
            return Err(Fault::translation(1, va, access));
        };

        // Only 4 KiB granules for now (TG0 = 0b00, TG1 = 0b10).
        let tg_ok = if va <= ttbr0_top { tg == 0 } else { tg == 2 };
        if !tg_ok {
            return Err(Fault::translation(1, va, access));
        }
        if epd {
            return Err(Fault::translation(1, va, access));
        }

        // TLB lookup.
        let va_page = va >> 12;
        if let Some(entry) = self.tlb.get(&va_page) {
            if entry.attrs.check(el, access) {
                return Ok(entry.pa_base | (va & 0xfff));
            }
            return Err(Fault::permission(entry.level, va, access));
        }

        // Walk. 4 KiB granule: 9 index bits per level, entry = 8 bytes.
        let va_bits = 64 - tzs;
        let levels = (va_bits - 12 + 8) / 9; // ceil((va_bits - 12) / 9)
        let start_level = 4 - levels;
        let mut table = ttbr & 0x0000_FFFF_FFFF_F000;

        for level in start_level..=3u32 {
            let idx = (va >> (12 + 9 * (3 - level))) & 0x1ff;
            let desc_addr = table + idx * 8;
            let desc = match bus.read(desc_addr, MemSize::B8) {
                Ok(v) => v,
                Err(_) => return Err(Fault::translation(level as u8, va, access)),
            };
            if desc & 1 == 0 {
                return Err(Fault::translation(level as u8, va, access));
            }
            let is_table = desc & 2 != 0;

            if level == 3 {
                // Page descriptor.
                if !is_table {
                    return Err(Fault::translation(3, va, access));
                }
                return self.finish(va, access, el, desc & 0x0000_FFFF_FFFF_F000, PageAttrs::from_desc(desc), 3);
            }
            if is_table {
                table = desc & 0x0000_FFFF_FFFF_F000;
            } else {
                // Block descriptor: 1 GiB (L1) or 2 MiB (L2).
                let mask = if level == 1 { (1u64 << 30) - 1 } else { (1u64 << 21) - 1 };
                let base = desc & !mask & 0x0000_FFFF_FFFF_FFFF;
                return self.finish(va, access, el, base, PageAttrs::from_desc(desc), level as u8);
            }
        }
        Err(Fault::translation(0, va, access))
    }

    /// Attribute checks + TLB fill + final PA assembly.
    fn finish(
        &mut self,
        va: u64,
        access: Access,
        el: u8,
        base: u64,
        attrs: PageAttrs,
        level: u8,
    ) -> Result<u64, Fault> {
        // Access flag (descriptor bit 10): a clear AF is an access-flag fault.
        if !attrs.af {
            return Err(Fault::access_flag(level, va, access));
        }
        if !attrs.check(el, access) {
            return Err(Fault::permission(level, va, access));
        }
        // Offset within the mapped region: 4 KiB page, 2 MiB or 1 GiB block.
        let off_mask = (1u64 << (12 + 9 * (3 - level))) - 1;
        let pa = base | (va & off_mask);
        self.tlb.insert(
            va >> 12,
            TlbEntry {
                pa_base: pa & !0xfff,
                attrs,
                level,
            },
        );
        Ok(pa)
    }
}

impl Default for Mmu {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysreg::{SharedCounter, SharedTimer, TimerRegs};
    use crate::TestBus;
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex};

    fn setup() -> (TestBus, SysRegs, Mmu) {
        let mut bus = TestBus::new();
        for i in 0..0x2000u64 {
            bus.mem.insert(0x500000 + i, 0);
        }
        let counter: SharedCounter = Arc::new(AtomicU64::new(0));
        let timer: SharedTimer = Arc::new(Mutex::new(TimerRegs::default()));
        let sysregs = SysRegs::new(counter, timer);
        (bus, sysregs, Mmu::new())
    }

    fn w64(bus: &mut TestBus, addr: u64, val: u64) {
        for i in 0..8 {
            bus.mem.insert(addr + i, ((val >> (8 * i)) & 0xff) as u8);
        }
    }

    /// Program a minimal 3-level regime: T0SZ=25 (39-bit VA), TTBR0 = 0x500000.
    fn enable_mmu(sysregs: &mut SysRegs) {
        sysregs.write(sysreg::keys::TTBR0_EL1, 0x500000);
        sysregs.write(sysreg::keys::TCR_EL1, 25 | (2 << 30)); // T0SZ=25, TG0=4K, TG1=4K
        sysregs.write(sysreg::keys::SCTLR_EL1, 1); // M=1
    }

    /// L1 block descriptor: 1 GiB identity map of the first two regions.
    fn map_gb_blocks(bus: &mut TestBus) {
        // L1 table at 0x500000: entry0 = [0, 1GiB), entry1 = [1GiB, 2GiB)
        let block = |pa: u64| pa | (1 << 10) | 0b01; // AF=1, AP=00 (EL1 RW), block
        w64(bus, 0x500000, block(0x0000_0000));
        w64(bus, 0x500008, block(0x4000_0000));
    }

    #[test]
    fn identity_block_translation() {
        let (mut bus, mut sysregs, mut mmu) = setup();
        enable_mmu(&mut sysregs);
        map_gb_blocks(&mut bus);
        let pa = mmu
            .translate(&mut bus, &mut sysregs, 1, 0x4000_1234, Access::Read)
            .unwrap();
        assert_eq!(pa, 0x4000_1234);
    }

    #[test]
    fn remapped_page() {
        let (mut bus, mut sysregs, mut mmu) = setup();
        enable_mmu(&mut sysregs);
        // L1 table: entry 1 -> L2 table at 0x501000 (pointing at 0x4000_0000..)
        // L2: entry 0 -> L3 table at 0x502000
        // L3: entry 5 -> page at 0x4000_5000
        w64(&mut bus, 0x500008, 0x501000 | 0b11); // L1 table desc
        w64(&mut bus, 0x501000, 0x502000 | 0b11); // L2 table desc
        w64(&mut bus, 0x502000 + 5 * 8, 0x4000_5000 | (1 << 10) | 0b11); // page, AF
        let pa = mmu
            .translate(&mut bus, &mut sysregs, 1, 0x4000_5432, Access::Read)
            .unwrap();
        assert_eq!(pa, 0x4000_5432 - 0x4000_5000 + 0x4000_5000); // page + offset
        assert_eq!(pa, 0x4000_5432);
    }

    #[test]
    fn translation_fault_on_invalid_desc() {
        let (mut bus, mut sysregs, mut mmu) = setup();
        enable_mmu(&mut sysregs);
        // L1 entry 1 is 0 (invalid)
        let f = mmu
            .translate(&mut bus, &mut sysregs, 1, 0x4000_0000, Access::Read)
            .unwrap_err();
        assert_eq!(f.fsc, 0x05); // translation fault, level 1
        assert_eq!(f.far, 0x4000_0000);
    }

    #[test]
    fn access_flag_fault() {
        let (mut bus, mut sysregs, mut mmu) = setup();
        enable_mmu(&mut sysregs);
        // Block with AF=0
        w64(&mut bus, 0x500008, 0x4000_0000 | 0b01);
        let f = mmu
            .translate(&mut bus, &mut sysregs, 1, 0x4000_0000, Access::Read)
            .unwrap_err();
        assert_eq!(f.fsc, 0x09); // access flag fault level 1
    }

    #[test]
    fn write_to_read_only_page_faults() {
        let (mut bus, mut sysregs, mut mmu) = setup();
        enable_mmu(&mut sysregs);
        // AP = 0b11 (read-only everywhere), AF=1
        w64(&mut bus, 0x500008, 0x4000_0000 | (0b11 << 6) | (1 << 10) | 0b01);
        assert!(mmu
            .translate(&mut bus, &mut sysregs, 1, 0x4000_0000, Access::Read)
            .is_ok());
        let f = mmu
            .translate(&mut bus, &mut sysregs, 1, 0x4000_0000, Access::Write)
            .unwrap_err();
        assert_eq!(f.fsc, 0x0D); // permission fault level 1
        assert!(f.write);
    }

    #[test]
    fn pxn_blocks_el1_exec() {
        let (mut bus, mut sysregs, mut mmu) = setup();
        enable_mmu(&mut sysregs);
        // PXN=1 (bit 53)
        w64(&mut bus, 0x500008, 0x4000_0000 | (1 << 53) | (1 << 10) | 0b01);
        assert!(mmu
            .translate(&mut bus, &mut sysregs, 1, 0x4000_0000, Access::Read)
            .is_ok());
        let f = mmu
            .translate(&mut bus, &mut sysregs, 1, 0x4000_0000, Access::Exec)
            .unwrap_err();
        assert_eq!(f.fsc & 0b1111_1100, 0x0C); // permission fault class
    }

    #[test]
    fn el0_denied_on_kernel_only_page() {
        let (mut bus, mut sysregs, mut mmu) = setup();
        enable_mmu(&mut sysregs);
        map_gb_blocks(&mut bus); // AP=00
        assert!(mmu
            .translate(&mut bus, &mut sysregs, 1, 0x4000_0000, Access::Read)
            .is_ok());
        assert!(mmu
            .translate(&mut bus, &mut sysregs, 0, 0x4000_0000, Access::Read)
            .is_err());
    }

    #[test]
    fn tlb_caches_and_invalidates() {
        let (mut bus, mut sysregs, mut mmu) = setup();
        enable_mmu(&mut sysregs);
        map_gb_blocks(&mut bus);
        let pa = mmu
            .translate(&mut bus, &mut sysregs, 1, 0x4000_2000, Access::Write)
            .unwrap();
        assert_eq!(pa, 0x4000_2000);
        // Rewrite the table to point elsewhere; the TLB must still return the
        // cached translation...
        w64(&mut bus, 0x500008, 0x8000_0000 | (1 << 10) | 0b01);
        let cached = mmu
            .translate(&mut bus, &mut sysregs, 1, 0x4000_2000, Access::Write)
            .unwrap();
        assert_eq!(cached, 0x4000_2000);
        // ...until it is invalidated.
        mmu.invalidate_all();
        let fresh = mmu
            .translate(&mut bus, &mut sysregs, 1, 0x4000_2000, Access::Write)
            .unwrap();
        assert_eq!(fresh, 0x8000_2000);
    }

    #[test]
    fn mmu_off_is_identity() {
        let (mut bus, mut sysregs, mut mmu) = setup();
        // SCTLR.M = 0 (default)
        let pa = mmu
            .translate(&mut bus, &mut sysregs, 1, 0xdead_0000, Access::Read)
            .unwrap();
        assert_eq!(pa, 0xdead_0000);
    }
}
