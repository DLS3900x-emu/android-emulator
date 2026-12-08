//! Advanced SIMD load/store structures (LD1–LD4 / ST1–ST4, LD1R–LD4R).
//!
//! These are the workhorses of optimized memcpy/memset and pixel loops.
//! Encoding reference: QEMU `target/arm/tcg/a64.decode` (`ldst_mult`,
//! `ldst_single`, `LD_single_repl`) cross-checked against LLVM MC tests
//! (`llvm/test/MC/AArch64/neon-simd-ldst-*.s`, `arm64-simd-ldst.s`).
//!
//! Addressing forms (all structures): no offset `[Xn]` (Rm = 0), and
//! post-index `[Xn], Xm` (Rm = m) or `[Xn], #imm` (Rm = 31, imm = total
//! bytes). There is no pre-index form.
//!
//! Dispatch (within SIMD&FP ld/st group 0110):
//! * bit 29 = 1 → load/store pair (handled in exec.rs)
//! * bits 29:24 = 001100 → multiple structure
//! * bits 29:24 = 001101 → single structure (loads with bits 15:14 = 11 and
//!   bit 12 = 0 are the replicating LD1R–LD4R forms)

use crate::bus::{Bus, MemSize};
use crate::StepResult;
use crate::Cpu;

/// Extract element `idx` (element-sized `ebytes`) from a 128-bit vector.
pub fn elem_get(v: u128, idx: u32, ebytes: u32) -> u64 {
    let shift = idx * ebytes * 8;
    ((v >> shift) & ((1u128 << (ebytes * 8)) - 1)) as u64
}

/// Set element `idx` (element-sized `ebytes`) in a 128-bit vector.
pub fn elem_set(v: &mut u128, idx: u32, ebytes: u32, val: u64) {
    let shift = idx * ebytes * 8;
    let mask = ((1u128 << (ebytes * 8)) - 1) << shift;
    *v = (*v & !mask) | (((val as u128) << shift) & mask);
}

/// Number of elements of size `ebytes` in a vector of `q` (0: 8 bytes, 1: 16).
pub fn lanes(q: u32, ebytes: u32) -> u32 {
    (if q != 0 { 16 } else { 8 }) / ebytes
}

/// Load/store multiple & single structures (group 0110, bits 29:24 = 0011x0).
pub fn exec_ldst_struct(
    cpu: &mut Cpu,
    bus: &mut dyn Bus,
    insn: u32,
    insn_addr: u64,
) -> StepResult {
    let q = (insn >> 30) & 1;
    let p = (insn >> 23) & 1;
    let l = (insn >> 22) & 1;
    let rm = (insn >> 16) & 0x1F;
    let rn = (insn >> 5) & 0x1F;
    let rt = insn & 0x1F;

    // Rm = 0 (not X0!) marks the no-offset form; Rm = 31 with p = 1 is the
    // immediate post-index form. (QEMU: unallocated when p = 0 && rm != 0.)
    if p == 0 && rm != 0 {
        return unknown(cpu, insn, insn_addr);
    }
    let base = cpu.gpr_sp(rn);

    if (insn >> 24) & 1 == 1 {
        exec_single(cpu, bus, insn, insn_addr, l, q, p, rm, rn, rt, base)
    } else {
        exec_multiple(cpu, bus, insn, insn_addr, l, q, p, rm, rn, rt, base)
    }
}

fn unknown(_cpu: &Cpu, insn: u32, insn_addr: u64) -> StepResult {
    StepResult::Exception(crate::Exception {
        class: crate::ec::UNKNOWN,
        iss: insn & 0x01ff_ffff,
        elr: insn_addr,
        target_el: 1,
    })
}

fn writeback(cpu: &mut Cpu, p: u32, rm: u32, rn: u32, base: u64, total: u64) {
    if p == 1 {
        let delta = if rm == 31 { total } else { cpu.gpr(rm) };
        cpu.set_gpr_sp(rn, base.wrapping_add(delta));
    }
}

/// LD1–LD4 / ST1–ST4, multiple-structure form.
fn exec_multiple(
    cpu: &mut Cpu,
    bus: &mut dyn Bus,
    insn: u32,
    insn_addr: u64,
    l: u32,
    q: u32,
    p: u32,
    rm: u32,
    rn: u32,
    rt: u32,
    base: u64,
) -> StepResult {
    let size = (insn >> 10) & 3;
    let opcode = (insn >> 12) & 0xF;
    // (repeat count, structure elements) per bits 15:12.
    let (rpt, selem) = match opcode {
        0b0000 => (1, 4), // LD4/ST4 {4 regs}
        0b0010 => (4, 1), // LD1/ST1 {4 regs}
        0b0100 => (1, 3), // LD3/ST3
        0b0110 => (3, 1), // LD1/ST1 {3 regs}
        0b0111 => (1, 1), // LD1/ST1 {1 reg}
        0b1000 => (1, 2), // LD2/ST2
        0b1010 => (2, 1), // LD1/ST1 {2 regs}
        _ => return unknown(cpu, insn, insn_addr),
    };
    if size == 3 && q == 0 && selem != 1 {
        return unknown(cpu, insn, insn_addr);
    }

    let ebytes = 1u64 << size;
    let elements = ((if q != 0 { 16 } else { 8 }) >> size) as u64;
    let total = (rpt * selem * (if q != 0 { 16 } else { 8 })) as u64;

    let mut addr = base;
    for r in 0..rpt {
        for e in 0..elements {
            for xs in 0..selem {
                let tt = (rt + r + xs) % 32;
                if l == 1 {
                    let v = match cpu.load(bus, addr, mem_size(size)) {
                        Ok(v) => v,
                        Err(f) => return cpu.raise_fault(f, insn_addr),
                    };
                    let mut reg = cpu.vreg(tt);
                    elem_set(&mut reg, e as u32, ebytes as u32, v);
                    cpu.set_vreg(tt, reg);
                } else {
                    let v = elem_get(cpu.vreg(tt), e as u32, ebytes as u32);
                    if let Err(f) = cpu.store(bus, addr, mem_size(size), v) {
                        return cpu.raise_fault(f, insn_addr);
                    }
                }
                addr = addr.wrapping_add(ebytes);
            }
        }
    }
    // Loads of non-quad forms zero the high 64 bits of each written register.
    if l == 1 && q == 0 {
        for r in 0..(rpt * selem) {
            let tt = (rt + r) % 32;
            let reg = cpu.vreg(tt) & 0xFFFF_FFFF_FFFF_FFFF;
            cpu.set_vreg(tt, reg);
        }
    }
    writeback(cpu, p, rm, rn, base, total);
    StepResult::Continue
}

/// LD1–LD4 / ST1–ST4 single structure, and replicating LD1R–LD4R.
fn exec_single(
    cpu: &mut Cpu,
    bus: &mut dyn Bus,
    insn: u32,
    insn_addr: u64,
    l: u32,
    q: u32,
    p: u32,
    rm: u32,
    rn: u32,
    rt: u32,
    base: u64,
) -> StepResult {
    // LD1R–LD4R: bits 15:14 = 11, bit 12 = 0 (loads only).
    let repl = l == 1 && (insn >> 14) & 3 == 3 && (insn >> 12) & 1 == 0;

    // Element size (scale) classes, per QEMU patterns.
    let scale = if repl {
        (insn >> 10) & 3
    } else {
        match (insn >> 14) & 3 {
            0b00 => 0, // B
            0b01 => 1, // H
            0b10 => {
                if (insn >> 10) & 3 == 0 {
                    2 // S: bits 11:10 = 00
                } else if (insn >> 10) & 7 == 0b001 {
                    3 // D: bits 12:10 = 001
                } else {
                    return unknown(cpu, insn, insn_addr);
                }
            }
            _ => return unknown(cpu, insn, insn_addr),
        }
    };
    let ebytes = 1u64 << scale;

    // Number of structure elements (registers): bits 13 and 21.
    let selem = ((((insn >> 13) & 1) << 1) | ((insn >> 21) & 1)) + 1;

    // Element index within the register.
    let index = match scale {
        0 => (((insn >> 30) & 1) << 3) | ((insn >> 10) & 7),
        1 => (((insn >> 30) & 1) << 2) | ((insn >> 11) & 3),
        2 => (((insn >> 30) & 1) << 1) | ((insn >> 12) & 1),
        _ => (insn >> 30) & 1,
    };

    let total = (selem as u64) << scale;
    let mut addr = base;
    for xs in 0..selem {
        let tt = (rt + xs) % 32;
        if l == 1 {
            let v = match cpu.load(bus, addr, mem_size(scale)) {
                Ok(v) => v,
                Err(f) => return cpu.raise_fault(f, insn_addr),
            };
            if repl {
                let mut reg = 0u128;
                for e in 0..lanes(q, ebytes as u32) {
                    elem_set(&mut reg, e, ebytes as u32, v);
                }
                cpu.set_vreg(tt, reg);
            } else {
                let mut reg = cpu.vreg(tt);
                elem_set(&mut reg, index, ebytes as u32, v);
                cpu.set_vreg(tt, reg);
            }
        } else {
            let v = elem_get(cpu.vreg(tt), index, ebytes as u32);
            if let Err(f) = cpu.store(bus, addr, mem_size(scale), v) {
                return cpu.raise_fault(f, insn_addr);
            }
        }
        addr = addr.wrapping_add(ebytes);
    }
    writeback(cpu, p, rm, rn, base, total);
    StepResult::Continue
}

fn mem_size(size: u32) -> MemSize {
    match size {
        0 => MemSize::B1,
        1 => MemSize::B2,
        2 => MemSize::B4,
        _ => MemSize::B8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::MemSize as M;
    use crate::exec::tests::cpu_bus;

    /// `cpu_bus` with FP/SIMD access enabled (CPACR_EL1.FPEN = 0b11).
    fn cpu_bus_fp(prog: &[u32], mem: &[(u64, u64)]) -> (Cpu, crate::TestBus) {
        let (mut cpu, bus) = cpu_bus(prog, mem);
        cpu.sysregs
            .write(crate::sysreg::keys::CPACR_EL1, 0b11 << 20);
        (cpu, bus)
    }

    #[test]
    fn elem_access_roundtrip() {
        let mut v = 0u128;
        elem_set(&mut v, 0, 4, 0xDEAD_BEEF);
        elem_set(&mut v, 3, 4, 0x1234_5678);
        assert_eq!(elem_get(v, 0, 4), 0xDEAD_BEEF);
        assert_eq!(elem_get(v, 3, 4), 0x1234_5678);
        elem_set(&mut v, 1, 8, 0xAAAA_BBBB_CCCC_DDDD);
        assert_eq!(elem_get(v, 1, 8), 0xAAAA_BBBB_CCCC_DDDD);
    }

    #[test]
    fn st1_ld1_two_regs_contiguous() {
        // ST1 {V0.16B,V1.16B},[X1]  (op=1010: rpt=2 selem=1)
        // LD1 {V2.16B,V3.16B},[X1]
        let prog = [0x4C00A020u32, 0x4C40A022];
        let (mut cpu, mut bus) = cpu_bus_fp(&prog, &[]);
        cpu.set_vreg(0, 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210);
        cpu.set_vreg(1, 0xFFFF_FFFF_FFFF_FFFF_0000_0000_0000_0000);
        cpu.set_gpr(1, 0x2000);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue); // ST1
        // contiguous: V0 then V1
        assert_eq!(bus.read(0x2000, M::B8).unwrap(), 0xFEDC_BA98_7654_3210);
        assert_eq!(bus.read(0x2008, M::B8).unwrap(), 0x0123_4567_89AB_CDEF);
        assert_eq!(bus.read(0x2010, M::B8).unwrap(), 0x0000_0000_0000_0000);
        assert_eq!(bus.read(0x2018, M::B8).unwrap(), 0xFFFF_FFFF_FFFF_FFFF);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue); // LD1
        assert_eq!(cpu.vreg(2), 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210);
        assert_eq!(cpu.vreg(3), 0xFFFF_FFFF_FFFF_FFFF_0000_0000_0000_0000);
    }

    #[test]
    fn st4_ld4_interleaved() {
        // ST4 {V0.4S,V1.4S,V2.4S,V3.4S},[X1]  (LLVM st4.4s: op=0000, size=2)
        // LD4 {V4.4S..V7.4S},[X1]
        let prog = [0x4C000820u32, 0x4C400824];
        let (mut cpu, mut bus) = cpu_bus_fp(&prog, &[]);
        for i in 0..4u32 {
            let lo = 0x1000_0000u128 + i as u128;
            let hi = 0x2000_0000u128 + i as u128;
            cpu.set_vreg(i, (hi << 96) | (lo << 64) | (hi << 32) | lo);
        }
        cpu.set_gpr(1, 0x2000);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        // interleaved: e0 of V0..V3, then e1...
        assert_eq!(bus.read(0x2000, M::B4).unwrap(), 0x1000_0000); // V0.e0
        assert_eq!(bus.read(0x2004, M::B4).unwrap(), 0x1000_0001); // V1.e0
        assert_eq!(bus.read(0x2008, M::B4).unwrap(), 0x1000_0002);
        assert_eq!(bus.read(0x200C, M::B4).unwrap(), 0x1000_0003);
        assert_eq!(bus.read(0x2010, M::B4).unwrap(), 0x2000_0000); // V0.e1
        assert_eq!(cpu.step(&mut bus), StepResult::Continue); // LD4 into V4..V7
        assert_eq!(elem_get(cpu.vreg(4), 0, 4), 0x1000_0000);
        assert_eq!(elem_get(cpu.vreg(7), 0, 4), 0x1000_0003);
        assert_eq!(elem_get(cpu.vreg(4), 1, 4), 0x2000_0000);
    }

    #[test]
    fn post_index_register_and_immediate() {
        // LD1 {V0.16B},[X0],X1   (LLVM 0x4CC17000)
        // LD1 {V1.16B},[X0],#16  (LLVM 0x4CDF7000 | rt=1)
        let prog = [0x4CC17000u32, 0x4CDF7001];
        let (mut cpu, mut bus) = cpu_bus_fp(&prog, &[]);
        cpu.set_gpr(0, 0x2000);
        cpu.set_gpr(1, 0x30);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.gpr(0), 0x2030); // += X1
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.gpr(0), 0x2040); // += 16
    }

    #[test]
    fn single_element_store_load() {
        // ST1 {V0.B}[13],[X0]; LD1 {V1.B}[13],[X0]
        let prog = [0x4D001400u32, 0x4D401401];
        let (mut cpu, mut bus) = cpu_bus_fp(&prog, &[]);
        cpu.set_vreg(0, 0xABu128 << (13 * 8));
        cpu.set_gpr(0, 0x2000);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(bus.read(0x2000, M::B1).unwrap(), 0xAB);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(elem_get(cpu.vreg(1), 13, 1), 0xAB);
        // other elements untouched (zero)
        assert_eq!(cpu.vreg(1) & 0xFF, 0);
    }

    #[test]
    fn ld1r_ld2r_replicate() {
        // LD1R {V0.16B},[X0]        (LLVM 0x4D40C000)
        // LD2R {V2.16B,V3.16B},[X0] (LLVM 0x4D60C000 | rt=2)
        let prog = [0x4D40C000u32, 0x4D60C002];
        let (mut cpu, mut bus) = cpu_bus_fp(&prog, &[(0x2000, 0x0000_0000_0000_A5C3)]);
        cpu.set_gpr(0, 0x2000);
        let mut all_c3 = 0u128;
        let mut all_a5 = 0u128;
        for i in 0..16 {
            all_c3 |= 0xC3u128 << (i * 8);
            all_a5 |= 0xA5u128 << (i * 8);
        }
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), all_c3); // byte 0xC3 replicated
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(2), all_c3); // first byte
        assert_eq!(cpu.vreg(3), all_a5); // second byte
    }

    #[test]
    fn q0_load_clears_high() {
        // LD1 {V0.8B},[X0] (Q=0) — LLVM 0x0C407000 layout
        let prog = [0x0C407000u32];
        let (mut cpu, mut bus) = cpu_bus_fp(&prog, &[(0x2000, 0x0807_0605_0403_0201)]);
        cpu.set_vreg(0, 0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF);
        cpu.set_gpr(0, 0x2000);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x0807_0605_0403_0201);
    }

    #[test]
    fn single_post_index_immediate() {
        // LD1 {V0.S}[2],[X0],#4 — scale=2, selem=1, index=2 (bit30=1), p=1, rm=31
        let prog = [0x4DDF_8000u32];
        let (mut cpu, mut bus) = cpu_bus_fp(&prog, &[(0x2000, 0x1122_3344_5566_7788)]);
        cpu.set_gpr(0, 0x2000);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(elem_get(cpu.vreg(0), 2, 4), 0x5566_7788); // 4 bytes at [0x2000]
        assert_eq!(cpu.gpr(0), 0x2004); // post-index #4
    }

    #[test]
    fn ld4_multi_post_matches_llvm() {
        // LLVM: ld4 { v31.2s, v0.2s, v1.2s, v2.2s }, [sp], #32 = 0x0CDF0BFF
        let prog = [0x0CDF0BFFu32];
        let (mut cpu, mut bus) = cpu_bus_fp(&prog, &[]);
        cpu.set_gpr_sp(31, 0x2000);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.gpr_sp(31), 0x2020); // +32
    }
}

// ===========================================================================
// Advanced SIMD data processing (three-same, two-reg misc, modified immediate)
//
// Encoding space (QEMU `a64.decode` "Advanced SIMD ..." sections, cross-checked
// against LLVM MC): within group 0111 (vector) and group 1111 (scalar):
// * three-same:        bits 27:24 = 1110, bit 21 = 1, bit 10 = 1
// * two-reg misc:      bits 27:24 = 1110, bit 21 = 1, bit 10 = 0, Rm in {0,1}
// * modified immediate (vector only): bits 27:24 = 1111, bits 23:19 = 0,
//   bits 11:10 = 01
// The vector/scalar split is bit 28 (0 = vector, Q = bit 30; 1 = scalar).
// ===========================================================================

/// ===========================================================================
// Advanced SIMD data processing: three-same, two-reg misc, modified immediate.
//
// Within group 0111 (vector; Q = bit 30) and group 1111 with bit 30 set
// (scalar): three-same = bits 27:24 = 1110, bit 21 = 1, bit 10 = 1;
// two-reg misc = bits 27:24 = 1110, bit 21 = 1, bit 10 = 0, Rm in {0,1}.
// Key = (U = bit 29, k = bits 23:21, opcode = bits 15:11), tables transcribed
// from QEMU target/arm/tcg/a64.decode and verified against LLVM MC.
// ===========================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ts {
    // integer
    Add,
    Sub,
    Sqadd,
    Uqadd,
    Sqsub,
    Uqsub,
    Cmgt,
    Cmge,
    Cmhi,
    Cmhs,
    Cmtst,
    Cmeq,
    Shadd,
    Uhadd,
    Shsub,
    Uhsub,
    Srhadd,
    Urhadd,
    Smax,
    Smaxp,
    Smin,
    Sminp,
    Umax,
    Umaxp,
    Umin,
    Uminp,
    Sabd,
    Saba,
    Uabd,
    Uaba,
    Mul,
    Mla,
    Mls,
    Pmul,
    Sqdmulh,
    Sqrdmulh,
    Sqrdmlah,
    Sqrdmlsh,
    Sshl,
    Ushl,
    Srshl,
    Urshl,
    Sqshl,
    Uqshl,
    Sqrshl,
    Uqrshl,
    Addp,
    And,
    Bic,
    Orr,
    Orn,
    Eor,
    Bsl,
    Bit,
    Bif,
    // floating point (element type from k: k bit0 = 0 => H; else k bit1 = S/D)
    Fadd,
    Fsub,
    Fmul,
    Fmulx,
    Fmla,
    Fmls,
    Fcmeq,
    Fcmge,
    Fcmgt,
    Facge,
    Facgt,
    Fabd,
    Frecps,
    Frsqrts,
    Fmaxnm,
    Fminnm,
    Fmax,
    Fmin,
    Faddp,
    Fmaxp,
    Fminp,
    Fmaxnmp,
    Fminnmp,
}

/// (U, k = bits23:21, opcode = bits 15:11) -> three-same op.
/// Odd k: integer ops (op <= 10111) or FP S/D (op >= 11000). Even k 010/110:
/// FP half-precision forms. FP key = (U, family = bit 23, op & 7).
fn ts_lookup(u: u32, k: u32, op: u32) -> Option<Ts> {
    use Ts::*;
    if k & 1 == 0 {
        if k != 0b010 && k != 0b110 {
            return None;
        }
        if op >= 0b11000 {
            return None;
        }
    } else if op >= 0b11000 {
        // FP S/D forms share the table with H
    } else {
        return Some(match (u, op) {
            (0, 0b00000) => Shadd,
            (1, 0b00000) => Uhadd,
            (0, 0b00001) => Sqadd,
            (1, 0b00001) => Uqadd,
            (0, 0b00010) => Srhadd,
            (1, 0b00010) => Urhadd,
            (0, 0b00100) => Shsub,
            (1, 0b00100) => Uhsub,
            (0, 0b00101) => Sqsub,
            (1, 0b00101) => Uqsub,
            (0, 0b00110) => Cmgt,
            (1, 0b00110) => Cmhi,
            (0, 0b00111) => Cmge,
            (1, 0b00111) => Cmhs,
            (0, 0b01000) => Sshl,
            (1, 0b01000) => Ushl,
            (0, 0b01001) => Sqshl,
            (1, 0b01001) => Uqshl,
            (0, 0b01010) => Srshl,
            (1, 0b01010) => Urshl,
            (0, 0b01011) => Sqrshl,
            (1, 0b01011) => Uqrshl,
            (0, 0b01100) => Smax,
            (1, 0b01100) => Umax,
            (0, 0b01101) => Smin,
            (1, 0b01101) => Umin,
            (0, 0b01110) => Sabd,
            (1, 0b01110) => Uabd,
            (0, 0b01111) => Saba,
            (1, 0b01111) => Uaba,
            (0, 0b10000) => Add,
            (1, 0b10000) => Sub,
            (0, 0b10001) => Cmtst,
            (1, 0b10001) => Cmeq,
            (0, 0b10010) => Mla,
            (1, 0b10010) => Mls,
            (0, 0b10011) => Mul,
            (1, 0b10011) if k == 0b001 => Pmul,
            (0, 0b10100) => Smaxp,
            (1, 0b10100) => Umaxp,
            (0, 0b10101) => Sminp,
            (1, 0b10101) => Uminp,
            (0, 0b10110) => Sqdmulh,
            (1, 0b10110) => Sqrdmulh,
            (0, 0b10111) => Addp,
            // bitwise byte ops: k = sub-opcode (001/011/101/111), op = 00011
            (0, 0b00011) if k == 0b001 => And,
            (0, 0b00011) if k == 0b011 => Bic,
            (0, 0b00011) if k == 0b101 => Orr,
            (0, 0b00011) if k == 0b111 => Orn,
            (1, 0b00011) if k == 0b001 => Eor,
            (1, 0b00011) if k == 0b011 => Bsl,
            (1, 0b00011) if k == 0b101 => Bit,
            (1, 0b00011) if k == 0b111 => Bif,
            _ => return None,
        });
    }
    // FP three-same (H or S/D): family = bit 23 of k, sub = op & 7
    let fam = k & 0b100 != 0;
    Some(match (u, fam, op & 7) {
        (0, false, 0) => Fmaxnm,
        (0, true, 0) => Fminnm,
        (0, false, 1) => Fmla,
        (0, true, 1) => Fmls,
        (0, false, 2) => Fadd,
        (0, true, 2) => Fsub,
        (0, false, 3) => Fmulx,
        (0, false, 4) => Fcmeq,
        (0, false, 6) => Fmax,
        (0, true, 6) => Fmin,
        (0, false, 7) => Frecps,
        (0, true, 7) => Frsqrts,
        (1, false, 0) => Fmaxnmp,
        (1, true, 0) => Fminnmp,
        (1, false, 2) => Faddp,
        (1, true, 2) => Fabd,
        (1, false, 3) => Fmul,
        (1, false, 4) => Fcmge,
        (1, true, 4) => Fcmgt,
        (1, false, 5) => Facge,
        (1, true, 5) => Facgt,
        (1, false, 6) => Fmaxp,
        (1, true, 6) => Fminp,
        _ => return None,
    })
}

fn ts_is_fp(ts: Ts) -> bool {
    use Ts::*;
    matches!(
        ts,
        Fadd | Fsub | Fmul | Fmulx | Fmla | Fmls | Fcmeq | Fcmge | Fcmgt | Facge | Facgt | Fabd
            | Frecps | Frsqrts | Fmaxnm | Fminnm | Fmax | Fmin | Faddp | Fmaxp | Fminp | Fmaxnmp
            | Fminnmp
    )
}

/// two-reg misc: (U, k = bits23:21, Rm(5), opcode = bits 15:11).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tw {
    Rev64,
    Rev32,
    Rev16,
    Cnt,
    Not,
    Rbit,
    Cls,
    Clz,
    Sqabs,
    Sqneg,
    Abs,
    Neg,
    Cmgt0,
    Cmge0,
    Cmeq0,
    Cmle0,
    Cmlt0,
    Saddlp,
    Uaddlp,
    Sadalp,
    Uadalp,
    Suqadd,
    Usqadd,
    Xtn,
    Sqxtun,
    Sqxtn,
    Uqxtn,
    Shll,
    Fabs,
    Fneg,
    Fsqrt,
    Frintn,
    Frintp,
    Frintm,
    Frintz,
    Fcmgt0,
    Fcmge0,
    Fcmeq0,
    Fcmle0,
    Fcmlt0,
}

fn tw_lookup(u: u32, k: u32, rm: u32, op: u32) -> Option<Tw> {
    use Tw::*;
    // integer forms: k odd (bit 21 = 1)
    if k & 1 == 1 {
        match (u, rm, op) {
            (0, 0b00000, 0b00001) if k == 0b001 => return Some(Rev64),
            (1, 0b10000, 0b00010) if k == 0b001 => return Some(Rev32),
            (0, 0b00000, 0b00011) if k == 0b001 => return Some(Rev16),
            (0, 0b00000, 0b00101) => return Some(Saddlp),
            (1, 0b00000, 0b00101) => return Some(Uaddlp),
            (0, 0b00000, 0b00111) => return Some(Suqadd),
            (1, 0b00000, 0b00111) => return Some(Usqadd),
            (0, 0b00000, 0b01001) => return Some(Cls),
            (1, 0b00000, 0b01001) => return Some(Clz),
            (0, 0b00000, 0b01011) if k == 0b001 => return Some(Cnt),
            (1, 0b00000, 0b01011) if k == 0b001 => return Some(Not),
            (1, 0b00000, 0b01011) if k == 0b011 => return Some(Rbit),
            (0, 0b00000, 0b01101) => return Some(Sadalp),
            (1, 0b00000, 0b01101) => return Some(Uadalp),
            (0, 0b00000, 0b01111) => return Some(Sqabs),
            (1, 0b00000, 0b01111) => return Some(Sqneg),
            (0, 0b00000, 0b10001) => return Some(Cmgt0),
            (0, 0b00000, 0b10011) => return Some(Cmeq0),
            (0, 0b00000, 0b10101) => return Some(Cmlt0),
            (1, 0b00000, 0b10001) => return Some(Cmge0),
            (1, 0b00000, 0b10011) => return Some(Cmle0),
            (0, 0b00000, 0b10111) => return Some(Abs),
            (1, 0b00000, 0b10111) => return Some(Neg),
            (0, 0b00001, 0b00101) => return Some(Xtn),
            (1, 0b00001, 0b00101) => return Some(Sqxtun),
            (0, 0b00001, 0b01001) => return Some(Sqxtn),
            (1, 0b00001, 0b01001) => return Some(Uqxtn),
            (1, 0b00001, 0b00111) => return Some(Shll),
            _ => {}
        }
    }
    // FP forms: H (Rm = 11000/11001), S/D (Rm = 0/1). family = bit 23 of k.
    let fam = k & 0b100 != 0;
    match (u, rm, op) {
        (0, 0b00000, 0b11111) => Some(Fabs),
        (1, 0b00000, 0b11111) => Some(Fneg),
        (1, 0b00001, 0b11111) => Some(Fsqrt),
        (0, 0b11000, 0b11111) if k == 0b111 && u == 0 => Some(Fabs),
        (1, 0b11000, 0b11111) if k == 0b111 => Some(Fneg),
        (1, 0b11001, 0b11111) if k == 0b111 => Some(Fsqrt),
        (0, 0b11001, 0b10001) if !fam => Some(Frintn),
        (0, 0b11001, 0b10001) if fam => Some(Frintp),
        (0, 0b11001, 0b10011) if !fam => Some(Frintm),
        (0, 0b11001, 0b10011) if fam => Some(Frintz),
        (0, 0b00001, 0b10001) if !fam && k & 1 == 1 => Some(Frintn),
        (0, 0b00001, 0b10001) if fam && k & 1 == 1 => Some(Frintp),
        (0, 0b00001, 0b10011) if !fam && k & 1 == 1 => Some(Frintm),
        (0, 0b00001, 0b10011) if fam && k & 1 == 1 => Some(Frintz),
        // FP compare-with-zero: SD (Rm = 0) and H (Rm = 11000)
        (0, 0b00000, 0b11001) if k & 1 == 1 => Some(Fcmgt0),
        (1, 0b00000, 0b11001) if k & 1 == 1 => Some(Fcmge0),
        (0, 0b00000, 0b11011) if k & 1 == 1 => Some(Fcmeq0),
        (1, 0b00000, 0b11011) if k & 1 == 1 => Some(Fcmle0),
        (0, 0b00000, 0b11101) if k & 1 == 1 => Some(Fcmlt0),
        (0, 0b11000, 0b11001) if k == 0b111 => Some(Fcmgt0),
        (1, 0b11000, 0b11001) if k == 0b111 => Some(Fcmge0),
        (0, 0b11000, 0b11011) if k == 0b111 => Some(Fcmeq0),
        (1, 0b11000, 0b11011) if k == 0b111 => Some(Fcmle0),
        (0, 0b11000, 0b11101) if k == 0b111 => Some(Fcmlt0),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// lane helpers
// ---------------------------------------------------------------------------

fn sat_signed(v: i128, bits: u32) -> u64 {
    let max = (1i128 << (bits - 1)) - 1;
    let min = -(1i128 << (bits - 1));
    (v.clamp(min, max) as u64) & mask_for(bits)
}

fn sat_unsigned(v: i128, bits: u32) -> u64 {
    let max = (1i128 << bits) - 1;
    (v.clamp(0, max) as u64) & mask_for(bits)
}

fn mask_for(bits: u32) -> u64 {
    if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    }
}

fn sext(v: u64, bits: u32) -> i64 {
    let sh = 64 - bits;
    ((v << sh) as i64) >> sh
}

fn fp_to_f64(bits: u64, esz: u32) -> f64 {
    match esz {
        2 => crate::fp::f16_to_f32(bits as u16) as f64,
        4 => f32::from_bits(bits as u32) as f64,
        _ => f64::from_bits(bits),
    }
}

fn f64_to_fp(v: f64, esz: u32) -> u64 {
    match esz {
        2 => crate::fp::f32_to_f16(v as f32) as u64,
        4 => (v as f32).to_bits() as u64,
        _ => v.to_bits(),
    }
}

fn fp_mask(v: bool, esz: u32) -> u64 {
    if v {
        mask_for(esz * 8)
    } else {
        0
    }
}

fn lanes_of(q: bool, scalar: bool, esz: u32) -> u32 {
    if scalar {
        1
    } else if q {
        16 / esz
    } else {
        8 / esz
    }
}

// ---------------------------------------------------------------------------
// three-same execution
// ---------------------------------------------------------------------------

fn exec_ts(cpu: &mut Cpu, ts: Ts, size: u32, q: bool, scalar: bool, insn: u32) {
    use Ts::*;
    let rn = (insn >> 5) & 0x1f;
    let rm = (insn >> 16) & 0x1f;
    let rd = insn & 0x1f;
    let a = cpu.vreg(rn);
    let b = cpu.vreg(rm);
    let mut d = cpu.vreg(rd);

    if ts_is_fp(ts) {
        let k = (insn >> 21) & 0x7;
        let esz = if k & 1 == 0 {
            2
        } else if k & 2 == 0 {
            4
        } else {
            8
        };
        let n = lanes_of(q, scalar, esz);
        for i in 0..n {
            let x = fp_to_f64(elem_get(a, i, esz), esz);
            let y = fp_to_f64(elem_get(b, i, esz), esz);
            let cur = fp_to_f64(elem_get(d, i, esz), esz);
            let r = match ts {
                Fadd => x + y,
                Fsub => x - y,
                Fabd => (x - y).abs(),
                Fmul => x * y,
                Fmulx => {
                    if x == 0.0 || y == 0.0 {
                        0.0
                    } else {
                        x * y
                    }
                }
                Fmla => cur + x * y,
                Fmls => cur - x * y,
                Fcmeq | Fcmge | Fcmgt | Facge | Facgt => {
                    let (l, r) = match ts {
                        Facge | Facgt => (x.abs(), y.abs()),
                        _ => (x, y),
                    };
                    let v = match ts {
                        Fcmeq => l == r,
                        Fcmge | Facge => l >= r,
                        _ => l > r,
                    };
                    elem_set(&mut d, i, esz, fp_mask(v, esz));
                    continue;
                }
                Frecps => 2.0 - x * y,
                Frsqrts => 1.5 - 0.5 * x * y,
                Fmaxnm | Fminnm | Fmax | Fmin => {
                    let take_x = match ts {
                        Fmax => x >= y,
                        Fmin => x <= y,
                        Fmaxnm => x > y,
                        _ => x < y,
                    };
                    if x.is_nan() {
                        y
                    } else if y.is_nan() {
                        x
                    } else if take_x
                    {
                        x
                    } else {
                        y
                    }
                }
                Faddp | Fmaxp | Fminp | Fmaxnmp | Fminnmp => {
                    let (src, j) = if i < n / 2 {
                        (a, i * 2)
                    } else {
                        (b, (i - n / 2) * 2)
                    };
                    let x = fp_to_f64(elem_get(src, j, esz), esz);
                    let y = fp_to_f64(elem_get(src, j + 1, esz), esz);
                    match ts {
                        Faddp => x + y,
                        _ => {
                            let take_x = match ts {
                                Fmaxp | Fmaxnmp => x >= y,
                                _ => x <= y,
                            };
                            if x.is_nan() {
                                y
                            } else if y.is_nan() {
                                x
                            } else if take_x
                            {
                                x
                            } else {
                                y
                            }
                        }
                    }
                }
                _ => 0.0,
            };
            elem_set(&mut d, i, esz, f64_to_fp(r, esz));
        }
        if scalar {
            d &= mask_for(esz * 8) as u128;
        }
        cpu.set_vreg(rd, d);
        return;
    }

    // integer lanes; the bitwise family always operates on bytes
    let bitwise = matches!(ts, And | Bic | Orr | Orn | Eor | Bsl | Bit | Bif);
    let esz = if bitwise { 1 } else { 1u32 << size };
    let n = lanes_of(q, scalar, esz);
    let bits = esz * 8;
    for i in 0..n {
        let x = elem_get(a, i, esz);
        let y = elem_get(b, i, esz);
        let cur = elem_get(d, i, esz);
        let pair = |v: u128| {
            let j = if i < n / 2 { i * 2 } else { (i - n / 2) * 2 };
            (elem_get(v, j, esz), elem_get(v, j + 1, esz))
        };
        let r = match ts {
            Add => x.wrapping_add(y) & mask_for(bits),
            Addp => {
                let (px, py) = pair(if i < n / 2 { a } else { b });
                px.wrapping_add(py) & mask_for(bits)
            }
            Sub => x.wrapping_sub(y) & mask_for(bits),
            Sqadd => sat_signed(sext(x, bits) as i128 + sext(y, bits) as i128, bits),
            Uqadd => sat_unsigned(x as i128 + y as i128, bits),
            Sqsub => sat_signed(sext(x, bits) as i128 - sext(y, bits) as i128, bits),
            Uqsub => sat_unsigned(x as i128 - y as i128, bits),
            Cmgt => fp_mask(sext(x, bits) > sext(y, bits), esz),
            Cmge => fp_mask(sext(x, bits) >= sext(y, bits), esz),
            Cmhi => fp_mask(x > y, esz),
            Cmhs => fp_mask(x >= y, esz),
            Cmtst => fp_mask(x & y != 0, esz),
            Cmeq => fp_mask(x == y, esz),
            Shadd => (((sext(x, bits) + sext(y, bits)) >> 1) as u64) & mask_for(bits),
            Uhadd => ((x + y) >> 1) & mask_for(bits),
            Shsub => (((sext(x, bits) - sext(y, bits)) >> 1) as u64) & mask_for(bits),
            Uhsub => (x.wrapping_sub(y) >> 1) & mask_for(bits),
            Srhadd => (((sext(x, bits) + sext(y, bits) + 1) >> 1) as u64) & mask_for(bits),
            Urhadd => (((x as i128 + y as i128 + 1) >> 1) as u64) & mask_for(bits),
            Smax => {
                if sext(x, bits) >= sext(y, bits) {
                    x
                } else {
                    y
                }
            }
            Umax => {
                if x >= y {
                    x
                } else {
                    y
                }
            }
            Smin => {
                if sext(x, bits) <= sext(y, bits) {
                    x
                } else {
                    y
                }
            }
            Umin => {
                if x <= y {
                    x
                } else {
                    y
                }
            }
            Smaxp => {
                let (px, py) = pair(if i < n / 2 { a } else { b });
                if sext(px, bits) >= sext(py, bits) {
                    px
                } else {
                    py
                }
            }
            Umaxp => {
                let (px, py) = pair(if i < n / 2 { a } else { b });
                if px >= py {
                    px
                } else {
                    py
                }
            }
            Sminp => {
                let (px, py) = pair(if i < n / 2 { a } else { b });
                if sext(px, bits) <= sext(py, bits) {
                    px
                } else {
                    py
                }
            }
            Uminp => {
                let (px, py) = pair(if i < n / 2 { a } else { b });
                if px <= py {
                    px
                } else {
                    py
                }
            }
            Sabd => sext(x, bits).wrapping_sub(sext(y, bits)).unsigned_abs() & mask_for(bits),
            Uabd => x.abs_diff(y),
            Saba => cur.wrapping_add(sext(x, bits).wrapping_sub(sext(y, bits)).unsigned_abs())
                & mask_for(bits),
            Uaba => cur.wrapping_add(x.abs_diff(y)),
            Mul => x.wrapping_mul(y) & mask_for(bits),
            Pmul => {
                let mut p = 0u64;
                for k in 0..bits {
                    if y & (1 << k) != 0 {
                        p ^= x << k;
                    }
                }
                p & mask_for(bits)
            }
            Mla => cur.wrapping_add(x.wrapping_mul(y)) & mask_for(bits),
            Mls => cur.wrapping_sub(x.wrapping_mul(y)) & mask_for(bits),
            Sqdmulh => {
                let v = sext(x, bits) as i128 * sext(y, bits) as i128 * 2;
                sat_signed(v >> bits, bits)
            }
            Sqrdmulh => {
                let v = sext(x, bits) as i128 * sext(y, bits) as i128 * 2;
                sat_signed((v + (1i128 << (bits - 1))) >> bits, bits)
            }
            Sqrdmlah | Sqrdmlsh => {
                let p = sext(x, bits) as i128 * sext(y, bits) as i128 * 2;
                let p = sat_signed((p + (1i128 << (bits - 1))) >> bits, bits);
                if ts == Sqrdmlah {
                    sat_signed(sext(cur, bits) as i128 + sext(p, bits) as i128, bits)
                } else {
                    sat_signed(sext(cur, bits) as i128 - sext(p, bits) as i128, bits)
                }
            }
            Sshl | Ushl | Srshl | Urshl | Sqshl | Uqshl | Sqrshl | Uqrshl => {
                let s = sext(y, 8) as i32;
                if s >= 0 {
                    let sh = s as u32;
                    if sh >= 200 {
                        0
                    } else {
                        let v = (x as i128) << sh;
                        match ts {
                            Uqshl | Uqrshl => sat_unsigned(v, bits),
                            Sqshl | Sqrshl => sat_signed(v, bits),
                            _ => (v as u64) & mask_for(bits),
                        }
                    }
                } else {
                    let sh = ((-s) as u32).min(63);
                    match ts {
                        Sshl | Sqshl => ((sext(x, bits) >> sh) as u64) & mask_for(bits),
                        Ushl | Uqshl => x >> sh,
                        Srshl => {
                            (((sext(x, bits) as i128 + (1i128 << (sh - 1))) >> sh) as u64)
                                & mask_for(bits)
                        }
                        Sqrshl => {
                            sat_signed((sext(x, bits) as i128 + (1i128 << (sh - 1))) >> sh, bits)
                        }
                        Urshl => {
                            (((x as i128 + (1i128 << (sh - 1))) >> sh) as u64) & mask_for(bits)
                        }
                        _ => sat_unsigned((x as i128 + (1i128 << (sh - 1))) >> sh, bits),
                    }
                }
            }
            And => x & y,
            Bic => x & !y,
            Orr => x | y,
            Orn => x | !y,
            Eor => x ^ y,
            // QEMU tcg_gen_gvec_bitsel(d, a, b, c) = (a & b) | (~a & c)
            Bsl => (cur & x) | (!cur & y),
            Bit => (y & x) | (!y & cur),
            Bif => (y & cur) | (!y & x),
            _ => 0,
        };
        elem_set(&mut d, i, esz, r);
    }
    let d = if scalar {
        d & mask_for(esz * 8) as u128
    } else if q {
        d
    } else {
        d & 0xFFFF_FFFF_FFFF_FFFF
    };
    cpu.set_vreg(rd, d);
}

// ---------------------------------------------------------------------------
// two-reg misc execution
// ---------------------------------------------------------------------------

fn exec_tw(cpu: &mut Cpu, tw: Tw, size: u32, q: bool, scalar: bool, insn: u32) {
    use Tw::*;
    let rn = (insn >> 5) & 0x1f;
    let rd = insn & 0x1f;
    let a = cpu.vreg(rn);
    let mut d = cpu.vreg(rd);
    let k = (insn >> 21) & 0x7;

    if matches!(
        tw,
        Fabs | Fneg | Fsqrt | Frintn | Frintp | Frintm | Frintz | Fcmgt0 | Fcmge0 | Fcmeq0 | Fcmle0
            | Fcmlt0
    ) {
        let rm5 = (insn >> 16) & 0x1f;
        let esz = if rm5 == 0b11000 || rm5 == 0b11001 {
            2
        } else if k & 2 == 0 {
            4
        } else {
            8
        };
        let n = lanes_of(q, scalar, esz);
        for i in 0..n {
            let x = fp_to_f64(elem_get(a, i, esz), esz);
            if matches!(tw, Fcmgt0 | Fcmge0 | Fcmeq0 | Fcmle0 | Fcmlt0) {
                let v = match tw {
                    Fcmgt0 => x > 0.0,
                    Fcmge0 => x >= 0.0,
                    Fcmeq0 => x == 0.0,
                    Fcmle0 => x <= 0.0,
                    _ => x < 0.0,
                };
                elem_set(&mut d, i, esz, fp_mask(v, esz));
                continue;
            }
            let r = match tw {
                Fabs => x.abs(),
                Fneg => -x,
                Fsqrt => x.sqrt(),
                Frintn => (x * 2.0).round_ties_even() / 2.0,
                Frintp => x.ceil(),
                Frintm => x.floor(),
                Frintz => x.trunc(),
                _ => 0.0,
            };
            elem_set(&mut d, i, esz, f64_to_fp(r, esz));
        }
        if scalar {
            d &= mask_for(esz * 8) as u128;
        }
        cpu.set_vreg(rd, d);
        return;
    }

    let esz = 1u32 << size;
    let bits = esz * 8;
    let n = lanes_of(q, scalar, esz);
    match tw {
        Rev64 | Rev32 | Rev16 => {
            let w: u32 = match tw {
                Rev64 => 8,
                Rev32 => 4,
                _ => 2,
            };
            let mut res = 0u128;
            for chunk in (0..16).step_by(w as usize) {
                let mut part = 0u64;
                for b in 0..w {
                    part |= (((a >> (8 * (chunk as u32 + w - 1 - b))) & 0xff) as u64) << (8 * b);
                }
                res |= (part as u128) << (8 * chunk);
            }
            cpu.set_vreg(rd, if q { res } else { res & 0xFFFF_FFFF_FFFF_FFFF });
            return;
        }
        Cnt | Not | Rbit => {
            for i in 0..16u32 {
                let x = (a >> (8 * i)) & 0xff;
                let r = match tw {
                    Cnt => x.count_ones() as u128,
                    Not => !x & 0xff,
                    _ => (x.reverse_bits() >> 56) as u128,
                };
                elem_set(&mut d, i, 1, r as u64);
            }
        }
        Cls | Clz => {
            for i in 0..n {
                let x = elem_get(a, i, esz);
                let r = match tw {
                    Clz => (x.leading_zeros() - (64 - bits)) as u64,
                    _ => {
                        let s = sext(x, bits);
                        let lz = (if s < 0 { !x } else { x }).leading_zeros() - (64 - bits);
                        (lz as u64).saturating_sub(1)
                    }
                };
                elem_set(&mut d, i, esz, r & mask_for(bits));
            }
        }
        Sqabs | Abs | Sqneg | Neg => {
            for i in 0..n {
                let x = elem_get(a, i, esz);
                let s = sext(x, bits);
                let r = match tw {
                    Abs => s.unsigned_abs() & mask_for(bits),
                    Neg => (s.wrapping_neg() as u64) & mask_for(bits),
                    Sqabs => sat_signed(s.unsigned_abs() as i128, bits),
                    _ => sat_signed(-(s as i128), bits),
                };
                elem_set(&mut d, i, esz, r);
            }
        }
        Cmgt0 | Cmge0 | Cmeq0 | Cmle0 | Cmlt0 => {
            for i in 0..n {
                let s = sext(elem_get(a, i, esz), bits);
                let r = match tw {
                    Cmgt0 => s > 0,
                    Cmge0 => s >= 0,
                    Cmeq0 => s == 0,
                    Cmle0 => s <= 0,
                    _ => s < 0,
                };
                elem_set(&mut d, i, esz, fp_mask(r, esz));
            }
        }
        Saddlp | Uaddlp | Sadalp | Uadalp => {
            let wide = esz * 2;
            let signed = matches!(tw, Saddlp | Sadalp);
            for i in 0..n / 2 {
                let x = elem_get(a, 2 * i, esz);
                let y = elem_get(a, 2 * i + 1, esz);
                let s = if signed {
                    sext(x, bits) as i128 + sext(y, bits) as i128
                } else {
                    x as i128 + y as i128
                };
                let base = if matches!(tw, Sadalp | Uadalp) {
                    sext(elem_get(d, i, wide), wide * 8) as i128
                } else {
                    0
                };
                let v = if signed {
                    sat_signed(base + s, wide * 8)
                } else {
                    ((base + s) as u64) & mask_for(wide * 8)
                };
                elem_set(&mut d, i, wide, v);
            }
        }
        Suqadd | Usqadd => {
            for i in 0..n {
                let x = elem_get(a, i, esz);
                let cur = elem_get(d, i, esz);
                let r = if matches!(tw, Suqadd) {
                    sat_signed(sext(cur, bits) as i128 + x as i128, bits)
                } else {
                    sat_unsigned(sext(x, bits) as i128 + cur as i128, bits)
                };
                elem_set(&mut d, i, esz, r);
            }
        }
        Xtn | Sqxtun | Sqxtn | Uqxtn => {
            // source is always 128 bits: 8/esz elements of 2*esz bytes
            let wide = esz * 2;
            let wbits = wide * 8;
            let m = if scalar { 1 } else { 8 / esz };
            let base = if scalar || !q { 0 } else { m };
            for i in 0..m {
                let x = elem_get(a, i, wide);
                let r = match tw {
                    Xtn => x & mask_for(bits),
                    Sqxtun => sat_unsigned(sext(x, wbits) as i128, bits),
                    Sqxtn => sat_signed(sext(x, wbits) as i128, bits),
                    _ => sat_unsigned(x as i128, bits),
                };
                // .2 forms (Q=1) write the high half, keeping the low half
                elem_set(&mut d, base + i, esz, r);
            }
        }
        Shll => {
            let wide = esz * 2;
            let src = if q { a >> 64 } else { a };
            let mut out = 0u128;
            for i in 0..(8 / esz) {
                let x = elem_get(src, i, esz);
                out |= ((x << bits) as u128) << (i * wide * 8);
            }
            cpu.set_vreg(rd, out);
            return;
        }
        _ => {}
    }
    let d = if scalar {
        d & mask_for(esz * 8) as u128
    } else if q {
        d
    } else {
        d & 0xFFFF_FFFF_FFFF_FFFF
    };
    cpu.set_vreg(rd, d);
}

// ---------------------------------------------------------------------------
// modified immediate (AdvSIMDExpandImm), ported from QEMU asimd_imm_const
// ---------------------------------------------------------------------------

fn asimd_imm_const(imm: u32, cmode: u32, op: u32) -> u64 {
    let imm = imm & 0xff;
    let imm32 = match cmode {
        0 | 1 => imm,
        2 | 3 => imm << 8,
        4 | 5 => imm << 16,
        6 | 7 => imm << 24,
        8 | 9 => imm | (imm << 16),
        10 | 11 => (imm << 8) | (imm << 24),
        12 => (imm << 8) | 0xff,
        13 => (imm << 16) | 0xffff,
        14 => {
            if op == 1 {
                let mut imm64 = 0u64;
                for n in 0..8 {
                    if imm & (1 << n) != 0 {
                        imm64 |= 0xffu64 << (n * 8);
                    }
                }
                return imm64;
            }
            imm | (imm << 8) | (imm << 16) | (imm << 24)
        }
        _ => {
            // cmode == 15
            if op == 1 {
                let mut imm64 = ((imm & 0x3f) as u64) << 48;
                if imm & 0x80 != 0 {
                    imm64 |= 0x8000_0000_0000_0000;
                }
                if imm & 0x40 != 0 {
                    imm64 |= 0x3fc0_0000_0000_0000;
                } else {
                    imm64 |= 0x4000_0000_0000_0000;
                }
                return imm64;
            }
            ((imm & 0x80) << 24) | ((imm & 0x3f) << 19) | if imm & 0x40 != 0 {
                0x1f << 25
            } else {
                1 << 30
            }
        }
    };
    let imm32 = if op == 1 { !imm32 } else { imm32 };
    ((imm32 as u64) << 32) | (imm32 as u64)
}

/// VFPExpandImm for 32-bit FP constants (QEMU vfp_expand_imm, MO_32).
fn vfp_expand_32(imm8: u32) -> u32 {
    let h = (if imm8 & 0x80 != 0 { 0x8000u32 } else { 0 })
        | (if imm8 & 0x40 != 0 { 0x3e00 } else { 0x4000 })
        | ((imm8 & 0x3f) << 3);
    h << 16
}

fn exec_vimm(cpu: &mut Cpu, insn: u32) {
    let q = (insn >> 30) & 1 == 1;
    let op = (insn >> 29) & 1;
    let abc = (insn >> 16) & 0x7;
    let cmode = (insn >> 12) & 0xf;
    let defgh = (insn >> 5) & 0x1f;
    let rd = insn & 0x1f;
    let imm8 = (abc << 5) | defgh;
    if cmode == 0b0111 && op == 1 {
        // FMOV (vector single-precision immediate)
        let v = vfp_expand_32(imm8) as u128;
        let r = v | (v << 32) | (v << 64) | (v << 96);
        cpu.set_vreg(rd, if q { r } else { r & 0xFFFF_FFFF_FFFF_FFFF });
        return;
    }
    let imm = asimd_imm_const(imm8, cmode, op);
    let imm64 = imm;
    let full: u128 = (imm64 as u128) | ((imm64 as u128) << 64);
    let r: u128 = if cmode & 1 == 1 && cmode < 12 {
        let d = cpu.vreg(rd);
        // asimd_imm_const already inverts imm for op=1 (BIC), so AND it directly
        if op == 1 {
            d & full
        } else {
            d | full
        }
    } else if q {
        full
    } else {
        imm64 as u128
    };
    cpu.set_vreg(rd, if q { r } else { r & 0xFFFF_FFFF_FFFF_FFFF });
}

// ---------------------------------------------------------------------------
// copy / duplicate / insert / move class (bit 21 = 0, bit 10 = 1)
// ---------------------------------------------------------------------------

fn elem_idx(imm5: u32) -> (u32, u32) {
    let size = imm5.trailing_zeros().min(3);
    let index = imm5 >> (size + 1);
    (size, index)
}

fn exec_copy(cpu: &mut Cpu, insn: u32, insn_addr: u64, scalar: bool) -> StepResult {
    let q = (insn >> 30) & 1 == 1;
    let k = (insn >> 21) & 0x7;
    let op = (insn >> 11) & 0x1f;
    let rn = (insn >> 5) & 0x1f;
    let rd = insn & 0x1f;
    let imm5 = (insn >> 16) & 0x1f;

    if k == 0b000 {
        match op {
            0b00000 => {
                // DUP (element)
                let (size, index) = elem_idx(imm5);
                let esz = 1u32 << size;
                let n = lanes_of(q, scalar, esz);
                if index >= n {
                    return unk(insn, insn_addr);
                }
                let v = elem_get(cpu.vreg(rn), index, esz);
                if scalar {
                    cpu.set_vreg(rd, v as u128);
                } else {
                    let mut out = 0u128;
                    for i in 0..n {
                        out |= (v as u128) << (8 * i * esz);
                    }
                    cpu.set_vreg(rd, if q { out } else { out & 0xFFFF_FFFF_FFFF_FFFF });
                }
                StepResult::Continue
            }
            0b00001 => {
                // DUP (general): GPR -> all lanes
                if imm5 == 0 {
                    return unk(insn, insn_addr);
                }
                let size = 31 - imm5.leading_zeros();
                let esz = 1u32 << size;
                let x = if imm5 & 1 == 1 || size == 3 {
                    cpu.gpr_sp(rn)
                } else {
                    cpu.gpr_sp(rn) as u32 as u64
                };
                let v = x & mask_for(esz * 8);
                let n = lanes_of(q, false, esz);
                let mut out = 0u128;
                for i in 0..n {
                    out |= (v as u128) << (8 * i * esz);
                }
                cpu.set_vreg(rd, if q { out } else { out & 0xFFFF_FFFF_FFFF_FFFF });
                StepResult::Continue
            }
            0b00011 => {
                // INS (general): GPR -> element
                let (size, index) = elem_idx(imm5);
                let esz = 1u32 << size;
                let x = cpu.gpr_sp(rn) & mask_for(esz * 8);
                let d = cpu.vreg(rd);
                let sh = 8 * index * esz;
                cpu.set_vreg(rd, (d & !((mask_for(esz * 8) as u128) << sh)) | ((x as u128) << sh));
                StepResult::Continue
            }
            0b00101 | 0b00111 => {
                // SMOV / UMOV (element -> GPR)
                let (size, index) = elem_idx(imm5);
                let esz = 1u32 << size;
                let v = elem_get(cpu.vreg(rn), index, esz);
                if op == 0b00101 {
                    if esz == 8 {
                        cpu.set_gpr(rd, v);
                    } else {
                        cpu.set_gpr(rd, sext(v, esz * 8) as u64);
                    }
                } else {
                    cpu.set_gpr(rd, v);
                }
                StepResult::Continue
            }
            _ => unk(insn, insn_addr),
        }
    } else if k == 0b100 && op == 0b00001 {
        // INS (element): dest index in imm5, source index in imm4 (bits 18:16 + ...)
        let (size, d_idx) = elem_idx(imm5);
        let esz = 1u32 << size;
        let imm4 = (insn >> 16) & 0xf;
        let s_idx = imm4 >> (size + 1);
        let v = elem_get(cpu.vreg(rn), s_idx, esz);
        let d = cpu.vreg(rd);
        let sh = 8 * d_idx * esz;
        cpu.set_vreg(rd, (d & !((mask_for(esz * 8) as u128) << sh)) | ((v as u128) << sh));
        StepResult::Continue
    } else {
        unk(insn, insn_addr)
    }
}

fn unk(insn: u32, insn_addr: u64) -> StepResult {
    StepResult::Exception(crate::Exception {
        class: crate::ec::UNKNOWN,
        iss: insn & 0x01ff_ffff,
        elr: insn_addr,
        target_el: 1,
    })
}

// ---------------------------------------------------------------------------
// dispatcher (group 0111 vector / group 1111 scalar SIMD)
// ---------------------------------------------------------------------------

/// Scalar pairwise: FADDP/ADDP/FMAXP/FMINP/FMAXNMP/FMINNMP (two-element forms).
fn exec_pair_scalar(cpu: &mut Cpu, ts: Ts, esz: u32, insn: u32) {
    let rn = (insn >> 5) & 0x1f;
    let rd = insn & 0x1f;
    let a = cpu.vreg(rn);
    let x = elem_get(a, 0, esz);
    let y = elem_get(a, 1, esz);
    let r = if ts == Ts::Addp {
        x.wrapping_add(y) & mask_for(esz * 8)
    } else {
        let fx = fp_to_f64(x, esz);
        let fy = fp_to_f64(y, esz);
        let v = match ts {
            Ts::Faddp => fx + fy,
            _ => {
                let take_x = match ts {
                    Ts::Fmaxp | Ts::Fmaxnmp => fx >= fy,
                    _ => fx <= fy,
                };
                if fx.is_nan() {
                    fy
                } else if fy.is_nan() {
                    fx
                } else if take_x
                {
                    fx
                } else {
                    fy
                }
            }
        };
        f64_to_fp(v, esz)
    };
    cpu.set_vreg(rd, r as u128);
}

// ===== Phase B: shift by immediate =====

fn exec_shift_imm(cpu: &mut Cpu, insn: u32, scalar: bool, insn_addr: u64) -> StepResult {
    let u = (insn >> 29) & 1;
    let q = (insn >> 30) & 1 == 1;
    let op5 = (insn >> 11) & 0x1f;
    let imm7 = (insn >> 16) & 0x7f;
    let rn = (insn >> 5) & 0x1f;
    let rd = insn & 0x1f;

    if imm7 < 8 {
        return unk(insn, insn_addr); // immh == 0: unallocated
    }
    let esz = imm7.ilog2() - 3;
    let narrow = matches!(op5, 0b10000 | 0b10001 | 0b10010 | 0b10011);
    let wide = op5 == 0b10100;
    // wide/narrow have B/H/S destinations only; scalar plain shifts are D-only
    // (scalar SQSHL/UQSHL/SQSHLU take B/H/S/D).
    if (narrow || wide) && esz == 3 {
        return unk(insn, insn_addr);
    }
    if scalar && !narrow && esz != 3 && op5 != 0b01110 && op5 != 0b01100 {
        return unk(insn, insn_addr);
    }
    // SRI (01000) and SQSHLU (01100) exist only for U = 1
    if (op5 == 0b01000 || op5 == 0b01100) && u == 0 {
        return unk(insn, insn_addr);
    }

    let rsh = (16u32 << esz) - imm7;
    let lsh = imm7 - (8u32 << esz);

    if narrow {
        // Dest elements are `esz` wide (8 << esz bits), source elements are
        // twice that; 8 >> esz source elements cover the full 128-bit source.
        // Q=1 writes the HIGH half and preserves the low (SHRN2 semantics).
        let src_e = 1u32 << (esz + 1);
        let dst_e = 1u32 << esz;
        let count = 8 >> esz;
        let m = if scalar { 1 } else { count };
        let base = if scalar || !q { 0 } else { count };
        // Signed sources: SQSHRUN/SQRSHRUN (u=1, 1000x), SQSHRN/SQRSHRN (u=0, 1001x).
        let fam = op5 >> 1;
        let signed_src = (fam == 0b1000 && u == 1) || (fam == 0b1001 && u == 0);
        let rounding = op5 & 1 == 1;
        let sat_s = fam == 0b1001 && u == 0;
        let sat_u = u == 1 && (fam == 0b1000 || fam == 0b1001);
        let mut d = cpu.vreg(rd);
        let a = cpu.vreg(rn);
        for i in 0..m {
            let x = elem_get(a, i, src_e);
            let mut v = if signed_src {
                sext(x, 16 << esz) as i128
            } else {
                x as i128
            };
            if rounding {
                v += 1i128 << (rsh - 1);
            }
            let shifted = v >> rsh;
            let r = if sat_s {
                sat_signed(shifted, 8 << esz)
            } else if sat_u {
                sat_unsigned(shifted, 8 << esz)
            } else {
                shifted as u64 & mask_for(8 << esz)
            };
            elem_set(&mut d, base + i, dst_e, r);
        }
        if scalar {
            cpu.set_vreg(rd, d & mask_for(8 << esz) as u128);
        } else if q {
            cpu.set_vreg(rd, d);
        } else {
            cpu.set_vreg(rd, d & u64::MAX as u128);
        }
        return StepResult::Continue;
    }

    if wide {
        // SSHLL/USHLL: source is the low (Q=0) or high (Q=1) 64-bit half;
        // destination elements are twice as wide and fill the register.
        let src_e = 1u32 << esz;
        let dst_e = 1u32 << (esz + 1);
        let count = 8 >> esz;
        let a = cpu.vreg(rn);
        let src = if q { (a >> 64) as u64 } else { a as u64 };
        let mut out: u128 = 0;
        for i in 0..count {
            let x = elem_get(src as u128, i, src_e);
            let v = if u == 0 {
                sext(x, 8 << esz) as i128
            } else {
                x as i128
            };
            elem_set(&mut out, i, dst_e, ((v << lsh) as u64) & mask_for(16 << esz));
        }
        cpu.set_vreg(rd, out);
        return StepResult::Continue;
    }

    // Plain per-element ops (SSHR/USHR/.../SHL/SLI/SQSHL family).
    let e = 1u32 << esz;
    let bits = 8 << esz;
    let n = if scalar {
        1
    } else if q {
        16 >> esz
    } else {
        8 >> esz
    };
    let mut d = cpu.vreg(rd);
    let a = cpu.vreg(rn);
    for i in 0..n {
        let x = elem_get(a, i, e);
        let sx = sext(x, bits) as i128;
        let r = match op5 {
            0b00000 => {
                if u == 0 {
                    (sx >> rsh) as u64 & mask_for(bits)
                } else {
                    ((x as u128) >> rsh) as u64
                }
            }
            0b00010 => {
                let sh = if u == 0 {
                    (sx >> rsh) as u64 & mask_for(bits)
                } else {
                    ((x as u128) >> rsh) as u64
                };
                elem_get(d, i, e).wrapping_add(sh) & mask_for(bits)
            }
            0b00100 => {
                let v = if u == 0 { sx } else { x as i128 };
                ((v + (1i128 << (rsh - 1))) >> rsh) as u64 & mask_for(bits)
            }
            0b00110 => {
                let v = if u == 0 { sx } else { x as i128 };
                let sh = ((v + (1i128 << (rsh - 1))) >> rsh) as u64 & mask_for(bits);
                elem_get(d, i, e).wrapping_add(sh) & mask_for(bits)
            }
            0b01000 => {
                // SRI: keep the top rsh bits, insert the shifted value below
                let fld = bits - rsh;
                (elem_get(d, i, e) & (u64::MAX << fld)) | (((x as u128) >> rsh) as u64)
            }
            0b01010 if u == 0 => (x << lsh) & mask_for(bits),
            0b01010 => {
                // SLI: keep the low lsh bits, insert x's low (bits-lsh) at lsh
                (elem_get(d, i, e) & mask_for(lsh)) | ((x << lsh) & mask_for(bits))
            }
            0b01100 => sat_unsigned(sx << lsh, bits),
            0b01110 if u == 0 => sat_signed(sx << lsh, bits),
            0b01110 => sat_unsigned((x as i128) << lsh, bits),
            _ => return unk(insn, insn_addr),
        };
        elem_set(&mut d, i, e, r);
    }
    if scalar {
        cpu.set_vreg(rd, d & mask_for(bits) as u128);
    } else if q {
        cpu.set_vreg(rd, d);
    } else {
        cpu.set_vreg(rd, d & u64::MAX as u128);
    }
    StepResult::Continue
}

// ===== Phase B: across-lanes =====

fn exec_across(cpu: &mut Cpu, insn: u32, insn_addr: u64) -> StepResult {
    let u = (insn >> 29) & 1;
    let q = (insn >> 30) & 1 == 1;
    let size = (insn >> 22) & 0x3;
    let op = (insn >> 12) & 0x1f;
    let rn = (insn >> 5) & 0x1f;
    let rd = insn & 0x1f;
    let a = cpu.vreg(rn);

    // FP across: op 01100 = FMAXNMV/FMINNMV, 01111 = FMAXV/FMINV;
    // size 00 = max family, 10 = min family; U=0 -> H (4H/8H), U=1 -> S (4S).
    if op == 0b01100 || op == 0b01111 {
        if size == 0b01 || size == 0b11 || (u == 1 && !q) {
            return unk(insn, insn_addr);
        }
        let esz = if u == 0 { 2 } else { 4 };
        let n = if q { 16 / esz } else { 8 / esz };
        let min = size == 0b10;
        let mut acc = fp_to_f64(elem_get(a, 0, esz), esz);
        for i in 1..n {
            let x = fp_to_f64(elem_get(a, i, esz), esz);
            let pick_x = if x.is_nan() {
                false
            } else if acc.is_nan() {
                true
            } else if min {
                x < acc
            } else {
                x > acc
            };
            if pick_x {
                acc = x;
            }
        }
        cpu.set_vreg(rd, f64_to_fp(acc, esz) as u128);
        return StepResult::Continue;
    }

    if size == 3 {
        return unk(insn, insn_addr);
    }
    let esz = 1u32 << size;
    let bits = 8 << size;
    let n = if q { 16 / esz } else { 8 / esz };
    match (op, u) {
        // ADDV: wrapping sum truncated to the element size
        (0b11011, 0) => {
            let mut sum: u64 = 0;
            for i in 0..n {
                sum = sum.wrapping_add(elem_get(a, i, esz));
            }
            cpu.set_vreg(rd, (sum & mask_for(bits)) as u128);
        }
        // SADDLV (U=0) / UADDLV (U=1): sum to twice the element size
        (0b00011, u) => {
            let mut sum: i128 = 0;
            for i in 0..n {
                let x = elem_get(a, i, esz);
                sum += if u == 0 { sext(x, bits) as i128 } else { x as i128 };
            }
            cpu.set_vreg(rd, ((sum as u64) & mask_for(bits * 2)) as u128);
        }
        // SMAXV / UMAXV
        (0b01010, u) => {
            let mut acc = elem_get(a, 0, esz);
            for i in 1..n {
                let x = elem_get(a, i, esz);
                let gt = if u == 0 {
                    sext(x, bits) > sext(acc, bits)
                } else {
                    x > acc
                };
                if gt {
                    acc = x;
                }
            }
            cpu.set_vreg(rd, acc as u128);
        }
        // SMINV / UMINV
        (0b11010, u) => {
            let mut acc = elem_get(a, 0, esz);
            for i in 1..n {
                let x = elem_get(a, i, esz);
                let lt = if u == 0 {
                    sext(x, bits) < sext(acc, bits)
                } else {
                    x < acc
                };
                if lt {
                    acc = x;
                }
            }
            cpu.set_vreg(rd, acc as u128);
        }
        _ => return unk(insn, insn_addr),
    }
    StepResult::Continue
}

// ===== Phase B: three different (long / wide / narrow / PMULL) =====

fn exec_three_diff(cpu: &mut Cpu, insn: u32, scalar: bool, insn_addr: u64) -> StepResult {
    let u = (insn >> 29) & 1;
    let q = (insn >> 30) & 1 == 1;
    let size = (insn >> 22) & 3;
    let rm = (insn >> 16) & 0x1f;
    let op5 = (insn >> 11) & 0x1f;
    let rn = (insn >> 5) & 0x1f;
    let rd = insn & 0x1f;

    // scalar x scalar is only SQDMULL/SQDMLAL/SQDMLSL (index 0), H or S source
    if scalar && !matches!(op5, 0b11010 | 0b10010 | 0b10110) {
        return unk(insn, insn_addr);
    }
    if scalar && !(size == 0b01 || size == 0b10) {
        return unk(insn, insn_addr);
    }
    let pmull = op5 == 0b11100;
    if size == 0b11 && !pmull {
        return unk(insn, insn_addr);
    }
    if pmull && size != 0b00 && size != 0b11 {
        return unk(insn, insn_addr);
    }

    let src_e = 1u32 << size; // source element bytes (long/wide)
    let dst_e = 2u32 << size; // dest element bytes (= source of narrow ops)
    let a = cpu.vreg(rn);
    let b = cpu.vreg(rm);

    if matches!(op5, 0b01000 | 0b01100) {
        // ADDHN/RADDHN/SUBHN/RSUBHN: size is the DEST element size;
        // sources are full-width 2x elements; Q=1 writes the high half.
        let count = 8 >> size;
        let s_bits = dst_e * 8;
        let base = if q { count } else { 0 };
        let mut out = if q { cpu.vreg(rd) } else { 0 };
        for i in 0..count {
            let x = elem_get(a, i, dst_e);
            let y = elem_get(b, i, dst_e);
            let sx = sext(x, s_bits) as i128;
            let sy = sext(y, s_bits) as i128;
            let mut v = if op5 == 0b01000 { sx + sy } else { sx - sy };
            if u == 1 {
                v += 1i128 << ((s_bits / 2) - 1); // RADDHN/RSUBHN round
            }
            let hi = ((v >> (s_bits / 2)) as u64) & mask_for(8 << size);
            elem_set(&mut out, base + i, 1 << size, hi);
        }
        cpu.set_vreg(rd, out);
        return StepResult::Continue;
    }

    if pmull {
        // polynomial multiply: size 00 = 8B->8H, size 11 = 1D->1Q
        let count = if size == 0b11 { 1 } else { 8 };
        let s_e = if size == 0b11 { 8 } else { 1 };
        let base = if q { count } else { 0 };
        let mut out: u128 = 0;
        for i in 0..count {
            let mut x = elem_get(a, base + i, s_e);
            let mut y = elem_get(b, base + i, s_e);
            let mut acc: u128 = 0;
            let mut k = 0;
            while y != 0 {
                if y & 1 != 0 {
                    acc ^= (x as u128) << k;
                }
                y >>= 1;
                k += 1;
            }
            if size == 0b11 {
                out = acc;
            } else {
                elem_set(&mut out, i, 2, acc as u64);
            }
        }
        cpu.set_vreg(rd, out);
        return StepResult::Continue;
    }

    // long / wide / long-mul: count source elements per half
    let count = if scalar { 1 } else { 8 >> size };
    let base = if scalar || !q { 0 } else { count };
    let wide = matches!(op5, 0b00010 | 0b00110);

    let mut d = cpu.vreg(rd);
    for i in 0..count {
        let (x, y): (u64, u64) = if wide {
            // Vn already dest-width (full register), Vm is the narrow half
            (elem_get(a, i, dst_e), elem_get(b, base + i, src_e))
        } else {
            (elem_get(a, base + i, src_e), elem_get(b, base + i, src_e))
        };
        let bits = dst_e * 8;
        let s_bits = src_e * 8;
        // wide ops: Vn is already dest-width; Vm is the narrow source
        let x_bits = if wide { bits } else { s_bits };
        let (sx, sy) = (sext(x, x_bits) as i128, sext(y, s_bits) as i128);
        let (ux, uy) = (x as i128, y as i128);

        let r = match (op5, u) {
            (0b00000, _) => {
                let (vx, vy) = if u == 0 { (sx, sy) } else { (ux, uy) };
                ((vx + vy) as u64) & mask_for(bits)
            }
            (0b00100, _) => {
                let (vx, vy) = if u == 0 { (sx, sy) } else { (ux, uy) };
                ((vx - vy) as u64) & mask_for(bits)
            }
            (0b00010, _) => {
                let (vx, vy) = if u == 0 { (sx, sy) } else { (ux, uy) };
                ((vx + vy) as u64) & mask_for(bits)
            }
            (0b00110, _) => {
                let (vx, vy) = if u == 0 { (sx, sy) } else { (ux, uy) };
                ((vx - vy) as u64) & mask_for(bits)
            }
            (0b01110, _) => {
                let (vx, vy) = if u == 0 { (sx, sy) } else { (ux, uy) };
                ((vx - vy).unsigned_abs() as u64) & mask_for(bits)
            }
            (0b01010, _) => {
                let (vx, vy) = if u == 0 { (sx, sy) } else { (ux, uy) };
                elem_get(d, i, dst_e).wrapping_add((vx - vy).unsigned_abs() as u64)
                    & mask_for(bits)
            }
            (0b10000, _) => {
                let (vx, vy) = if u == 0 { (sx, sy) } else { (ux, uy) };
                elem_get(d, i, dst_e).wrapping_add((vx * vy) as u64) & mask_for(bits)
            }
            (0b10100, _) => {
                let (vx, vy) = if u == 0 { (sx, sy) } else { (ux, uy) };
                elem_get(d, i, dst_e).wrapping_sub((vx * vy) as u64) & mask_for(bits)
            }
            (0b11010, 0) | (0b10010, 0) | (0b10110, 0) => {
                // SQDMULL / SQDMLAL / SQDMLSL (signed doubling, saturating)
                let prod = 2i128 * sx * sy;
                let acc = match op5 {
                    0b10010 => elem_get(d, i, dst_e) as i64 as i128,
                    0b10110 => -(elem_get(d, i, dst_e) as i64 as i128),
                    _ => 0,
                };
                sat_signed(prod + acc, bits)
            }
            _ => return unk(insn, insn_addr),
        };
        elem_set(&mut d, i, dst_e, r);
    }
    if scalar {
        cpu.set_vreg(rd, d & mask_for(dst_e * 8) as u128);
    } else {
        cpu.set_vreg(rd, d);
    }
    StepResult::Continue
}

// ===== Phase B: by-indexed-element (vector + scalar) =====

fn exec_indexed(cpu: &mut Cpu, insn: u32, scalar: bool, insn_addr: u64) -> StepResult {
    let u = (insn >> 29) & 1;
    let q = (insn >> 30) & 1 == 1;
    let size = (insn >> 22) & 3;
    let l = (insn >> 21) & 1;
    let m = (insn >> 20) & 1;
    // H forms: Rm is 4 bits (19:16), bit 20 is the middle index bit M
    let rm = if size == 0b00 || size == 0b01 {
        (insn >> 16) & 0xf
    } else {
        (insn >> 16) & 0x1f
    };
    let op4 = (insn >> 12) & 0xf;
    let h = (insn >> 11) & 1;
    let rn = (insn >> 5) & 0x1f;
    let rd = insn & 0x1f;

    // element size + index: H uses L(bit21):M(bit20):H(bit11), S uses L:H, D uses H
    let (esz, idx) = match size {
        0b00 | 0b01 => (2u32, (l << 2) | (m << 1) | h),
        0b10 => (4u32, (l << 1) | h),
        0b11 => {
            if l == 1 {
                return unk(insn, insn_addr);
            }
            (8u32, h)
        }
        _ => return unk(insn, insn_addr),
    };
    let bits = esz * 8;
    let elem = elem_get(cpu.vreg(rm), idx, esz);
    let n = if scalar {
        1
    } else if q {
        16 / esz
    } else {
        8 / esz
    };

    let fp = size == 0b00 || size == 0b10 || size == 0b11;
    let int = size == 0b01 || size == 0b10;

    let mut d = cpu.vreg(rd);
    let a = cpu.vreg(rn);
    match (u, op4) {
        // FP FMLA/FMLS/FMUL/FMULX (vector + scalar)
        (0, 0b0001) | (0, 0b0101) | (0, 0b1001) | (1, 0b1001) if fp => {
            let f = fp_to_f64(elem, esz);
            for i in 0..n {
                let x = fp_to_f64(elem_get(a, i, esz), esz);
                let cur = fp_to_f64(elem_get(d, i, esz), esz);
                let r = match (u, op4) {
                    (0, 0b0001) => cur + x * f,
                    (0, 0b0101) => cur - x * f,
                    (1, _) => {
                        let p = x * f;
                        if p.is_nan() {
                            p
                        } else {
                            p.abs()
                        }
                    }
                    _ => x * f,
                };
                elem_set(&mut d, i, esz, f64_to_fp(r, esz));
            }
            cpu.set_vreg(rd, if scalar { d & mask_for(bits) as u128 } else { d });
        }
        // int MUL/MLA/MLS (vector only)
        (0, 0b1000) | (1, 0b0000) | (1, 0b0100) if int && !scalar => {
            for i in 0..n {
                let x = elem_get(a, i, esz);
                let r = match (u, op4) {
                    (0, _) => x.wrapping_mul(elem),
                    (1, 0b0000) => elem_get(d, i, esz).wrapping_add(x.wrapping_mul(elem)),
                    _ => elem_get(d, i, esz).wrapping_sub(x.wrapping_mul(elem)),
                };
                elem_set(&mut d, i, esz, r & mask_for(bits));
            }
            cpu.set_vreg(rd, d);
        }
        // SQDMULH/SQRDMULH/SQRDMLAH/SQRDMLSH (vector + scalar, H/S)
        (0, 0b1100) | (0, 0b1101) | (1, 0b1101) | (1, 0b1111)
            if size == 0b01 || size == 0b10 =>
        {
            for i in 0..n {
                let x = sext(elem_get(a, i, esz), bits) as i128;
                let y = sext(elem, bits) as i128;
                let prod = x * y;
                let r = match (u, op4) {
                    (0, 0b1100) => sat_signed((prod << 1) >> (bits - 1), bits),
                    (0, 0b1101) => {
                        let rounded = (prod << 1) + (1i128 << (bits - 1));
                        sat_signed(rounded >> (bits - 1), bits)
                    }
                    (1, 0b1101) => {
                        let rounded = (prod << 1) + (1i128 << (bits - 1));
                        let p = rounded >> (bits - 1);
                        sat_signed(elem_get(d, i, esz) as i64 as i128 + p, bits)
                    }
                    _ => {
                        let rounded = (prod << 1) + (1i128 << (bits - 1));
                        let p = rounded >> (bits - 1);
                        sat_signed(elem_get(d, i, esz) as i64 as i128 - p, bits)
                    }
                };
                elem_set(&mut d, i, esz, r);
            }
            cpu.set_vreg(rd, if scalar { d & mask_for(bits) as u128 } else { d });
        }
        // long multiply: SMULL/UMULL/SMLAL/UMLAL/SMLSL/UMLSL (vector only, dest 2x)
        (0, 0b1010) | (1, 0b1010) | (0, 0b0010) | (1, 0b0010) | (0, 0b0110) | (1, 0b0110)
            if int && !scalar =>
        {
            let count = 8 >> esz.trailing_zeros();
            let base = if q { count } else { 0 };
            let d_e = esz * 2;
            let mut out = if op4 == 0b1010 { 0 } else { d };
            for i in 0..count {
                let x = elem_get(a, base + i, esz);
                let (vx, vy) = if u == 0 {
                    (sext(x, bits) as i128, sext(elem, bits) as i128)
                } else {
                    (x as i128, elem as i128)
                };
                let prod = vx * vy;
                let acc = match op4 {
                    0b0010 => elem_get(out, i, d_e) as i64 as i128,
                    0b0110 => -(elem_get(out, i, d_e) as i64 as i128),
                    _ => 0,
                };
                elem_set(&mut out, i, d_e, ((prod + acc) as u64) & mask_for(d_e * 8));
            }
            cpu.set_vreg(rd, out);
        }
        // SQDMULL/SQDMLAL/SQDMLSL by element (vector only)
        (0, 0b1011) | (0, 0b0011) | (0, 0b0111)
            if (size == 0b01 || size == 0b10) && !scalar =>
        {
            let count = 8 >> esz.trailing_zeros();
            let base = if q { count } else { 0 };
            let d_e = esz * 2;
            let mut out = if op4 == 0b1011 { 0 } else { d };
            for i in 0..count {
                let x = sext(elem_get(a, base + i, esz), bits) as i128;
                let y = sext(elem, bits) as i128;
                let prod = 2i128 * x * y;
                let acc = match op4 {
                    0b0011 => elem_get(out, i, d_e) as i64 as i128,
                    0b0111 => -(elem_get(out, i, d_e) as i64 as i128),
                    _ => 0,
                };
                elem_set(&mut out, i, d_e, sat_signed(prod + acc, d_e * 8));
            }
            cpu.set_vreg(rd, out);
        }
        // SDOT/UDOT by 4-byte element (vector only)
        (0, 0b1110) | (1, 0b1110) if size == 0b10 && !scalar => {
            for i in 0..n {
                let mut acc = elem_get(d, i, 4) as i64 as i128;
                for k in 0..4 {
                    let x = elem_get(a, i * 4 + k, 1);
                    let y = elem_get(cpu.vreg(rm), idx * 4 + k, 1);
                    let (px, py) = if u == 0 {
                        (sext(x, 8) as i128, sext(y, 8) as i128)
                    } else {
                        (x as i128, y as i128)
                    };
                    acc += px * py;
                }
                elem_set(&mut d, i, 4, acc as u64 & mask_for(32));
            }
            cpu.set_vreg(rd, d);
        }
        _ => return unk(insn, insn_addr),
    }
    StepResult::Continue
}

// ===== Phase B: permute (UZP/TRN/ZIP), TBL/TBX, EXT =====

fn exec_permute(cpu: &mut Cpu, insn: u32, insn_addr: u64) -> StepResult {
    let q = (insn >> 30) & 1 == 1;
    let size = (insn >> 22) & 0x3;
    let rm = (insn >> 16) & 0x1f;
    let kind = (insn >> 12) & 0x7;
    let rn = (insn >> 5) & 0x1f;
    let rd = insn & 0x1f;
    let esz = 1u32 << size;
    if esz == 8 && !q {
        return unk(insn, insn_addr);
    }
    let elements = if q { 16 / esz } else { 8 / esz };
    let a = cpu.vreg(rn);
    let b = cpu.vreg(rm);
    let mut out: u128 = 0;
    for i in 0..elements {
        let idx: u32 = match kind {
            0b001 => 2 * i,                                        // UZP1
            0b101 => 2 * i + 1,                                    // UZP2
            0b010 => (i & 1) * elements + (i & !1),                // TRN1
            0b110 => (i & 1) * elements + (i & !1) + 1,            // TRN2
            0b011 => (i >> 1) + (i & 1) * elements,                // ZIP1
            0b111 => ((elements + i) >> 1) + (i & 1) * elements,   // ZIP2
            _ => return unk(insn, insn_addr),
        };
        let v = if idx & elements != 0 { b } else { a };
        let x = elem_get(v, idx & (elements - 1), esz);
        elem_set(&mut out, i, esz, x);
    }
    if q {
        cpu.set_vreg(rd, out);
    } else {
        cpu.set_vreg(rd, out & u64::MAX as u128);
    }
    StepResult::Continue
}

fn exec_tbl(cpu: &mut Cpu, insn: u32) -> StepResult {
    let q = (insn >> 30) & 1 == 1;
    let rm = (insn >> 16) & 0x1f;
    let len = (insn >> 13) & 0x3;
    let tbx = (insn >> 12) & 1;
    let rn = (insn >> 5) & 0x1f;
    let rd = insn & 0x1f;
    let n = if q { 16 } else { 8 };
    let mut d = cpu.vreg(rd);
    let idx_v = cpu.vreg(rm);
    for i in 0..n {
        let idx = elem_get(idx_v, i, 1) as u32;
        let r = if idx < (len + 1) * 16 {
            let reg = (rn + idx / 16) % 32;
            elem_get(cpu.vreg(reg), idx % 16, 1)
        } else if tbx == 1 {
            elem_get(d, i, 1) // out of range: element unchanged
        } else {
            0 // TBL zeroes out-of-range
        };
        elem_set(&mut d, i, 1, r);
    }
    if q {
        cpu.set_vreg(rd, d);
    } else {
        cpu.set_vreg(rd, d & u64::MAX as u128);
    }
    StepResult::Continue
}

fn exec_ext(cpu: &mut Cpu, insn: u32) -> StepResult {
    let q = (insn >> 30) & 1 == 1;
    let rm = (insn >> 16) & 0x1f;
    let imm = if q {
        (insn >> 11) & 0xf
    } else {
        (insn >> 11) & 0x7
    };
    let rn = (insn >> 5) & 0x1f;
    let rd = insn & 0x1f;
    let sh = imm * 8;
    let a = cpu.vreg(rn);
    let b = cpu.vreg(rm);
    let r = if q {
        if sh == 0 {
            b
        } else {
            (b >> sh) | (a << (128 - sh))
        }
    } else {
        let a64 = a as u64;
        let b64 = b as u64;
        if sh == 0 {
            b64 as u128
        } else {
            ((b64 >> sh) | (a64 << (64 - sh))) as u128
        }
    };
    cpu.set_vreg(rd, r);
    StepResult::Continue
}

pub fn exec_vec_dp(cpu: &mut Cpu, insn: u32, insn_addr: u64) -> StepResult {
    dp(cpu, insn, insn_addr, false)
}

pub fn exec_scalar_dp(cpu: &mut Cpu, insn: u32, insn_addr: u64) -> StepResult {
    dp(cpu, insn, insn_addr, true)
}

fn dp(cpu: &mut Cpu, insn: u32, insn_addr: u64, scalar: bool) -> StepResult {
    if !cpu.fp_allowed() {
        return cpu.fp_trap(insn_addr);
    }
    let u = (insn >> 29) & 1;
    let k = (insn >> 21) & 0x7;
    let q = (insn >> 30) & 1 == 1;
    let op5 = (insn >> 11) & 0x1f;
    let rm5 = (insn >> 16) & 0x1f;

    // modified immediate (vector only) — must test before the bit-10 classes
    if !scalar
        && (insn >> 24) & 0xf == 0xf
        && (insn >> 19) & 0x1f == 0
        && (insn >> 10) & 0x3 == 0b01
    {
        if (insn >> 12) & 0xf == 0xf && (insn >> 29) & 1 == 1 && !q {
            return unk(insn, insn_addr);
        }
        exec_vimm(cpu, insn);
        return StepResult::Continue;
    }

    let g24 = (insn >> 24) & 0xf;
    // shift by immediate: bits 27:24 = 1111, bit 10 = 1 — must run before the
    // three-same/copy fall-through (immh overlaps its bits 23:21)
    if g24 == 0xf && (insn >> 10) & 1 == 1 {
        return exec_shift_imm(cpu, insn, scalar, insn_addr);
    }

    if (insn >> 10) & 1 == 1 {
        // three-same (incl. FP-H even-k forms) / SQRDMLAH / copy family
        if g24 != 0xe {
            return unk(insn, insn_addr);
        }
        if let Some(ts) = ts_lookup(u, k, op5) {
            // scalar integer three-same is D-only; scalar FP covers S/D/H
            if scalar && !ts_is_fp(ts) && k != 0b111 {
                return unk(insn, insn_addr);
            }
            let size = (insn >> 22) & 0x3;
            exec_ts(cpu, ts, size, q, scalar, insn);
            return StepResult::Continue;
        }
        // SQRDMLAH / SQRDMLSH: U=1, bit 21 = 0, op 10000/10001
        if u == 1 && k & 1 == 0 && (op5 == 0b10000 || op5 == 0b10001) {
            let ts = if op5 == 0b10000 {
                Ts::Sqrdmlah
            } else {
                Ts::Sqrdmlsh
            };
            let size = (insn >> 22) & 0x3;
            exec_ts(cpu, ts, size, q, scalar, insn);
            return StepResult::Continue;
        }
        // copy / dup / ins / smov / umov
        if (insn >> 21) & 1 == 0 {
            return exec_copy(cpu, insn, insn_addr, scalar);
        }
        return unk(insn, insn_addr);
    }

    // scalar pairwise (FADDP/ADDP/FMAXP/...): bit 10 = 0, Rm = 20 (FP) / 21 (int)
    if scalar && g24 == 0xe && (insn >> 21) & 1 == 1 && (rm5 == 0b10000 || rm5 == 0b10001) {
        let fam = (insn >> 23) & 1;
        let ts = if rm5 == 0b10001 {
            if op5 == 0b10111 {
                Ts::Addp
            } else {
                return unk(insn, insn_addr);
            }
        } else {
            match (op5, fam) {
                (0b11011, 0) => Ts::Faddp,
                (0b11111, 0) => Ts::Fmaxp,
                (0b11111, 1) => Ts::Fminp,
                (0b11001, 0) => Ts::Fmaxnmp,
                (0b11001, 1) => Ts::Fminnmp,
                _ => return unk(insn, insn_addr),
            }
        };
        let esz = if rm5 == 0b10001 {
            8
        } else if u == 0 {
            2 // H
        } else if (insn >> 22) & 1 == 0 {
            4 // S
        } else {
            8 // D
        };
        exec_pair_scalar(cpu, ts, esz, insn);
        return StepResult::Continue;
    }

    // by-indexed-element (vector + scalar): g24 = 1111 here (bit10 = 0)
    if g24 == 0xf {
        return exec_indexed(cpu, insn, scalar, insn_addr);
    }
    // three different (long/wide/narrow/PMULL + scalar SQD*): bit 21 = 1, bits 11:10 = 00
    if g24 == 0xe && (insn >> 21) & 1 == 1 && (insn >> 10) & 3 == 0 {
        return exec_three_diff(cpu, insn, scalar, insn_addr);
    }
    // across-lanes: bits 21:17 = 11000, bits 11:10 = 10
    if g24 == 0xe && (insn >> 17) & 0x1f == 0b11000 && (insn >> 10) & 3 == 0b10 {
        return exec_across(cpu, insn, insn_addr);
    }
    // TBL/TBX: bits 23:21 = 000, bit 15 = 0, bits 11:10 = 00, U = 0
    if g24 == 0xe
        && u == 0
        && (insn >> 21) & 7 == 0
        && (insn >> 15) & 1 == 0
        && (insn >> 10) & 3 == 0b00
    {
        return exec_tbl(cpu, insn);
    }
    // EXT: bits 23:21 = 000, bit 15 = 0, bit 10 = 0, U = 1
    if g24 == 0xe
        && u == 1
        && (insn >> 21) & 7 == 0
        && (insn >> 15) & 1 == 0
        && (insn >> 10) & 1 == 0
    {
        return exec_ext(cpu, insn);
    }
    // permute (UZP/TRN/ZIP): bit 21 = 0, bit 15 = 0, bits 11:10 = 10
    if g24 == 0xe
        && u == 0
        && (insn >> 21) & 1 == 0
        && (insn >> 15) & 1 == 0
        && (insn >> 10) & 3 == 0b10
    {
        return exec_permute(cpu, insn, insn_addr);
    }

    // two-reg misc: bit 21 = 1, Rm in {0, 1} (S/D) or {24, 25} (H forms)
    if (insn >> 21) & 1 == 1 && (rm5 == 0 || rm5 == 1 || rm5 == 0b11000 || rm5 == 0b11001) {
        if let Some(tw) = tw_lookup(u, k, rm5, op5) {
            if scalar {
                let d_only = matches!(
                    tw,
                    Tw::Suqadd
                        | Tw::Usqadd
                        | Tw::Sqabs
                        | Tw::Sqneg
                        | Tw::Cmgt0
                        | Tw::Cmge0
                        | Tw::Cmeq0
                        | Tw::Cmle0
                        | Tw::Cmlt0
                        | Tw::Abs
                        | Tw::Neg
                );
                let any = matches!(
                    tw,
                    Tw::Sqxtun
                        | Tw::Sqxtn
                        | Tw::Uqxtn
                        | Tw::Fabs
                        | Tw::Fneg
                        | Tw::Fsqrt
                        | Tw::Frintn
                        | Tw::Frintp
                        | Tw::Frintm
                        | Tw::Frintz
                        | Tw::Fcmgt0
                        | Tw::Fcmge0
                        | Tw::Fcmeq0
                        | Tw::Fcmle0
                        | Tw::Fcmlt0
                );
                if !(any || (d_only && k == 0b111)) {
                    return unk(insn, insn_addr);
                }
            }
            let size = (insn >> 22) & 0x3;
            exec_tw(cpu, tw, size, q, scalar, insn);
            return StepResult::Continue;
        }
        return unk(insn, insn_addr);
    }

    unk(insn, insn_addr)
}

#[cfg(test)]
mod dp_tests {
    use super::*;
    use crate::StepResult;

    fn run(prog: &[u32]) -> (Cpu, crate::TestBus) {
        let (mut cpu, bus) = crate::exec::tests::cpu_bus(prog, &[]);
        cpu.sysregs
            .write(crate::sysreg::keys::CPACR_EL1, 0b11 << 20);
        (cpu, bus)
    }

    #[test]
    fn three_same_add_sub_mul() {
        let prog = [0x4E228420u32, 0x6E228420, 0x4E229C20];
        let (mut cpu, mut bus) = run(&prog);
        cpu.set_vreg(1, 0x0102_0304_0506_0708_0910_1112_1314_1516);
        cpu.set_vreg(2, 0x0202_0202_0202_0202_0202_0202_0202_0202);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x0304_0506_0708_090A_0B12_1314_1516_1718);
        // SUB wraps per byte
        cpu.set_vreg(1, 0x0000_0000_0000_0000_0000_0000_0000_0001);
        cpu.set_vreg(2, 0x0202_0202_0202_0202_0202_0202_0202_0202);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0xFEFE_FEFE_FEFE_FEFE_FEFE_FEFE_FEFE_FEFF);
        // MUL per byte: 3*5=15
        cpu.set_vreg(1, 0x0303_0303_0303_0303_0303_0303_0303_0303);
        cpu.set_vreg(2, 0x0505_0505_0505_0505_0505_0505_0505_0505);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F);
    }

    #[test]
    fn three_same_mla_mls() {
        let prog = [0x4E229420u32, 0x6E229420];
        let (mut cpu, mut bus) = run(&prog);
        cpu.set_vreg(0, 0x0101_0101_0101_0101_0101_0101_0101_0101);
        cpu.set_vreg(1, 0x0303_0303_0303_0303_0303_0303_0303_0303);
        cpu.set_vreg(2, 0x0505_0505_0505_0505_0505_0505_0505_0505);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x1010_1010_1010_1010_1010_1010_1010_1010);
        cpu.set_vreg(0, 0x2020_2020_2020_2020_2020_2020_2020_2020);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x1111_1111_1111_1111_1111_1111_1111_1111);
    }

    #[test]
    fn three_same_bitwise() {
        let prog = [
            0x4E221C20u32,
            0x6E221C20,
            0x4E621C20,
            0x6E621C20,
            0x6EA21C20,
            0x6EE21C20,
        ];
        let (mut cpu, mut bus) = run(&prog);
        cpu.set_vreg(1, 0xF0F0_F0F0_F0F0_F0F0_F0F0_F0F0_F0F0_F0F0);
        cpu.set_vreg(2, 0x0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF);
        // BIC: n & ~m
        cpu.set_vreg(1, 0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF);
        cpu.set_vreg(2, 0x0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0xF0F0_F0F0_F0F0_F0F0_F0F0_F0F0_F0F0_F0F0);
        // BSL: (d & n) | (~d & m); d=0xF0F0.., n=all1, m=0 -> d
        cpu.set_vreg(0, 0xF0F0_F0F0_F0F0_F0F0_F0F0_F0F0_F0F0_F0F0);
        cpu.set_vreg(1, 0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF);
        cpu.set_vreg(2, 0);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0xF0F0_F0F0_F0F0_F0F0_F0F0_F0F0_F0F0_F0F0);
        // BIT: (m & n) | (~m & d); m=0 -> d
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0xF0F0_F0F0_F0F0_F0F0_F0F0_F0F0_F0F0_F0F0);
        // BIF: (m & d) | (~m & n); m=0 -> n
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF);
    }

    #[test]
    fn three_same_compare_and_saturate() {
        let prog = [
            0x4E223420u32,
            0x6E228C20,
            0x4E220C20,
            0x6E220C20,
            0x4E228C20,
        ];
        let (mut cpu, mut bus) = run(&prog);
        cpu.set_vreg(1, 0x05FF_0100_0000_0000_0000_0000_0000_0002);
        cpu.set_vreg(2, 0x03FF_0200_0000_0000_0000_0000_0000_0002);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        let v = cpu.vreg(0);
        assert_eq!(v & 0xFF, 0); // 2 > 2? no
        assert_eq!((v >> 8) & 0xFF, 0);
        assert_eq!((v >> 48) & 0xFF, 0); // 0 vs 0
        assert_eq!((v >> 56) & 0xFF, 0); // 0xff(-1) > 0xff? no
        // CMEQ all equal
        cpu.set_vreg(1, 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00);
        cpu.set_vreg(2, 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), u128::MAX);
        // SQADD saturates at 0x7f
        cpu.set_vreg(1, 0x7F7F_7F7F_7F7F_7F7F_7F7F_7F7F_7F7F_7F7F);
        cpu.set_vreg(2, 0x0101_0101_0101_0101_0101_0101_0101_0101);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x7F7F_7F7F_7F7F_7F7F_7F7F_7F7F_7F7F_7F7F);
        // UQADD saturates at 0xff
        cpu.set_vreg(1, 0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF);
        cpu.set_vreg(2, 0x0101_0101_0101_0101_0101_0101_0101_0101);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), u128::MAX);
        // CMTST: d = d & m != 0 ? ones : 0
        cpu.set_vreg(1, 0x0102_0304_0506_0708_090A_0B0C_0D0E_0F10);
        cpu.set_vreg(2, 0x0000_0000_0000_0000_0000_0000_0000_0010);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0) & 0xFF, 0xFF); // 0x10 & 0x0f != 0
        assert_eq!((cpu.vreg(0) >> 8) & 0xFF, 0); // 0x0f & 0x00 == 0
    }

    #[test]
    fn three_same_scalar_64() {
        let prog = [
            0x5EE28420u32,
            0x7EE28420,
            0x5EE23420,
            0x5EE20C20,
            0x5EE24420,
        ];
        let (mut cpu, mut bus) = run(&prog);
        cpu.set_vreg(1, 0x1234_5678_9ABC_DEF0);
        cpu.set_vreg(2, 0x0000_0000_0000_0001);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x1234_5678_9ABC_DEF1);
        cpu.set_vreg(1, 5);
        cpu.set_vreg(2, 9);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0xFFFF_FFFF_FFFF_FFFC);
        // CMGT: 9 > 5
        cpu.set_vreg(1, 9);
        cpu.set_vreg(2, 5);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), u64::MAX as u128);
        // SQADD saturates
        cpu.set_vreg(1, 0x7FFF_FFFF_FFFF_FFFF);
        cpu.set_vreg(2, 1);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x7FFF_FFFF_FFFF_FFFF);
        // SSHL: shift by signed register byte (3)
        cpu.set_vreg(1, 0x0000_0000_0000_0005);
        cpu.set_vreg(2, 3);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 40);
    }

    #[test]
    fn fp_three_same() {
        let prog = [
            0x4E22D420u32,
            0x4E22CC20,
            0x6E22DC20,
            0x4E22E420,
            0x6EA2D420,
            0x4EA2D420,
            0x4EA2F420,
            0x4E22F420,
        ];
        let (mut cpu, mut bus) = run(&prog);
        let f = |x: f32| x.to_bits() as u128;
        let four = |x: f32| f(x) | (f(x) << 32) | (f(x) << 64) | (f(x) << 96);
        cpu.set_vreg(1, four(1.5));
        cpu.set_vreg(2, four(2.25));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), four(3.75));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), four(3.75 + 3.375));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), four(3.375));
        // FCMEQ compares V1 vs V2
        cpu.set_vreg(1, four(2.25));
        cpu.set_vreg(2, four(2.25));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), u128::MAX);
        cpu.set_vreg(1, four(1.5));
        cpu.set_vreg(2, four(2.25));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), four(0.75));
        // FSUB = 1.5 - 2.25 = -0.75
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), four(-0.75));
        // FMIN = min(1.5, 2.25) = 1.5
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), four(1.5));
        // FMAX = 2.25
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), four(2.25));
    }

    #[test]
    fn fp_three_same_half() {
        let prog = [0x4E421420u32, 0x4EA2F420];
        let (mut cpu, mut bus) = run(&prog);
        cpu.set_vreg(1, 0x3C00_3C00_3C00_3C00_3C00_3C00_3C00_3C00);
        cpu.set_vreg(2, 0x4000_4000_4000_4000_4000_4000_4000_4000);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x4200_4200_4200_4200_4200_4200_4200_4200);
    }

    #[test]
    fn fp_ad_dp_pairwise() {
        let prog = [0x6E22D420u32, 0x4E22FC20];
        let (mut cpu, mut bus) = run(&prog);
        let f = |x: f32| x.to_bits() as u128;
        cpu.set_vreg(1, f(1.0) | (f(2.0) << 32) | (f(3.0) << 64) | (f(4.0) << 96));
        cpu.set_vreg(2, f(5.0) | (f(6.0) << 32) | (f(7.0) << 64) | (f(8.0) << 96));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        // lanes 0..1 pair V1, lanes 2..3 pair V2
        assert_eq!(
            cpu.vreg(0),
            f(3.0) | (f(7.0) << 32) | (f(11.0) << 64) | (f(15.0) << 96)
        );
        // FRECPS: 2 - a*b = 2 - 2 = 0
        cpu.set_vreg(1, f(1.0) | (f(1.0) << 32) | (f(1.0) << 64) | (f(1.0) << 96));
        cpu.set_vreg(2, f(2.0) | (f(2.0) << 32) | (f(2.0) << 64) | (f(2.0) << 96));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0);
    }

    #[test]
    fn two_reg_int() {
        let prog = [
            0x4E20B820u32, // ABS V0.16B, V1.16B (q=1)
            0x6E20B820,    // NEG V0.16B
            0x4E205820,    // CNT V0.16B
            0x6E205820,    // NOT V0.16B
            0x6E204820,    // CLZ V0.16B
        ];
        let (mut cpu, mut bus) = run(&prog);
        // V1 bytes hi..lo: 80 7F 00 01 02 03 04 05 06 07 08 09 0A 0B 0C FF
        cpu.set_vreg(1, 0x807F_0001_0203_0405_0607_0809_0A0B_0CFFu128 << 0);
        cpu.set_vreg(1, 0x807F_0001_0203_0405_0607_0809_0A0B_0CFF);
        // byte15=0x80 (abs->0x80), byte13=0x7F stays; byte0=0xFF -> abs = 0xFF? abs(-1)=1 -> 0x01
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        let v = cpu.vreg(0);
        assert_eq!(v & 0xFF, 0x01); // abs(-1) = 1
        assert_eq!((v >> 56) & 0xFF, 0x06); // byte7 = 0x06
        assert_eq!((v >> 112) & 0xFF, 0x7F); // byte14 = 0x7F stays
        assert_eq!((v >> 120) & 0xFF, 0x80); // abs(-128) = 128 = 0x80
        // NEG
        cpu.set_vreg(1, 0x0000_0000_0000_0000_0000_0000_0000_0005);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0) & 0xFF, 0xFB);
        // CNT
        cpu.set_vreg(1, 0x0F00_0000_0000_0000_0000_0000_0000_00FF);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0) & 0xFF, 8);
        assert_eq!((cpu.vreg(0) >> 120) & 0xFF, 4);
        // NOT
        cpu.set_vreg(1, 0x0000_0000_0000_0000_0000_0000_0000_00FF);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), (!0x00FFu128) & 0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF);
        // CLZ bytewise: 0x80 -> 0, 0x40 -> 1
        cpu.set_vreg(1, 0x8040_2010_0804_0201_00FF_7F3F_1F0F_0703);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0) & 0xFF, 6); // 0x03: 6 leading zeros
        assert_eq!((cpu.vreg(0) >> 8) & 0xFF, 5); // 0x07
        assert_eq!((cpu.vreg(0) >> 120) & 0xFF, 0); // 0x80
    }

    #[test]
    fn two_reg_widen_and_narrow() {
        let prog = [
            0x6E202820u32, // SADDLP V0.8H, V1.16B (Q=1)
            0x2E213820,    // SHLL V0.8H, V1.8B, #8 (Q=0)
            0x0E212820,    // XTN V0.8B, V1.8H (Q=0)
            0x0E214820,    // SQXTN V0.8B, V1.8H (Q=0)
        ];
        let (mut cpu, mut bus) = run(&prog);
        // V1 bytes hi..lo = 00 01 02 03 04 05 06 07 08 09 0A 0B 0C 0D 0E 10
        cpu.set_vreg(1, 0x0001_0203_0405_0607_0809_0A0B_0C0D_0E10);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        // half0 = byte0+byte1 = 0x10+0x0E = 0x1E
        assert_eq!(cpu.vreg(0) & 0xFFFF, 0x001E);
        // half1 = 0x0D+0x0C = 0x19
        assert_eq!((cpu.vreg(0) >> 16) & 0xFFFF, 0x0019);
        // SHLL: byte0 = 0x10 -> 0x1000; byte1 = 0x0E -> 0x0E00
        cpu.set_vreg(1, 0x1122_3344_5566_7788_99AA_BBCC_DDEE_0E10);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0) & 0xFFFF, 0x1000);
        assert_eq!((cpu.vreg(0) >> 16) & 0xFFFF, 0x0E00);
        // XTN narrows all 8 halfwords: h0 = 0x0E10 -> 0x10; h1 = 0x4455 -> 0x55
        cpu.set_vreg(1, 0x1234_5678_9ABC_DEF0_0011_2233_4455_0E10);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0) & 0xFF, 0x10);
        assert_eq!((cpu.vreg(0) >> 8) & 0xFF, 0x55);
        assert_eq!(cpu.vreg(0) >> 64, 0); // Q=0 zeroes the high half
        // SQXTN: 0x8000 (=-32768) saturates to 0x80 (=-128); 0x7FFF -> 0x7F
        cpu.set_vreg(1, 0x7FFF_7FFF_7FFF_7FFF_8000_8000_8000_8000);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0) & 0xFF, 0x80);
        assert_eq!((cpu.vreg(0) >> 8) & 0xFF, 0x80);
        assert_eq!((cpu.vreg(0) >> 32) & 0xFF, 0x7F); // byte4 <- 0x7FFF
    }

    #[test]
    fn fp_two_reg() {
        let prog = [
            0x4EA0F820u32, // FABS V0.4S, V1.4S
            0x6EA0F820,    // FNEG V0.4S, V1.4S
            0x6EA1F820,    // FSQRT V0.4S, V1.4S
            0x4EF8F820,    // FABS V0.8H, V1.8H
            0x4EA0C820,    // FCMGT0 V0.4S, V1.4S
            0x4EA0D820,    // FCMEQ0 V0.4S, V1.4S
        ];
        let (mut cpu, mut bus) = run(&prog);
        let f = |x: f32| x.to_bits() as u128;
        let four = |x: f32| f(x) | (f(x) << 32) | (f(x) << 64) | (f(x) << 96);
        cpu.set_vreg(1, four(-3.5));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), four(3.5));
        cpu.set_vreg(1, four(3.5));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), four(-3.5));
        cpu.set_vreg(1, four(16.0));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), four(4.0));
        // FABS V0.8H from V1
        cpu.set_vreg(1, 0xC200_C200_C200_C200_C200_C200_C200_C200); // -3.0 in f16
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x4200_4200_4200_4200_4200_4200_4200_4200);
        // FCMGT0: -1.0 > 0.0 is false in every lane
        cpu.set_vreg(1, four(-1.0));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0);
        // FCMEQ0: 0.0 == 0.0 is true in every lane
        cpu.set_vreg(1, four(0.0));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), u128::MAX);
    }

    #[test]
    fn vimm_movi_orr_bic() {
        let prog = [
            0x4F00E6C3u32,
            0x4F02B6C5,
            0x6F02B6C5,
        ];
        let (mut cpu, mut bus) = run(&prog);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(3), 0x1616_1616_1616_1616_1616_1616_1616_1616);
        // cmode 1010: (imm<<8)|(imm<<24), imm8 = 0b01010110 = 0x56
        cpu.set_vreg(5, 0);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(5), 0x5600_5600_5600_5600_5600_5600_5600_5600);
        cpu.set_vreg(5, u128::MAX);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(5), 0xA9FF_A9FF_A9FF_A9FF_A9FF_A9FF_A9FF_A9FF);
    }

    #[test]
    fn vimm_fmov_and_movi_d() {
        let prog = [
            0x6F037600u32,
            0x4F05F4E0,
        ];
        let (mut cpu, mut bus) = run(&prog);
        let f = 0x3F80_0000u128;
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), f | (f << 32) | (f << 64) | (f << 96));
        // cmode 1111 op 0: 32-bit formula replicated
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        let d = cpu.vreg(0);
        let low = d & 0xFFFF_FFFF;
        assert_eq!(d, low | (low << 32) | (low << 64) | (low << 96));
        assert_ne!(d, 0);
    }

    #[test]
    fn copy_dup_umov_ins() {
        let prog = [
            0x4E070420u32, // DUP V0.16B, V1.B[3]
            0x0E0C3C20,    // UMOV W0, V1.S[1]
            0x0E020C20,    // DUP V0.8H, W1  (imm5=00010 -> size=1 H)
            0x4E0B1C20,    // INS V0.B[5], W1
        ];
        let (mut cpu, mut bus) = run(&prog);
        // byte i of V1 = i
        cpu.set_vreg(1, 0x0001_0203_0405_0607_0809_0A0B_0C0D_0E0F);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        // B[3] = 0x0C (byte3 = low+3 => 0x0C) -> replicated
        assert_eq!(cpu.vreg(0), 0x0C0C_0C0C_0C0C_0C0C_0C0C_0C0C_0C0C_0C0C);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        // UMOV W0, V1.S[1] = bits 63:32 = 0x08090A0B
        assert_eq!(cpu.gpr(0), 0x0809_0A0B);
        cpu.set_gpr(1, 0xABCD);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0) & 0xFFFF, 0xABCD);
        assert_eq!((cpu.vreg(0) >> 16) & 0xFFFF, 0xABCD);
        cpu.set_gpr(1, 0x42);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!((cpu.vreg(0) >> 40) & 0xFF, 0x42);
    }

    #[test]
    fn scalar_suqadd_sqadd_fmulx() {
        let prog = [
            0x5EE03820u32, // SUQADD D0, D1
            0x5EE20C20,    // SQADD D0, D1, D2
            0x5E22DC20,    // FMULX S0, S1, S2
            0x5E62DC20,    // FMULX D0, D1, D2
            0x7E62E420,    // FCMGE D0, D1, D2
        ];
        let (mut cpu, mut bus) = run(&prog);
        cpu.set_vreg(0, 100);
        cpu.set_vreg(1, 50);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 150);
        // SQADD D0, D1, D2
        cpu.set_vreg(1, 5);
        cpu.set_vreg(2, 3);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 8);
        // FMULX S: result in the low 32 bits, upper bits zeroed
        cpu.set_vreg(0, u128::MAX);
        cpu.set_vreg(1, 2.0f32.to_bits() as u128);
        cpu.set_vreg(2, 3.0f32.to_bits() as u128);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 6.0f32.to_bits() as u128);
        // FMULX D: result in the low 64 bits, upper bits zeroed
        cpu.set_vreg(0, u128::MAX);
        cpu.set_vreg(1, 1.5f64.to_bits() as u128);
        cpu.set_vreg(2, 2.0f64.to_bits() as u128);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 3.0f64.to_bits() as u128);
        // FCMGE D: 2.0 >= 1.0 -> 64 bits of ones, high half zeroed
        cpu.set_vreg(0, u128::MAX);
        cpu.set_vreg(1, 2.0f64.to_bits() as u128);
        cpu.set_vreg(2, 1.0f64.to_bits() as u128);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), u64::MAX as u128);
    }

    #[test]
    fn scalar_pairwise() {
        let prog = [
            0x7E70D820u32, // FADDP D0, V1.2D
            0x5EF1B820,    // ADDP D0, V1.2D
        ];
        let (mut cpu, mut bus) = run(&prog);
        cpu.set_vreg(1, 1.5f64.to_bits() as u128 | ((2.5f64.to_bits() as u128) << 64));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 4.0f64.to_bits() as u128);
        cpu.set_vreg(1, 0x1234_5678_9ABC_DEF0 | (0x0000_0000_0000_0011u128 << 64));
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x1234_5678_9ABC_DF01);
    }

    #[test]
    fn shift_imm_arith_and_wide() {
        // SSHR V0.16B, V1.16B, #4 — arithmetic byte shift (words matcher-verified)
        let (mut cpu, mut bus) = run(&[0x4F0C0420u32]);
        cpu.set_vreg(1, 0xFF10);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0xFF01); // 0x10>>4=1, sext(0xFF)>>4=0xFF
        // USHR V0.8H, V1.8H, #8 — logical halfword shift, Q=0 clears high
        let (mut cpu, mut bus) = run(&[0x2F180420u32]);
        cpu.set_vreg(1, 0xFF00_1234);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x00FF_0012); // 0x1234>>8=0x12, 0xFF00>>8=0xFF
    }

    #[test]
    fn shift_imm_shl_sqshl() {
        // SHL V0.4S, V1.4S, #16
        let (mut cpu, mut bus) = run(&[0x4F305420u32]);
        cpu.set_vreg(1, 0x0000_0001);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x0001_0000);
        // SQSHL V0.16B, V1.16B, #2 — 0x1F<<2 = 0x7C ok, 0x40<<2 saturates to 0x7F
        let (mut cpu, mut bus) = run(&[0x4F0A7420u32]);
        cpu.set_vreg(1, 0x401F);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x7F7C);
    }

    #[test]
    fn shift_imm_narrow_sshll() {
        // SHRN V0.8B, V1.8H, #4 — reads all 8 halfwords, Q=0 keeps low 64
        let (mut cpu, mut bus) = run(&[0x0F0C8420u32]);
        cpu.set_vreg(1, 0x1234_1234_1234_1234_1234_1234_1234_1234);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x2323_2323_2323_2323); // 0x1234>>4 -> 0x23
        // SSHLL V0.8H, V1.8B, #4 — 0x81 sign-extends to -127, <<4 = 0xF810
        let (mut cpu, mut bus) = run(&[0x0F0CA420u32]);
        cpu.set_vreg(1, 0x1081);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x0100_F810);
    }

    #[test]
    fn shift_imm_scalar_d() {
        // SSHR D0, D1, #1 — arithmetic on the 64-bit lane
        let (mut cpu, mut bus) = run(&[0x5F7F0420u32]);
        cpu.set_vreg(1, 0x8000_0000_0000_0004);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0xC000_0000_0000_0002);
    }

    #[test]
    fn across_lanes_int() {
        // ADDV V0.16B, V1.16B — bytes 1..=16 sum to 136
        let (mut cpu, mut bus) = run(&[0x4E31B820u32]);
        cpu.set_vreg(1, 0x100F_0E0D_0C0B_0A09_0807_0605_0403_0201);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x88);
        // SADDLV V0.8H, V1.16B — 16 x (-1) = -16 -> 0xFFF0
        let (mut cpu, mut bus) = run(&[0x4E303820u32]);
        cpu.set_vreg(1, u128::MAX);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0xFFF0);
        // SMAXV V0.4S, V1.4S — signed max of [-5, 3, -1, 2]
        let (mut cpu, mut bus) = run(&[0x4EB0A820u32]);
        cpu.set_vreg(1, 0x0000_0002_FFFF_FFFF_0000_0003_FFFF_FFFB);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 3);
    }

    #[test]
    fn across_lanes_fp() {
        // FMAXV V0.4S, V1.4S — max of [1.5, -2.0, 7.5, 0.25]
        let (mut cpu, mut bus) = run(&[0x6E30F820u32]);
        cpu.set_vreg(1, 0x3E80_0000_40F0_0000_C000_0000_3FC0_0000);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(elem_get(cpu.vreg(0), 0, 4), 0x40F0_0000);
    }

    #[test]
    fn permute_uzp_trn_zip() {
        // UZP1 V0.8B, V1.8B, V2.8B — even bytes of each, concatenated
        let (mut cpu, mut bus) = run(&[0x0E021820u32]);
        cpu.set_vreg(1, 0x0706_0504_0302_0100);
        cpu.set_vreg(2, 0x0F0E_0D0C_0B0A_0908);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x0E0C_0A08_0604_0200);
        // TRN1 V0.4S, V1.4S, V2.4S — [n0, m0, n2, m2] = [1, 5, 3, 7]
        let (mut cpu, mut bus) = run(&[0x4E822820u32]);
        cpu.set_vreg(1, 0x0000_0004_0000_0003_0000_0002_0000_0001);
        cpu.set_vreg(2, 0x0000_0008_0000_0007_0000_0006_0000_0005);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x0000_0007_0000_0003_0000_0005_0000_0001);
        // ZIP1 V0.8B, V1.8B, V2.8B — interleave the low 4 bytes of each
        let (mut cpu, mut bus) = run(&[0x0E023820u32]);
        cpu.set_vreg(1, 0x0706_0504_0302_0100);
        cpu.set_vreg(2, 0x0F0E_0D0C_0B0A_0908);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x0B03_0A02_0901_0800);
    }

    #[test]
    fn tbl_tbx_ext() {
        // TBL V0.16B, {V1.16B}, V2.16B — idx 0->V1[0], 15->V1[15], 16->0
        let (mut cpu, mut bus) = run(&[0x4E020020u32]);
        cpu.set_vreg(1, 0x1F1E_1D1C_1B1A_1918_1716_1514_1312_1110);
        cpu.set_vreg(2, 0x1010_1010_1010_1010_1010_1010_1010_0F00);
        cpu.set_vreg(0, u128::MAX);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x0000_0000_0000_0000_0000_0000_0000_1F10);
        // TBX V0.16B, {V1.16B}, V2.16B — out-of-range keeps the old byte
        let (mut cpu, mut bus) = run(&[0x4E021020u32]);
        cpu.set_vreg(1, 0x1F1E_1D1C_1B1A_1918_1716_1514_1312_1110);
        cpu.set_vreg(2, 0x1010_1010_1010_1010_1010_1010_1010_0F00);
        cpu.set_vreg(0, 0xCCCC_CCCC_CCCC_CCCC_CCCC_CCCC_CCCC_CCCC);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0xCCCC_CCCC_CCCC_CCCC_CCCC_CCCC_CCCC_1F10);
        // TBL V0.16B, {V1.16B,V2.16B}, V3.16B — two-register table (len=1)
        let (mut cpu, mut bus) = run(&[0x4E032020u32]);
        cpu.set_vreg(1, 0x1F1E_1D1C_1B1A_1918_1716_1514_1312_1110);
        cpu.set_vreg(2, 0x2F2E_2D2C_2B2A_2928_2726_2524_2322_2120);
        cpu.set_vreg(3, 0x2020_2020_2020_2020_2020_2020_1F10_0F00);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x0000_0000_2F20_1F10);
        // EXT V0.16B, V1.16B, V2.16B, #4 — bytes V2[4..16] ++ V1[0..4]
        let (mut cpu, mut bus) = run(&[0x6E022020u32]);
        cpu.set_vreg(1, 0x1F1E_1D1C_1B1A_1918_1716_1514_1312_1110);
        cpu.set_vreg(2, 0x2F2E_2D2C_2B2A_2928_2726_2524_2322_2120);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x1312_1110_2F2E_2D2C_2B2A_2928_2726_2524);
    }


    #[test]
    fn three_diff_long_wide_narrow() {
        // SADDL V0.8H, V1.8B, V2.8B — widen-add low halves
        let (mut cpu, mut bus) = run(&[0x0E220020u32]);
        cpu.set_vreg(1, 0x81);
        cpu.set_vreg(2, 0x01);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0xFF82); // sext(0x81) + 1 = -126
        // SSUBW V0.8H, V1.8H, V2.8B — widen-sub
        let (mut cpu, mut bus) = run(&[0x0E223020u32]);
        cpu.set_vreg(1, 0x0005);
        cpu.set_vreg(2, 0xFF);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x0006); // 5 - (-1)
        // ADDHN V0.8B, V1.8H, V2.8H — sum, keep the high bytes
        let (mut cpu, mut bus) = run(&[0x0E224020u32]);
        cpu.set_vreg(1, 0x01FF);
        cpu.set_vreg(2, 0x0001);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x02); // (0x1FF + 1) >> 8
    }

    #[test]
    fn three_diff_mul_pmull_scalar() {
        // SMLAL V0.4S, V1.4H, V2.4H
        let (mut cpu, mut bus) = run(&[0x0E628020u32]);
        cpu.set_vreg(1, 0x0002);
        cpu.set_vreg(2, 0x0005);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 10);
        // SQDMULL V0.4S, V1.4H, V2.4H — saturating doubling multiply
        let (mut cpu, mut bus) = run(&[0x0E62D020u32]);
        cpu.set_vreg(1, 0x0002);
        cpu.set_vreg(2, 0x0005);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 20); // 2 * 2 * 5
        // SQDMULL_si S0, H1, H2 — scalar single element
        let (mut cpu, mut bus) = run(&[0x5E62D020u32]);
        cpu.set_vreg(1, 0x0003);
        cpu.set_vreg(2, 0x0005);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 30); // 2 * 3 * 5
        // PMULL V0.8H, V1.8B, V2.8B — polynomial 0x87 * 0x02 = 0x10E
        let (mut cpu, mut bus) = run(&[0x0E22E020u32]);
        cpu.set_vreg(1, 0x87);
        cpu.set_vreg(2, 0x02);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x10E);
    }

    #[test]
    fn indexed_element_fp_int_scalar() {
        // FMLA V0.4S, V1.4S, V2.S[1] — 1.0 + 1.0*2.0 = 3.0
        let (mut cpu, mut bus) = run(&[0x4F821820u32]);
        cpu.set_vreg(0, 0x3F80_0000);
        cpu.set_vreg(1, 0x3F80_0000);
        cpu.set_vreg(2, 0x4000_0000u128 << 32);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(elem_get(cpu.vreg(0), 0, 4), 0x4040_0000);
        // MUL V0.8H, V1.8H, V2.H[3] — 3 * 5 = 15
        let (mut cpu, mut bus) = run(&[0x4F528820u32]);
        cpu.set_vreg(1, 0x0003);
        cpu.set_vreg(2, 0x0005u128 << 48);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.vreg(0), 0x000F);
        // FMLA_si D0, D1, V2.D[1] — 2.0 + 2.0*4.0 = 10.0
        let (mut cpu, mut bus) = run(&[0x5FC21820u32]);
        cpu.set_vreg(0, 0x4000_0000_0000_0000);
        cpu.set_vreg(1, 0x4000_0000_0000_0000);
        cpu.set_vreg(2, 0x4010_0000_0000_0000u128 << 64);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(elem_get(cpu.vreg(0), 0, 8), 0x4024_0000_0000_0000); // 10.0
    }

}
