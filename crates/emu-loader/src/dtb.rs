//! Flattened device tree (DTB) builder for the emu virt machine.
//!
//! Produces the blob a Linux kernel expects in X0 at entry: header,
//! (empty) memory-reservation block, structure block and strings block,
//! describing our fixed machine: RAM, one Cortex-A57-class CPU, the ARMv8
//! generic timer, a GICv3 interrupt controller, a PL011 UART and PSCI
//! over HVC.
//!
//! Reference: Devicetree Specification v0.4, chapter 5 (flattened format).

#![allow(dead_code)]

/// Device tree blob magic (big-endian 0xd00dfeed).
pub const FDT_MAGIC: u32 = 0xd00d_feed;
const FDT_BEGIN_NODE: u32 = 1;
const FDT_END_NODE: u32 = 2;
const FDT_PROP: u32 = 3;
const FDT_END: u32 = 9;

/// IRQ type cell values (kernel `dt-bindings/interrupt-controller/irq.h`).
const IRQ_TYPE_LEVEL_HIGH: u32 = 4;
const GIC_SPI: u32 = 0;
const GIC_PPI: u32 = 1;

struct Writer {
    strings: Vec<u8>,
    struct_blk: Vec<u8>,
}

impl Writer {
    fn name_offset(&mut self, name: &str) -> u32 {
        // intern: reuse an existing copy if present
        let bytes = self.strings.windows(name.len() + 1).position(|w| {
            w == [name.as_bytes(), &[0u8]].concat().as_slice()
        });
        if let Some(p) = bytes {
            return p as u32;
        }
        let off = self.strings.len() as u32;
        self.strings.extend_from_slice(name.as_bytes());
        self.strings.push(0);
        off
    }

    fn u32be(&mut self, v: u32) {
        self.struct_blk.extend_from_slice(&v.to_be_bytes());
    }

    fn begin_node(&mut self, name: &str) {
        self.u32be(FDT_BEGIN_NODE);
        self.struct_blk.extend_from_slice(name.as_bytes());
        self.struct_blk.push(0);
        while self.struct_blk.len() % 4 != 0 {
            self.struct_blk.push(0);
        }
    }

    fn end_node(&mut self) {
        self.u32be(FDT_END_NODE);
    }

    fn prop(&mut self, name: &str, value: &[u8]) {
        let off = self.name_offset(name);
        self.u32be(FDT_PROP);
        self.u32be(value.len() as u32);
        self.u32be(off);
        self.struct_blk.extend_from_slice(value);
        while self.struct_blk.len() % 4 != 0 {
            self.struct_blk.push(0);
        }
    }

    fn prop_u32(&mut self, name: &str, v: u32) {
        self.prop(name, &v.to_be_bytes());
    }

    fn prop_str(&mut self, name: &str, v: &str) {
        let mut b = v.as_bytes().to_vec();
        b.push(0);
        self.prop(name, &b);
    }

    fn prop_empty(&mut self, name: &str) {
        self.prop(name, &[]);
    }

    /// #address-cells=2 / #size-cells=2 register tuple.
    fn prop_reg(&mut self, name: &str, addr: u64, size: u64) {
        let mut b = Vec::with_capacity(16);
        b.extend_from_slice(&addr.to_be_bytes());
        b.extend_from_slice(&size.to_be_bytes());
        self.prop(name, &b);
    }
}

/// Build the DTB for the emu virt machine.
///
/// * `ram_base` / `ram_size` — the RAM region described in `/memory`
/// * `bootargs` — kernel command line placed in `/chosen`
pub fn build_virt_dtb(ram_base: u64, ram_size: u64, bootargs: &str) -> Vec<u8> {
    let mut w = Writer {
        strings: Vec::new(),
        struct_blk: Vec::new(),
    };

    // Root
    w.begin_node("");
    w.prop_u32("#address-cells", 2);
    w.prop_u32("#size-cells", 2);
    w.prop_str("compatible", "linux,dummy-virt");
    w.prop_str("model", "emu virt");

    w.begin_node("chosen");
    w.prop_str("bootargs", bootargs);
    w.prop_str("stdout-path", "/pl011@9000000");
    w.end_node();

    w.begin_node("memory@40000000");
    w.prop_str("device_type", "memory");
    w.prop_reg("reg", ram_base, ram_size);
    w.end_node();

    w.begin_node("cpus");
    w.prop_u32("#address-cells", 1);
    w.prop_u32("#size-cells", 0);
    w.begin_node("cpu@0");
    w.prop_str("device_type", "cpu");
    w.prop_str("compatible", "arm,cortex-a57");
    w.prop_u32("reg", 0);
    w.prop_str("enable-method", "psci");
    w.end_node();
    w.end_node();

    w.begin_node("timer");
    w.prop_str("compatible", "arm,armv8-timer");
    // [nSPPI 13 (EL1 phys), 14 (virt? order per QEMU virt: 13,14,11,10)]
    // INTIDs: PPI 13=29, 14=30, 11=27, 10=26 — matches our timer device.
    let mut ints = Vec::new();
    for ppi in [13u32, 14, 11, 10] {
        ints.extend_from_slice(&GIC_PPI.to_be_bytes());
        ints.extend_from_slice(&ppi.to_be_bytes());
        ints.extend_from_slice(&(0xff00 | IRQ_TYPE_LEVEL_HIGH).to_be_bytes());
    }
    w.prop("interrupts", &ints);
    w.prop_empty("always-on");
    w.end_node();

    w.begin_node("intc");
    w.prop_str("compatible", "arm,gic-v3");
    w.prop_u32("#interrupt-cells", 3);
    w.prop_empty("interrupt-controller");
    w.prop_u32("#address-cells", 2);
    w.prop_u32("#size-cells", 2);
    w.prop_empty("ranges");
    // GICD (64K) + GICR redistributor region (control + SGI frames, 128K)
    let mut regs = Vec::new();
    regs.extend_from_slice(&0x0800_0000u64.to_be_bytes());
    regs.extend_from_slice(&0x1_0000u64.to_be_bytes());
    regs.extend_from_slice(&0x0801_0000u64.to_be_bytes());
    regs.extend_from_slice(&0x2_0000u64.to_be_bytes());
    w.prop("reg", &regs);
    w.prop_u32("phandle", 1);
    w.end_node();

    w.begin_node("pl011@9000000");
    w.prop("compatible", b"arm,pl011\0arm,primecell\0");
    w.prop_reg("reg", 0x0900_0000, 0x1000);
    let mut uart_int = Vec::new();
    uart_int.extend_from_slice(&GIC_SPI.to_be_bytes());
    uart_int.extend_from_slice(&1u32.to_be_bytes()); // SPI 1 = INTID 33
    uart_int.extend_from_slice(&IRQ_TYPE_LEVEL_HIGH.to_be_bytes());
    w.prop("interrupts", &uart_int);
    w.prop_u32("clocks", 2); // phandle of clk24m
    w.prop_str("clock-names", "apb_pclk");
    w.end_node();

    w.begin_node("clk24m");
    w.prop_str("compatible", "fixed-clock");
    w.prop_u32("#clock-cells", 0);
    w.prop_u32("clock-frequency", 24_000_000);
    w.prop_u32("phandle", 2);
    w.end_node();

    w.begin_node("psci");
    w.prop_str("compatible", "arm,psci-0.2");
    w.prop_str("method", "hvc");
    w.end_node();

    w.end_node(); // root

    w.struct_blk.push(0);
    w.struct_blk.push(0);
    w.struct_blk.push(0);
    w.struct_blk.push(0); // FDT_END + pad
    // replace last u32 with FDT_END
    let n = w.struct_blk.len();
    w.struct_blk[n - 4..].copy_from_slice(&FDT_END.to_be_bytes());

    // Assemble: header (40) + rsvmap (16) + struct + strings
    let header_size = 40u32;
    let rsv_off = header_size;
    let struct_off = rsv_off + 16;
    let strings_off = struct_off + w.struct_blk.len() as u32;
    let total = strings_off + w.strings.len() as u32;

    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&FDT_MAGIC.to_be_bytes());
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(&struct_off.to_be_bytes());
    out.extend_from_slice(&strings_off.to_be_bytes());
    out.extend_from_slice(&rsv_off.to_be_bytes());
    out.extend_from_slice(&17u32.to_be_bytes()); // version
    out.extend_from_slice(&16u32.to_be_bytes()); // last compatible version
    out.extend_from_slice(&0u32.to_be_bytes()); // boot_cpuid_phys
    out.extend_from_slice(&(w.strings.len() as u32).to_be_bytes());
    out.extend_from_slice(&(w.struct_blk.len() as u32).to_be_bytes());
    // empty memory reservation block: two zero u64s
    out.extend_from_slice(&0u64.to_be_bytes());
    out.extend_from_slice(&0u64.to_be_bytes());
    out.extend_from_slice(&w.struct_blk);
    out.extend_from_slice(&w.strings);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    // totalsize = full length including trailing pad
    let total = out.len() as u32;
    out[4..8].copy_from_slice(&total.to_be_bytes());
    out
}

/// Structural sanity checks used by the unit tests (and handy in dev):
/// verify the header math and that every property name resolves.
pub fn verify_dtb(blob: &[u8]) -> Result<(), String> {
    if blob.len() < 40 {
        return Err("too short".into());
    }
    let be32 = |o: usize| u32::from_be_bytes([blob[o], blob[o + 1], blob[o + 2], blob[o + 3]]);
    if be32(0) != FDT_MAGIC {
        return Err(format!("bad magic {:#x}", be32(0)));
    }
    let total = be32(4) as usize;
    if total != blob.len() {
        return Err(format!("totalsize {} != len {}", total, blob.len()));
    }
    let struct_off = be32(8) as usize;
    let strings_off = be32(12) as usize;
    if struct_off >= blob.len() || strings_off > blob.len() {
        return Err("block offsets out of range".into());
    }
    // walk the struct block to FDT_END
    let mut p = struct_off;
    let mut depth = 0usize;
    loop {
        if p + 4 > blob.len() {
            return Err("struct truncated".into());
        }
        match be32(p) {
            FDT_BEGIN_NODE => {
                depth += 1;
                p += 4;
                while p < blob.len() && blob[p] != 0 {
                    p += 1;
                }
                p += 1;
                while p % 4 != 0 {
                    p += 1;
                }
            }
            FDT_END_NODE => {
                depth = depth.saturating_sub(1);
                p += 4;
            }
            FDT_PROP => {
                if p + 12 > blob.len() {
                    return Err("prop truncated".into());
                }
                let len = be32(p + 4) as usize;
                let nameoff = be32(p + 8) as usize;
                if strings_off + nameoff >= blob.len() {
                    return Err("bad nameoff".into());
                }
                p += 12 + len;
                while p % 4 != 0 {
                    p += 1;
                }
            }
            FDT_END => break,
            other => return Err(format!("bad token {other} at {p}")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_verifies() {
        let dtb = build_virt_dtb(0x4000_0000, 256 * 1024 * 1024, "console=ttyAMA0");
        verify_dtb(&dtb).unwrap();
        assert_eq!(dtb.len() % 4, 0);
        // the bootargs string must appear verbatim
        assert!(dtb
            .windows(b"console=ttyAMA0".len())
            .any(|w| w == b"console=ttyAMA0"));
        // and the UART register base (address cell pair: hi then lo)
        assert!(dtb.windows(4).any(|w| w == 0x0900_0000u32.to_be_bytes()));
    }

    #[test]
    fn detects_corruption() {
        let mut dtb = build_virt_dtb(0x4000_0000, 0x1000_0000, "");
        assert!(verify_dtb(&dtb).is_ok());
        // corrupt the first struct token (FDT_BEGIN_NODE lives at struct_off)
        let be32 = |o: usize| {
            u32::from_be_bytes([dtb[o], dtb[o + 1], dtb[o + 2], dtb[o + 3]]) as usize
        };
        let struct_off = be32(8);
        dtb[struct_off + 3] ^= 0xff;
        assert!(verify_dtb(&dtb).is_err());
    }

    #[test]
    fn interned_property_names() {
        // "reg" appears in several nodes but is stored once in the strings block
        let dtb = build_virt_dtb(0x4000_0000, 0x1000_0000, "");
        let be32 = |o: usize| {
            u32::from_be_bytes([dtb[o], dtb[o + 1], dtb[o + 2], dtb[o + 3]]) as usize
        };
        let strings_off = be32(12);
        let strings = &dtb[strings_off..];
        let count = strings
            .split(|b| *b == 0)
            .filter(|s| s == b"reg")
            .count();
        assert_eq!(count, 1);
    }
}
