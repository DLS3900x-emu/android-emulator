//! Executable image loaders.
//!
//! * [`load_flat`] — raw machine code at a fixed base address
//! * [`load_elf64_aarch64`] — ELF64 little-endian AArch64 executables (ET_EXEC
//!   and static-pie ET_DYN), `PT_LOAD` segments copied into RAM, `.bss` zeroed
//! * [`dtb`] — flattened device tree builder for the virt machine
#![forbid(unsafe_code)]

pub mod dtb;

use emu_core::SystemBus;

/// Result of loading an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadedImage {
    /// Entry point (PC).
    pub entry: u64,
    /// Number of segments loaded.
    pub segments: usize,
}

/// Loading failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// Not an ELF file / wrong class / endianness.
    BadMagic,
    /// Not an AArch64 ELF (or wrong ELF type).
    Unsupported { msg: String },
    /// A segment does not fit in RAM.
    SegmentOutOfRange { vaddr: u64, memsz: u64 },
    /// Bus error while placing a segment.
    Bus(String),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::BadMagic => write!(f, "not an ELF64 little-endian image"),
            LoadError::Unsupported { msg } => write!(f, "unsupported image: {msg}"),
            LoadError::SegmentOutOfRange { vaddr, memsz } => {
                write!(f, "segment at {vaddr:#x} size {memsz:#x} does not fit in RAM")
            }
            LoadError::Bus(e) => write!(f, "bus error while loading: {e}"),
        }
    }
}

impl std::error::Error for LoadError {}

/// Load a flat binary at `base`, returning `base` as the entry point.
pub fn load_flat(bus: &mut SystemBus, data: &[u8], base: u64) -> Result<LoadedImage, LoadError> {
    bus.write_bytes(base, data).map_err(|e| LoadError::Bus(e.to_string()))?;
    Ok(LoadedImage {
        entry: base,
        segments: 1,
    })
}

// ELF64 constants
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_AARCH64: u16 = 183;
const PT_LOAD: u32 = 1;

fn rd16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}
fn rd32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}
fn rd64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

/// Load an ELF64 AArch64 executable into the machine's RAM.
pub fn load_elf64_aarch64(bus: &mut SystemBus, data: &[u8]) -> Result<LoadedImage, LoadError> {
    if data.len() < 64 || &data[0..4] != b"\x7fELF" {
        return Err(LoadError::BadMagic);
    }
    if data[4] != 2 || data[5] != 1 {
        return Err(LoadError::BadMagic); // only ELF64 little-endian
    }
    let e_type = rd16(data, 16);
    let e_machine = rd16(data, 18);
    if e_machine != EM_AARCH64 {
        return Err(LoadError::Unsupported {
            msg: format!("e_machine = {e_machine}, want EM_AARCH64"),
        });
    }
    if e_type != ET_EXEC && e_type != ET_DYN {
        return Err(LoadError::Unsupported {
            msg: format!("e_type = {e_type}, want ET_EXEC/ET_DYN"),
        });
    }
    let e_entry = rd64(data, 24);
    let e_phoff = rd64(data, 32) as usize;
    let e_phentsize = rd16(data, 54) as usize;
    let e_phnum = rd16(data, 56) as usize;
    if e_phentsize < 56 {
        return Err(LoadError::Unsupported {
            msg: "bad program header size".into(),
        });
    }

    let mut segments = 0usize;
    for i in 0..e_phnum {
        let ph = e_phoff + i * e_phentsize;
        if ph + 56 > data.len() {
            return Err(LoadError::BadMagic);
        }
        let p_type = rd32(data, ph);
        if p_type != PT_LOAD {
            continue;
        }
        let p_offset = rd64(data, ph + 8) as usize;
        let p_vaddr = rd64(data, ph + 16);
        let p_filesz = rd64(data, ph + 32) as usize;
        let p_memsz = rd64(data, ph + 40);
        let load_addr = p_vaddr;

        if p_offset + p_filesz > data.len() {
            return Err(LoadError::BadMagic);
        }
        bus.write_bytes(load_addr, &data[p_offset..p_offset + p_filesz])
            .map_err(|_| LoadError::SegmentOutOfRange {
                vaddr: load_addr,
                memsz: p_memsz,
            })?;
        if p_memsz as usize > p_filesz {
            bus.zero_bytes(load_addr + p_filesz as u64, p_memsz - p_filesz as u64)
                .map_err(|_| LoadError::SegmentOutOfRange {
                    vaddr: load_addr,
                    memsz: p_memsz,
                })?;
        }
        segments += 1;
    }
    if segments == 0 {
        return Err(LoadError::Unsupported {
            msg: "no PT_LOAD segments".into(),
        });
    }
    Ok(LoadedImage {
        entry: e_entry,
        segments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use emu_core::Bus;

    /// Assemble a minimal ELF64 AArch64 ET_EXEC with one PT_LOAD segment.
    fn build_test_elf(code: &[u8], vaddr: u64, entry: u64) -> Vec<u8> {
        let mut elf = vec![0u8; 64 + 56 + code.len()];
        // e_ident
        elf[0..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2; // ELFCLASS64
        elf[5] = 1; // ELFDATA2LSB
        elf[6] = 1; // EV_CURRENT
        elf[16..18].copy_from_slice(&ET_EXEC.to_le_bytes());
        elf[18..20].copy_from_slice(&EM_AARCH64.to_le_bytes());
        elf[20..24].copy_from_slice(&1u32.to_le_bytes()); // version
        elf[24..32].copy_from_slice(&entry.to_le_bytes());
        elf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        elf[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
        elf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
        elf[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum
        // phdr
        let ph = 64;
        elf[ph..ph + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        elf[ph + 8..ph + 16].copy_from_slice(&((64 + 56) as u64).to_le_bytes()); // p_offset
        elf[ph + 16..ph + 24].copy_from_slice(&vaddr.to_le_bytes());
        elf[ph + 24..ph + 32].copy_from_slice(&vaddr.to_le_bytes()); // p_paddr
        elf[ph + 32..ph + 40].copy_from_slice(&(code.len() as u64).to_le_bytes());
        elf[ph + 40..ph + 48].copy_from_slice(&(code.len() as u64 + 16).to_le_bytes()); // memsz > filesz
        elf[ph + 48..ph + 52].copy_from_slice(&5u32.to_le_bytes()); // R+X
        elf[ph + 52..ph + 56].copy_from_slice(&0x1000u32.to_le_bytes());
        elf[64 + 56..].copy_from_slice(code);
        elf
    }

    #[test]
    fn loads_segments_and_entry() {
        let mut bus = SystemBus::new();
        bus.add_ram(0x4000_0000, 0x1_0000);
        let code = [0x1f, 0x20, 0x03, 0xd5, 0x00, 0x00, 0x40, 0xd4]; // NOP; HLT
        let elf = build_test_elf(&code, 0x4000_0000, 0x4000_0000);
        let img = load_elf64_aarch64(&mut bus, &elf).unwrap();
        assert_eq!(img.entry, 0x4000_0000);
        assert_eq!(img.segments, 1);
        assert_eq!(bus.read(0x4000_0000, emu_core::MemSize::B4).unwrap(), 0xd503201f);
        // bss tail zeroed
        assert_eq!(bus.read(0x4000_0008, emu_core::MemSize::B8).unwrap(), 0);
    }

    #[test]
    fn rejects_non_elf() {
        let mut bus = SystemBus::new();
        bus.add_ram(0, 0x1000);
        assert!(load_elf64_aarch64(&mut bus, b"not an elf").is_err());
    }

    #[test]
    fn flat_load_entry_is_base() {
        let mut bus = SystemBus::new();
        bus.add_ram(0x1000, 0x1000);
        let img = load_flat(&mut bus, &[1, 2, 3, 4], 0x1800).unwrap();
        assert_eq!(img.entry, 0x1800);
        assert_eq!(bus.read(0x1800, emu_core::MemSize::B4).unwrap(), 0x04030201);
    }
}
