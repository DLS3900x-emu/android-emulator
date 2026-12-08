//! AArch64 decoder / executor.
//!
//! One `execute()` call runs one instruction. The decoder matches the
//! architectural top-level groups (bits 28:25) and sub-groups exactly as the
//! ARM ARM defines them:
//!
//! | bits 28:25 | group                                    |
//! |------------|------------------------------------------|
//! | `0100`     | load/store pair, exclusive, ordered      |
//! | `0101`     | data processing (shifted/extended reg)   |
//! | `1000`     | data processing immediate (add/sub/adr)  |
//! | `1001`     | data processing immediate (logic/bf/mw)  |
//! | `1010`     | branches, exceptions, system             |
//! | `1011`     | unconditional branch (register)          |
//! | `1100`     | load/store register & immediate          |
//! | `1101`     | data processing (2/3-source, adc, csel)  |
//! | `0110`     | SIMD&FP load/store pair                  |
//! | `1110`     | SIMD&FP load/store single + literal      |
//! | `1111`     | FP/SIMD data processing                  |
//!
//! The scalar FP subset (arithmetic, compare, convert, move, load/store
//! B/H/S/D/Q) is implemented; Advanced SIMD integer encodings still raise
//! an `UNKNOWN` exception until the NEON subset lands.

use crate::bus::{Bus, MemSize};
use crate::fp;
use crate::sysreg;
use crate::{Cpu, StepResult};

// ---------------------------------------------------------------------------
// field helpers
// ---------------------------------------------------------------------------

#[inline]
fn bits(v: u32, hi: u32, lo: u32) -> u32 {
    (v >> lo) & ((1u32 << (hi - lo + 1)) - 1)
}

#[inline]
fn sxt(val: u64, from_bits: u32) -> u64 {
    if from_bits >= 64 {
        return val;
    }
    let shift = 64 - from_bits;
    ((val << shift) as i64 >> shift) as u64
}

#[inline]
fn mask_of(width: u32) -> u64 {
    if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    }
}

/// Shift a (32- or 64-bit) register value.
#[inline]
fn shift_reg(val: u64, shift_type: u32, amount: u32, is64: bool) -> u64 {
    let width = if is64 { 64u32 } else { 32 };
    let amount = amount % width;
    if !is64 {
        let v = val as u32;
        return match shift_type {
            0 => v.wrapping_shl(amount),
            1 => v.wrapping_shr(amount),
            2 => ((v as i32) >> amount) as u32,
            _ => v.rotate_right(amount),
        } as u64;
    }
    match shift_type {
        0 => val.wrapping_shl(amount),
        1 => val.wrapping_shr(amount),
        2 => ((val as i64) >> amount) as u64,
        _ => val.rotate_right(amount),
    }
}

/// Extend (option field) for extended-register forms and register-offset loads.
#[inline]
fn extend_val(val: u64, option: u32, shift: u32) -> u64 {
    let extended = match option {
        0b000 => (val as u8) as u64,              // UXTB
        0b001 => (val as u16) as u64,             // UXTH
        0b010 => val as u32 as u64,               // UXTW
        0b011 => val,                             // UXTX / LSL
        0b100 => (val as u8 as i8) as u64,        // SXTB
        0b101 => (val as u16 as i16) as u64,      // SXTH
        0b110 => (val as u32 as i32) as u64,      // SXTW
        _ => (val as i64) as u64,                 // SXTX
    };
    extended.wrapping_shl(shift)
}

/// Condition evaluation for B.cond / CSEL.
#[inline]
fn cond_passed(cpu: &Cpu, cond: u32) -> bool {
    let (n, z, c, v) = (cpu.flag_n(), cpu.flag_z(), cpu.flag_c(), cpu.flag_v());
    match cond & 0b1111 {
        0b0000 => z,              // EQ
        0b0001 => !z,             // NE
        0b0010 => c,              // CS / HS
        0b0011 => !c,             // CC / LO
        0b0100 => n,              // MI
        0b0101 => !n,             // PL
        0b0110 => v,              // VS
        0b0111 => !v,             // VC
        0b1000 => c && !z,        // HI
        0b1001 => !c || z,        // LS
        0b1010 => n == v,         // GE
        0b1011 => n != v,         // LT
        0b1100 => !z && n == v,   // GT
        0b1101 => z || n != v,    // LE
        _ => true,                // AL
    }
}

// ---------------------------------------------------------------------------
// flag-setting arithmetic
// ---------------------------------------------------------------------------

/// result = a + b + carry_in, with optional NZCV update (width-aware).
fn add_with_flags(cpu: &mut Cpu, a: u64, b: u64, carry_in: u64, is64: bool, set_flags: bool) -> u64 {
    if is64 {
        let sum = (a as u128) + (b as u128) + (carry_in as u128);
        let res = sum as u64;
        if set_flags {
            let c = sum >> 64 != 0;
            let v = ((a ^ res) & (b ^ res)) >> 63 != 0;
            cpu.set_nzcv(res, c, v);
        }
        res
    } else {
        let a32 = a as u32;
        let b32 = b as u32;
        let sum = (a32 as u64) + (b32 as u64) + carry_in;
        let res32 = sum as u32;
        if set_flags {
            let c = sum >> 32 != 0;
            let v = ((a32 ^ res32) & (b32 ^ res32)) >> 31 != 0;
            cpu.set_nzcv(res32 as u64, c, v);
        }
        res32 as u64
    }
}

/// result = a - b - (1 - carry_in)  [SBC semantics: carry_in=1 means no borrow].
fn sub_with_flags(cpu: &mut Cpu, a: u64, b: u64, carry_in: u64, is64: bool, set_flags: bool) -> u64 {
    // a - b - !carry_in == a + !b + carry_in
    let not_b = if is64 { !b } else { (!(b as u32)) as u64 };
    if is64 {
        let sum = (a as u128) + (not_b as u128) + (carry_in as u128);
        let res = sum as u64;
        if set_flags {
            let c = sum >> 64 != 0; // 1 = no borrow
            let v = ((a ^ b) & (a ^ res)) >> 63 != 0;
            cpu.set_nzcv(res, c, v);
        }
        res
    } else {
        let a32 = a as u32;
        let sum = (a32 as u64) + (not_b as u32 as u64) + carry_in;
        let res32 = sum as u32;
        if set_flags {
            let c = sum >> 32 != 0;
            let v = ((a32 ^ b as u32) & (a32 ^ res32)) >> 31 != 0;
            cpu.set_nzcv(res32 as u64, c, v);
        }
        res32 as u64
    }
}

// ---------------------------------------------------------------------------
// logical bitmask immediate (N:immr:imms)
// ---------------------------------------------------------------------------

/// Decode the AArch64 bitmask immediate. Returns `None` for unallocated forms.
fn decode_bitmask(n: u32, immr: u32, imms: u32, is64: bool) -> Option<u64> {
    // Determine element size from the highest set bit of (n:~imms).
    let combined = ((n as u32) << 6) | ((!imms) & 0x3f);
    if combined == 0 {
        return None;
    }
    let len = 31 - combined.leading_zeros(); // index of highest set bit
    let esize = 1u32 << len;
    if !is64 && esize > 32 {
        return None;
    }
    let levels = esize - 1; // low `len` bits set
    if (imms & levels) == levels {
        return None; // reserved (all-ones imms at this element size)
    }
    let s = imms & levels;
    let r = immr & levels;

    // Welem: (s+1) ones, ROR r within esize.
    let welem = mask_of(s + 1).rotate_right(r as u32) & mask_of(esize);
    // Replicate the esize-wide pattern across the full width.
    let mut wmask = 0u64;
    let mut off = 0u32;
    while off < 64 {
        wmask |= welem << off;
        off += esize;
    }
    Some(if is64 { wmask } else { wmask & 0xffff_ffff })
}

// ---------------------------------------------------------------------------
// main execute
// ---------------------------------------------------------------------------

/// Execute one instruction. `insn_addr` is the address the instruction was
/// fetched from (used by PC-relative forms and link registers).
pub fn execute(cpu: &mut Cpu, bus: &mut dyn Bus, insn: u32, insn_addr: u64) -> StepResult {
    let group = (insn >> 25) & 0xF;
    match group {
        0b0100 => exec_load_store_pair_exclusive(cpu, bus, insn, insn_addr),
        0b0101 => exec_dp_shifted_extended(cpu, insn),
        // SIMD&FP load/store pair + structure (LD1–4/ST1–4) — FP-gated.
        0b0110 => {
            if !cpu.fp_allowed() {
                return cpu.fp_trap(insn_addr);
            }
            if (insn >> 29) & 1 == 1 {
                exec_fp_pair_ldst(cpu, bus, insn, insn_addr)
            } else {
                crate::simd::exec_ldst_struct(cpu, bus, insn, insn_addr)
            }
        }
        // Advanced SIMD data processing (vector): three-same, two-reg misc,
        // modified immediate, copy/dup/ins. FP-gated inside.
        0b0111 => crate::simd::exec_vec_dp(cpu, insn, insn_addr),
        0b1000 => exec_dp_imm_basic(cpu, insn, insn_addr),
        0b1001 => exec_dp_imm_logic(cpu, insn),
        // NB: B/BL immediates overlap the group bits (bit 25 of imm26), so
        // both 1010 and 1011 route to the branch/system handler.
        0b1010 | 0b1011 => exec_branch_exception_system(cpu, bus, insn, insn_addr),
        0b1100 => exec_load_store(cpu, bus, insn, insn_addr),
        0b1101 => exec_dp_23source(cpu, insn),
        // SIMD&FP load/store (incl. literal) and FP/SIMD data processing.
        0b1110 => {
            if !cpu.fp_allowed() {
                return cpu.fp_trap(insn_addr);
            }
            exec_fp_single_ldst(cpu, bus, insn, insn_addr)
        }
        0b1111 => {
            if !cpu.fp_allowed() {
                return cpu.fp_trap(insn_addr);
            }
            // bit 30 set = scalar Advanced SIMD (int + FP three-same etc.),
            // otherwise scalar FP data processing.
            if (insn >> 30) & 1 == 1 {
                crate::simd::exec_scalar_dp(cpu, insn, insn_addr)
            } else {
                exec_fp_dp(cpu, insn, insn_addr)
            }
        }
        _ => unknown(cpu, insn, insn_addr),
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

// ---------------------------------------------------------------------------
// group 1000: PC-rel + add/sub immediate
// ---------------------------------------------------------------------------

fn exec_dp_imm_basic(cpu: &mut Cpu, insn: u32, insn_addr: u64) -> StepResult {
    let is64 = insn >> 31 != 0;
    match bits(insn, 28, 24) {
        0b10000 => {
            // ADR / ADRP
            let rd = bits(insn, 4, 0);
            let immlo = bits(insn, 30, 29) as u64;
            let immhi = bits(insn, 23, 5) as u64;
            let imm = sxt((immhi << 2) | immlo, 21);
            let base = if insn >> 31 != 0 {
                // ADRP: page of PC
                insn_addr & !0xfffu64
            } else {
                insn_addr
            };
            let res = if insn >> 31 != 0 {
                base.wrapping_add(imm << 12)
            } else {
                base.wrapping_add(imm)
            };
            cpu.set_gpr(rd, res);
        }
        0b10001 => {
            // ADD / SUB (immediate). S=0: Rd/Rn 31 = SP. S=1: Rd 31 = XZR.
            let op = insn >> 30 & 1;
            let s = insn >> 29 & 1;
            let sh = insn >> 22 & 1;
            let imm12 = bits(insn, 21, 10) as u64;
            let rn = bits(insn, 9, 5);
            let rd = bits(insn, 4, 0);
            let mut imm = imm12;
            if sh == 1 {
                imm <<= 12;
            }
            let a = cpu.gpr_sp(rn);
            let res = if op == 0 {
                add_with_flags(cpu, a, imm, 0, is64, s != 0)
            } else {
                sub_with_flags(cpu, a, imm, 1, is64, s != 0)
            };
            let res = if is64 { res } else { res as u32 as u64 };
            if s != 0 {
                cpu.set_gpr(rd, res); // SUBS/CMP: Rd 31 discards (XZR)
            } else {
                cpu.set_gpr_sp(rd, res); // ADD/SUB: Rd 31 = SP
            }
        }
        _ => return unknown(cpu, insn, insn_addr),
    }
    StepResult::Continue
}

// ---------------------------------------------------------------------------
// group 1001: logical immediate, move wide, bitfield, extract
// ---------------------------------------------------------------------------

fn exec_dp_imm_logic(cpu: &mut Cpu, insn: u32) -> StepResult {
    let is64 = insn >> 31 != 0;
    let n = bits(insn, 22, 22);
    if !is64 && n != 0 {
        // N must be 0 for 32-bit forms.
        return StepResult::Exception(crate::Exception {
            class: crate::ec::UNKNOWN,
            iss: insn & 0x01ff_ffff,
            elr: cpu.pc.wrapping_sub(4),
            target_el: 1,
        });
    }
    match bits(insn, 28, 23) {
        0b100100 => {
            // logical immediate
            let opc = bits(insn, 30, 29);
            let immr = bits(insn, 21, 16);
            let imms = bits(insn, 15, 10);
            let rn = bits(insn, 9, 5);
            let rd = bits(insn, 4, 0);
            let Some(mask) = decode_bitmask(n, immr, imms, is64) else {
                return StepResult::Exception(crate::Exception {
                    class: crate::ec::UNKNOWN,
                    iss: insn & 0x01ff_ffff,
                    elr: cpu.pc.wrapping_sub(4),
                    target_el: 1,
                });
            };
            let a = cpu.gpr(rn);
            let res = match opc {
                0b00 => a & mask,          // AND
                0b01 => a | mask,          // ORR
                0b10 => a ^ mask,          // EOR
                _ => {
                    // ANDS
                    let r = a & mask;
                    let r = if is64 { r } else { r as u32 as u64 };
                    cpu.set_nz_clear_cv(r);
                    r
                }
            };
            cpu.set_gpr(rd, if is64 { res } else { res as u32 as u64 });
        }
        0b100101 => {
            // move wide (MOVN / MOVZ / MOVK)
            let opc = bits(insn, 30, 29);
            let hw = bits(insn, 22, 21);
            let imm16 = (bits(insn, 20, 5) as u64) << (hw * 16);
            let rd = bits(insn, 4, 0);
            let wide = if is64 { imm16 } else { imm16 as u32 as u64 };
            let res = match opc {
                0b00 => !wide, // MOVN
                0b10 => wide,  // MOVZ
                0b11 => {
                    // MOVK: keep other bits of destination
                    let dst = if is64 {
                        cpu.gpr(rd)
                    } else {
                        cpu.gpr(rd) as u32 as u64
                    };
                    let field_mask = 0xffffu64 << (hw * 16);
                    let field_mask = if is64 {
                        field_mask
                    } else {
                        field_mask as u32 as u64
                    };
                    (dst & !field_mask) | wide
                }
                _ => {
                    return StepResult::Exception(crate::Exception {
                        class: crate::ec::UNKNOWN,
                        iss: insn & 0x01ff_ffff,
                        elr: cpu.pc.wrapping_sub(4),
                        target_el: 1,
                    })
                }
            };
            cpu.set_gpr(rd, if is64 { res } else { res as u32 as u64 });
        }
        0b100110 => {
            // bitfield: SBFM / BFM / UBFM
            let opc = bits(insn, 30, 29);
            let immr = bits(insn, 21, 16);
            let imms = bits(insn, 15, 10);
            let rn = bits(insn, 9, 5);
            let rd = bits(insn, 4, 0);
            let esize: u32 = if is64 { 64 } else { 32 };
            let src = if is64 {
                cpu.gpr(rn)
            } else {
                cpu.gpr(rn) as u32 as u64
            };
            let res = if imms >= immr {
                // extract: bits [imms:immr]
                let width = imms - immr + 1;
                let field = (src >> immr) & mask_of(width);
                match opc {
                    0b00 => sxt(field, width),      // SBFM
                    0b01 => {
                        // BFM: insert into destination
                        let dst = if is64 {
                            cpu.gpr(rd)
                        } else {
                            cpu.gpr(rd) as u32 as u64
                        };
                        (dst & !(mask_of(width) << immr)) | (field << immr)
                    }
                    _ => field, // UBFM
                }
            } else {
                // insert low bits at position lsb = esize - immr
                let lsb = esize - immr;
                let width = imms + 1;
                let field = src & mask_of(width);
                match opc {
                    0b00 => sxt(field, width) << lsb, // SBFM (SBFIZ)
                    0b01 => {
                        // BFM (BFI)
                        let dst = if is64 {
                            cpu.gpr(rd)
                        } else {
                            cpu.gpr(rd) as u32 as u64
                        };
                        (dst & !(mask_of(width) << lsb)) | (field << lsb)
                    }
                    _ => field << lsb, // UBFM (UBFIZ / LSL)
                }
            };
            cpu.set_gpr(rd, if is64 { res } else { res as u32 as u64 });
        }
        0b100111 => {
            // EXTR
            let rm = bits(insn, 20, 16);
            let lsb = bits(insn, 15, 10);
            let rn = bits(insn, 9, 5);
            let rd = bits(insn, 4, 0);
            let hi = cpu.gpr(rn);
            let lo = cpu.gpr(rm);
            let res = if is64 {
                (((hi as u128) << 64 | lo as u128) >> lsb) as u64
            } else {
                (((hi as u32 as u64) << 32 | lo as u32 as u64) >> (lsb % 32)) as u32 as u64
            };
            cpu.set_gpr(rd, if is64 { res } else { res as u32 as u64 });
        }
        _ => {
            return StepResult::Exception(crate::Exception {
                class: crate::ec::UNKNOWN,
                iss: insn & 0x01ff_ffff,
                elr: cpu.pc.wrapping_sub(4),
                target_el: 1,
            })
        }
    }
    StepResult::Continue
}

// ---------------------------------------------------------------------------
// group 0101: data processing — shifted / extended register
// ---------------------------------------------------------------------------

fn exec_dp_shifted_extended(cpu: &mut Cpu, insn: u32) -> StepResult {
    let is64 = insn >> 31 != 0;
    let rd = bits(insn, 4, 0);
    let rn = bits(insn, 9, 5);
    let rm = bits(insn, 20, 16);

    if bits(insn, 24, 24) == 0 {
        // logical (shifted register)
        let opc = bits(insn, 30, 29);
        let shift = bits(insn, 23, 22);
        let n = bits(insn, 21, 21);
        let imm6 = bits(insn, 15, 10);
        let mut b = shift_reg(cpu.gpr(rm), shift, imm6, is64);
        if !is64 {
            b = b as u32 as u64;
        }
        if n != 0 {
            b = if is64 { !b } else { (!(b as u32)) as u64 };
        }
        let a = cpu.gpr(rn);
        let res = match opc {
            0b00 => a & b, // AND / BIC
            0b01 => a | b, // ORR / ORN
            0b10 => a ^ b, // EOR / EON
            _ => {
                // ANDS / BICS
                let r = a & b;
                let r = if is64 { r } else { r as u32 as u64 };
                cpu.set_nz_clear_cv(r);
                r
            }
        };
        cpu.set_gpr(rd, if is64 { res } else { res as u32 as u64 });
        return StepResult::Continue;
    }

    // add/sub
    let op = insn >> 30 & 1;
    let s = insn >> 29 & 1;
    let set_flags = s != 0;
    let (a, b) = if bits(insn, 21, 21) == 0 {
        // shifted register: Rd/Rn = XZR
        let shift = bits(insn, 23, 22);
        let imm6 = bits(insn, 15, 10);
        (cpu.gpr(rn), shift_reg(cpu.gpr(rm), shift, imm6, is64))
    } else {
        // extended register: Rd/Rn = SP
        let option = bits(insn, 15, 13);
        let imm3 = bits(insn, 12, 10);
        (
            cpu.gpr_sp(rn),
            extend_val(cpu.gpr(rm), option, imm3),
        )
    };
    let res = if op == 0 {
        add_with_flags(cpu, a, b, 0, is64, set_flags)
    } else {
        sub_with_flags(cpu, a, b, 1, is64, set_flags)
    };
    let res = if is64 { res } else { res as u32 as u64 };
    if bits(insn, 21, 21) == 0 {
        // shifted register: Rd = XZR-form
        cpu.set_gpr(rd, res);
    } else if set_flags {
        // extended register with S=1 (CMP/CMN extended): Rd 31 = XZR
        cpu.set_gpr(rd, res);
    } else {
        // extended register: Rd = SP-form
        cpu.set_gpr_sp(rd, res);
    }
    StepResult::Continue
}

// ---------------------------------------------------------------------------
// group 1101: data processing — ADC/SBC, CSEL, 2-source, 3-source
// ---------------------------------------------------------------------------

fn exec_dp_23source(cpu: &mut Cpu, insn: u32) -> StepResult {
    let is64 = insn >> 31 != 0;
    let rd = bits(insn, 4, 0);
    let rn = bits(insn, 9, 5);
    let rm = bits(insn, 20, 16);
    let a = cpu.gpr(rn);
    let b = cpu.gpr(rm);

    match bits(insn, 28, 21) {
        0b11010000 => {
            // ADC / SBC
            let op = insn >> 30 & 1;
            let s = insn >> 29 & 1;
            let carry = if cpu.flag_c() { 1 } else { 0 };
            let res = if op == 0 {
                add_with_flags(cpu, a, b, carry, is64, s != 0)
            } else {
                sub_with_flags(cpu, a, b, carry, is64, s != 0)
            };
            cpu.set_gpr(rd, if is64 { res } else { res as u32 as u64 });
        }
        0b11010100 => {
            // CSEL / CSINC / CSINV / CSNEG
            let cond = bits(insn, 15, 12);
            let op2 = bits(insn, 11, 10);
            let passed = cond_passed(cpu, cond);
            let res = match op2 {
                0b00 => {
                    if passed {
                        a
                    } else {
                        b
                    }
                }
                0b01 => {
                    if passed {
                        a
                    } else {
                        b.wrapping_add(1)
                    }
                }
                0b10 => {
                    if passed {
                        a
                    } else {
                        !b
                    }
                }
                _ => {
                    if passed {
                        a
                    } else {
                        b.wrapping_neg()
                    }
                }
            };
            cpu.set_gpr(rd, if is64 { res } else { res as u32 as u64 });
        }
        0b11010110 => {
            if insn >> 30 & 1 == 0 {
                // 2-source: UDIV / SDIV / LSLV / LSRV / ASRV / RORV
                let opcode = bits(insn, 15, 10);
                let res = match opcode {
                    0b000010 => {
                        // UDIV
                        if is64 {
                            if b == 0 {
                                0
                            } else {
                                a / b
                            }
                        } else if b as u32 == 0 {
                            0
                        } else {
                            (a as u32 / b as u32) as u64
                        }
                    }
                    0b000011 => {
                        // SDIV
                        if is64 {
                            if b == 0 {
                                0
                            } else {
                                ((a as i64) / (b as i64)) as u64
                            }
                        } else if b as u32 == 0 {
                            0
                        } else {
                            ((a as u32 as i32) / (b as u32 as i32)) as u32 as u64
                        }
                    }
                    0b001000 => shift_reg(a, 0, b as u32, is64), // LSLV
                    0b001001 => shift_reg(a, 1, b as u32, is64), // LSRV
                    0b001010 => shift_reg(a, 2, b as u32, is64), // ASRV
                    0b001011 => shift_reg(a, 3, b as u32, is64), // RORV
                    _ => {
                        return StepResult::Exception(crate::Exception {
                            class: crate::ec::UNKNOWN,
                            iss: insn & 0x01ff_ffff,
                            elr: cpu.pc.wrapping_sub(4),
                            target_el: 1,
                        })
                    }
                };
                cpu.set_gpr(rd, if is64 { res } else { res as u32 as u64 });
            } else {
                // 1-source: RBIT / REV16 / REV32 / REV / CLZ / CLS
                let opcode = bits(insn, 15, 10);
                let res = if is64 {
                    match opcode {
                        0b000000 => a.reverse_bits(),
                        0b000001 => {
                            // REV16
                            let mut r = 0u64;
                            for i in 0..4 {
                                let half = (a >> (16 * i)) & 0xffff;
                                r |= (half & 0xff) << (16 * i + 8) | (half >> 8) << (16 * i);
                            }
                            r
                        }
                        0b000010 => {
                            // REV32
                            let lo = (a as u32).swap_bytes() as u64;
                            let hi = ((a >> 32) as u32).swap_bytes() as u64;
                            lo | (hi << 32)
                        }
                        0b000011 => a.swap_bytes(),
                        0b000100 => a.leading_zeros() as u64,
                        0b000101 => {
                            // CLS
                            let msb = (a as i64) < 0;
                            if msb {
                                (!a).leading_zeros() as u64
                            } else {
                                a.leading_zeros() as u64
                            }
                        }
                        _ => {
                            return StepResult::Exception(crate::Exception {
                                class: crate::ec::UNKNOWN,
                                iss: insn & 0x01ff_ffff,
                                elr: cpu.pc.wrapping_sub(4),
                                target_el: 1,
                            })
                        }
                    }
                } else {
                    let a32 = a as u32;
                    match opcode {
                        0b000000 => a32.reverse_bits() as u64,
                        0b000001 => {
                            let mut r = 0u32;
                            for i in 0..2 {
                                let half = (a32 >> (16 * i)) & 0xffff;
                                r |= (half & 0xff) << (16 * i + 8) | (half >> 8) << (16 * i);
                            }
                            r as u64
                        }
                        0b000010 => a32 as u64, // REV32 on W is NOP-ish (encoding reserved)
                        0b000011 => a32.swap_bytes() as u64,
                        0b000100 => a32.leading_zeros() as u64,
                        0b000101 => {
                            let msb = (a32 as i32) < 0;
                            if msb {
                                (!a32).leading_zeros() as u64
                            } else {
                                a32.leading_zeros() as u64
                            }
                        }
                        _ => {
                            return StepResult::Exception(crate::Exception {
                                class: crate::ec::UNKNOWN,
                                iss: insn & 0x01ff_ffff,
                                elr: cpu.pc.wrapping_sub(4),
                                target_el: 1,
                            })
                        }
                    }
                };
                cpu.set_gpr(rd, if is64 { res } else { res as u32 as u64 });
            }
        }
        0b11011000 => {
            // MADD / MSUB
            let ra = bits(insn, 14, 10);
            let o0 = insn >> 15 & 1;
            let acc = cpu.gpr(ra);
            let prod = if is64 {
                b.wrapping_mul(cpu.gpr(rn))
            } else {
                (b as u32 as u64).wrapping_mul(a as u32 as u64) as u32 as u64
            };
            let _ = a;
            let res = if o0 == 0 {
                if is64 {
                    acc.wrapping_add(prod)
                } else {
                    (acc as u32).wrapping_add(prod as u32) as u64
                }
            } else if is64 {
                acc.wrapping_sub(prod)
            } else {
                (acc as u32).wrapping_sub(prod as u32) as u64
            };
            cpu.set_gpr(rd, if is64 { res } else { res as u32 as u64 });
        }
        _ => {
            return StepResult::Exception(crate::Exception {
                class: crate::ec::UNKNOWN,
                iss: insn & 0x01ff_ffff,
                elr: cpu.pc.wrapping_sub(4),
                target_el: 1,
            })
        }
    }
    StepResult::Continue
}

// ---------------------------------------------------------------------------
// group 1100: load/store register & immediate & literal
// ---------------------------------------------------------------------------

fn exec_load_store(cpu: &mut Cpu, bus: &mut dyn Bus, insn: u32, insn_addr: u64) -> StepResult {
    let size = bits(insn, 31, 30);
    let opc = bits(insn, 23, 22);
    let rt = bits(insn, 4, 0);
    let memsize = MemSize::from_log2(size).unwrap();

    // PRFM (prefetch, literal or address forms): hint only
    if opc == 0b10 && size == 0b11 {
        return StepResult::Continue;
    }

    // literal
    if bits(insn, 29, 24) == 0b011000 {
        let imm19 = bits(insn, 23, 5);
        let addr = insn_addr.wrapping_add(sxt((imm19 as u64) << 2, 21));
        return do_load(cpu, bus, addr, memsize, size, opc, rt, insn_addr);
    }

    let rn = bits(insn, 9, 5);
    let base = cpu.gpr_sp(rn);

    // LSE atomics (SWP / LDADD-family): size 111 000 A R 1 Rs op 00 Rn Rt
    if bits(insn, 29, 24) == 0b111000 && bits(insn, 21, 21) == 1 && bits(insn, 11, 10) == 0b00 {
        return exec_atomic(cpu, bus, insn, insn_addr);
    }

    // address + optional writeback
    let (addr, writeback) = if bits(insn, 25, 24) == 0b01 {
        // unsigned scaled immediate
        let imm12 = bits(insn, 21, 10) as u64;
        (base.wrapping_add(imm12 << size), None)
    } else if bits(insn, 21, 21) == 1 && bits(insn, 11, 10) == 0b10 {
        // register offset
        let rm = bits(insn, 20, 16);
        let option = bits(insn, 15, 13);
        let s = bits(insn, 12, 12);
        let shift = if s != 0 { size } else { 0 };
        let off = extend_val(cpu.gpr(rm), option, shift);
        (base.wrapping_add(off), None)
    } else {
        // imm9: unscaled / post-index / pre-index / unprivileged
        let imm9 = sxt(bits(insn, 20, 12) as u64, 9);
        match bits(insn, 11, 10) {
            0b00 | 0b10 => (base.wrapping_add(imm9), None), // LDUR/STUR, LDTR/STTR
            0b01 => (base, Some(base.wrapping_add(imm9))),  // post-index
            _ => (base.wrapping_add(imm9), Some(base.wrapping_add(imm9))), // pre-index
        }
    };

    let res = if opc == 0 {
        // store
        let val = cpu.gpr(rt);
        if let Err(f) = cpu.store(bus, addr, memsize, val) {
            return cpu.raise_fault(f, insn_addr);
        }
        StepResult::Continue
    } else {
        do_load(cpu, bus, addr, memsize, size, opc, rt, insn_addr)
    };

    if let Some(wb) = writeback {
        cpu.set_gpr_sp(rn, wb);
    }
    res
}

/// Common load completion: extend and write back to Rt.
fn do_load(
    cpu: &mut Cpu,
    bus: &mut dyn Bus,
    addr: u64,
    memsize: MemSize,
    size: u32,
    opc: u32,
    rt: u32,
    insn_addr: u64,
) -> StepResult {
    let raw = match cpu.load(bus, addr, memsize) {
        Ok(v) => v,
        Err(f) => return cpu.raise_fault(f, insn_addr),
    };
    match opc {
        0b01 => {
            // zero-extending load
            if size == 3 {
                cpu.set_gpr(rt, raw);
            } else {
                cpu.set_gpr_w(rt, raw as u32);
            }
        }
        0b10 => {
            // sign-extend to 64
            let v = sxt(raw, size * 8 + 8);
            cpu.set_gpr(rt, v);
        }
        0b11 => {
            // sign-extend to 32
            let v = sxt(raw, size * 8 + 8) as u32;
            cpu.set_gpr_w(rt, v);
        }
        _ => {}
    }
    StepResult::Continue
}

/// LSE atomic memory operations (ARMv8.1): SWP / LDADD / LDCLR / LDEOR /
/// LDSET / LDSMAX / LDSMIN / LDUMAX / LDUMIN (plus ST-only forms via Rt=31).
fn exec_atomic(cpu: &mut Cpu, bus: &mut dyn Bus, insn: u32, insn_addr: u64) -> StepResult {
    let size = bits(insn, 31, 30);
    if size < 2 {
        return unknown(cpu, insn, insn_addr); // byte/half atomics: later
    }
    let op = bits(insn, 15, 12);
    let rs = bits(insn, 20, 16);
    let rt = bits(insn, 4, 0);
    let rn = bits(insn, 9, 5);
    let addr = cpu.gpr_sp(rn);
    let memsize = MemSize::from_log2(size).unwrap();
    let src = cpu.gpr(rs);
    let old = match cpu.load(bus, addr, memsize) {
        Ok(v) => v,
        Err(f) => return cpu.raise_fault(f, insn_addr),
    };
    let w = if size == 3 { old } else { old as u32 as u64 };
    let s = if size == 3 { src } else { src as u32 as u64 };
    let new = match op {
        0b0000 => w.wrapping_add(s), // LDADD
        0b0001 => w & !s,            // LDCLR
        0b0010 => w ^ s,             // LDEOR
        0b0011 => w | s,             // LDSET
        0b0100 | 0b0101 => {
            // LDSMAX / LDSMIN (signed at the access width)
            let (a, b) = if size == 3 {
                (w as i64, s as i64)
            } else {
                (w as u32 as i32 as i64, s as u32 as i32 as i64)
            };
            (if op == 4 { a.max(b) } else { a.min(b) }) as u64
        }
        0b0110 | 0b0111 => {
            // LDUMAX / LDUMIN
            if op == 6 { w.max(s) } else { w.min(s) }
        }
        0b1000 => s, // SWP
        _ => return unknown(cpu, insn, insn_addr),
    };
    if let Err(f) = cpu.store(bus, addr, memsize, new) {
        return cpu.raise_fault(f, insn_addr);
    }
    if size == 3 {
        cpu.set_gpr(rt, old);
    } else {
        cpu.set_gpr_w(rt, old as u32);
    }
    StepResult::Continue
}

// ---------------------------------------------------------------------------
// group 0100: load/store pair + exclusives + load-acquire/store-release
// ---------------------------------------------------------------------------

fn exec_load_store_pair_exclusive(
    cpu: &mut Cpu,
    bus: &mut dyn Bus,
    insn: u32,
    insn_addr: u64,
) -> StepResult {
    let top = bits(insn, 29, 27);
    match top {
        0b101 => {
            // load/store pair (opc 00 = 32-bit, 01 = LDPSW, 10 = 64-bit)
            let opc = bits(insn, 31, 30);
            let l = bits(insn, 22, 22);
            let mode = bits(insn, 25, 23);
            let imm7 = sxt(bits(insn, 21, 15) as u64, 7);
            let scale = if opc == 0b10 { 3u32 } else { 2u32 };
            let offset = imm7 << scale;
            let rt = bits(insn, 4, 0);
            let rt2 = bits(insn, 14, 10);
            let rn = bits(insn, 9, 5);
            let base = cpu.gpr_sp(rn);

            let (addr, writeback) = match mode {
                0b001 => (base, Some(base.wrapping_add(offset))), // post-index
                0b011 => (base.wrapping_add(offset), Some(base.wrapping_add(offset))), // pre
                _ => (base.wrapping_add(offset), None),           // signed offset
            };

            let elem = if opc == 0b10 {
                MemSize::B8
            } else {
                MemSize::B4
            };
            let step = elem.bytes();

            let result = if l != 0 {
                // loads
                let raw1 = match cpu.load(bus, addr, elem) {
                    Ok(v) => v,
                    Err(f) => return cpu.raise_fault(f, insn_addr),
                };
                let raw2 = match cpu.load(bus, addr.wrapping_add(step), elem) {
                    Ok(v) => v,
                    Err(f) => return cpu.raise_fault(f, insn_addr),
                };
                if opc == 0b10 {
                    cpu.set_gpr(rt, raw1);
                    cpu.set_gpr(rt2, raw2);
                } else if opc == 0b01 {
                    // LDPSW
                    cpu.set_gpr(rt, sxt(raw1, 32));
                    cpu.set_gpr(rt2, sxt(raw2, 32));
                } else {
                    cpu.set_gpr_w(rt, raw1 as u32);
                    cpu.set_gpr_w(rt2, raw2 as u32);
                }
                StepResult::Continue
            } else {
                // stores
                let v1 = cpu.gpr(rt);
                let v2 = cpu.gpr(rt2);
                if let Err(f) = cpu.store(bus, addr, elem, v1) {
                    return cpu.raise_fault(f, insn_addr);
                }
                if let Err(f) = cpu.store(bus, addr.wrapping_add(step), elem, v2) {
                    return cpu.raise_fault(f, insn_addr);
                }
                StepResult::Continue
            };

            if let Some(wb) = writeback {
                cpu.set_gpr_sp(rn, wb);
            }
            result
        }
        0b001 => {
            // exclusive / load-acquire / store-release / pair-exclusive / CAS
            let size = bits(insn, 31, 30);
            let l = bits(insn, 22, 22);
            let o1 = bits(insn, 23, 23);
            let o2 = bits(insn, 21, 21);
            let o0 = insn >> 15 & 1;
            let rn = bits(insn, 9, 5);
            let rt = bits(insn, 4, 0);
            let addr = cpu.gpr_sp(rn);
            let memsize = MemSize::from_log2(size).unwrap();

            if o2 == 0 {
                // single-register exclusive / ordered
                if o1 == 1 {
                    // LDAR / STLR (and LDAPR when o0=1) — plain access here
                    if l != 0 {
                        let raw = match cpu.load(bus, addr, memsize) {
                            Ok(v) => v,
                            Err(f) => return cpu.raise_fault(f, insn_addr),
                        };
                        if size == 3 {
                            cpu.set_gpr(rt, raw);
                        } else {
                            cpu.set_gpr_w(rt, raw as u32);
                        }
                    } else {
                        let val = cpu.gpr(rt);
                        if let Err(f) = cpu.store(bus, addr, memsize, val) {
                            return cpu.raise_fault(f, insn_addr);
                        }
                    }
                    return StepResult::Continue;
                }
                if l != 0 {
                    // LDXR / LDAXR
                    let raw = match cpu.load(bus, addr, memsize) {
                        Ok(v) => v,
                        Err(f) => return cpu.raise_fault(f, insn_addr),
                    };
                    cpu.exclusive = Some(addr);
                    if size == 3 {
                        cpu.set_gpr(rt, raw);
                    } else {
                        cpu.set_gpr_w(rt, raw as u32);
                    }
                } else {
                    // STXR / STLXR: Rs (bits 20:16) = status, Rt = value
                    let rs = bits(insn, 20, 16);
                    let val = cpu.gpr(rt);
                    let ok = cpu.exclusive == Some(addr);
                    if ok {
                        if let Err(f) = cpu.store(bus, addr, memsize, val) {
                            return cpu.raise_fault(f, insn_addr);
                        }
                        cpu.exclusive = None;
                    }
                    cpu.set_gpr_w(rs, if ok { 0 } else { 1 });
                }
                let _ = o0;
                return StepResult::Continue;
            }

            // o2 == 1. Classification: bit23=1 -> single CAS; else bit31=1 ->
            // pair exclusives (LDXP/STXP); else CASP (unimplemented).
            if o1 == 1 {
                // CAS / CASA / CASL / CASAL: Xs (Rs) = expected + result,
                // Xt (Rt) = desired value.
                let rs = bits(insn, 20, 16);
                let expected = cpu.gpr(rs);
                let desired = cpu.gpr(rt);
                let old = match cpu.load(bus, addr, memsize) {
                    Ok(v) => v,
                    Err(f) => return cpu.raise_fault(f, insn_addr),
                };
                let old_cmp = if size == 3 { old } else { old as u32 as u64 };
                if old_cmp == expected {
                    if let Err(f) = cpu.store(bus, addr, memsize, desired) {
                        return cpu.raise_fault(f, insn_addr);
                    }
                    cpu.exclusive = None;
                }
                if size == 3 {
                    cpu.set_gpr(rs, old);
                } else {
                    cpu.set_gpr_w(rs, old as u32);
                }
                let _ = o0;
                return StepResult::Continue;
            }

            if insn >> 31 & 1 != 0 {
                // LDXP / LDAXP / STXP / STLXP (bit31=1 distinguishes from CASP)
                let elem = if insn >> 30 & 1 != 0 {
                    MemSize::B8
                } else {
                    MemSize::B4
                };
                if l != 0 {
                    // LDXP: Rt2 = bits 20:16, Rt = bits 4:0
                    let rt2 = bits(insn, 20, 16);
                    let raw1 = match cpu.load(bus, addr, elem) {
                        Ok(v) => v,
                        Err(f) => return cpu.raise_fault(f, insn_addr),
                    };
                    let raw2 = match cpu.load(bus, addr.wrapping_add(elem.bytes()), elem) {
                        Ok(v) => v,
                        Err(f) => return cpu.raise_fault(f, insn_addr),
                    };
                    cpu.exclusive = Some(addr);
                    if elem == MemSize::B8 {
                        cpu.set_gpr(rt, raw1);
                        cpu.set_gpr(rt2, raw2);
                    } else {
                        cpu.set_gpr_w(rt, raw1 as u32);
                        cpu.set_gpr_w(rt2, raw2 as u32);
                    }
                } else {
                    // STXP: Rs = bits 20:16 (status), Rt2 = 14:10, Rt = 4:0
                    let rs = bits(insn, 20, 16);
                    let rt2 = bits(insn, 14, 10);
                    let v1 = cpu.gpr(rt);
                    let v2 = cpu.gpr(rt2);
                    let ok = cpu.exclusive == Some(addr);
                    if ok {
                        if let Err(f) = cpu.store(bus, addr, elem, v1) {
                            return cpu.raise_fault(f, insn_addr);
                        }
                        if let Err(f) = cpu.store(bus, addr.wrapping_add(elem.bytes()), elem, v2) {
                            return cpu.raise_fault(f, insn_addr);
                        }
                        cpu.exclusive = None;
                    }
                    cpu.set_gpr_w(rs, if ok { 0 } else { 1 });
                }
                let _ = o0;
                return StepResult::Continue;
            }

            // CASP and friends: not implemented yet
            unknown(cpu, insn, insn_addr)
        }
        _ => unknown(cpu, insn, insn_addr),
    }
}

// ---------------------------------------------------------------------------
// group 1010: branches, exceptions, system
// ---------------------------------------------------------------------------

fn exec_branch_exception_system(
    cpu: &mut Cpu,
    bus: &mut dyn Bus,
    insn: u32,
    insn_addr: u64,
) -> StepResult {
    // B / BL (bits 31:26 select; the imm26 overlaps the group field)
    match (insn >> 26) & 0x3F {
        0b000101 => {
            let imm = sxt((bits(insn, 25, 0) as u64) << 2, 28);
            cpu.pc = insn_addr.wrapping_add(imm);
            return StepResult::Continue;
        }
        0b100101 => {
            let imm = sxt((bits(insn, 25, 0) as u64) << 2, 28);
            cpu.set_gpr(30, insn_addr.wrapping_add(4));
            cpu.pc = insn_addr.wrapping_add(imm);
            return StepResult::Continue;
        }
        _ => {}
    }

    // B.cond: 0101 0100 imm19 0 cond
    if insn & 0xFF00_0010 == 0x5400_0000 {
        let cond = insn & 0xF;
        let imm = sxt((bits(insn, 23, 5) as u64) << 2, 21);
        if cond_passed(cpu, cond) {
            cpu.pc = insn_addr.wrapping_add(imm);
        }
        return StepResult::Continue;
    }

    // CBZ / CBNZ
    if insn & 0x7E00_0000 == 0x3400_0000 {
        let is64 = insn >> 31 != 0;
        let op = insn >> 24 & 1;
        let imm = sxt((bits(insn, 23, 5) as u64) << 2, 21);
        let rt = bits(insn, 4, 0);
        let val = cpu.gpr(rt);
        let zero = if is64 { val == 0 } else { val as u32 == 0 };
        let take = if op == 0 { zero } else { !zero };
        if take {
            cpu.pc = insn_addr.wrapping_add(imm);
        }
        return StepResult::Continue;
    }

    // TBZ / TBNZ
    if insn & 0x7E00_0000 == 0x3600_0000 {
        let b5 = insn >> 31 & 1;
        let op = insn >> 24 & 1;
        let b40 = bits(insn, 23, 19);
        let imm = sxt((bits(insn, 18, 5) as u64) << 2, 16);
        let rt = bits(insn, 4, 0);
        let bit = (b5 << 5) | b40;
        let set = (cpu.gpr(rt) >> bit) & 1 != 0;
        let take = if op == 0 { !set } else { set };
        if take {
            cpu.pc = insn_addr.wrapping_add(imm);
        }
        return StepResult::Continue;
    }

    // exception generating (0b11010100 .... ....): bits 23:21 = opc, 4:0 = LL
    if insn & 0xFF00_0000 == 0xD400_0000 {
        let imm16 = bits(insn, 20, 5) as u32;
        let kind = (insn >> 21) & 0x7;
        let ll = insn & 0x1F;
        match (kind, ll) {
            (0b000, 0b00001) => {
                // SVC
                return cpu.raise_sync(crate::ec::SVC_A64, imm16, insn_addr);
            }
            (0b001, 0b00000) => {
                // BRK
                return cpu.raise_sync(crate::ec::BRK_A64, imm16, insn_addr);
            }
            (0b010, 0b00000) => {
                // HLT — treated as a machine halt request.
                return StepResult::Halt;
            }
            (0b000, 0b00010) => {
                // HVC — PSCI conduit or HVC exception
                return exec_psci_or(cpu, insn_addr, crate::ec::HVC_A64, imm16);
            }
            (0b000, 0b00011) => {
                // SMC — PSCI conduit or SMC exception
                return exec_psci_or(cpu, insn_addr, crate::ec::SMC_A64, imm16);
            }
            _ => return cpu.raise_sync(crate::ec::UNKNOWN, insn & 0x01ff_ffff, insn_addr),
        }
    }

    // system (MRS / MSR / SYS / hints / barriers / MSR-imm)
    if (insn >> 22) & 0x3FF == 0b1101_0101_00 {
        return exec_system(cpu, bus, insn, insn_addr);
    }

    // unconditional branch (register): BR / BLR / RET / ERET
    exec_branch_register(cpu, insn)
}

/// Advance the shared counter so idle loops make progress: jump straight to
/// the earliest enabled timer deadline (CNTP or CNTV), else a small batch.
fn exec_wfi(cpu: &mut Cpu) {
    use std::sync::atomic::Ordering;
    let counter = cpu.sysregs.counter.clone();
    let now = counter.load(Ordering::Relaxed);
    let mut advance: Option<u64> = None;
    {
        let t = cpu.sysregs.timer.lock().unwrap();
        for (enabled, cval) in [(t.ctl & 1 != 0, t.cval), (t.vctl & 1 != 0, t.vcval)] {
            if enabled && cval > now {
                advance = Some(match advance {
                    Some(a) => a.min(cval - now),
                    None => cval - now,
                });
            }
        }
    }
    counter.fetch_add(advance.unwrap_or(1024), Ordering::Relaxed);
}

/// PSCI over the HVC/SMC conduits (arm,psci-0.2 style). Handles the call when
/// X0 holds a PSCI function ID; otherwise raises the conduit exception.
fn exec_psci_or(cpu: &mut Cpu, insn_addr: u64, class: u16, imm16: u32) -> StepResult {
    // Function IDs (SMC32 space; SMC64 variants alias at 0xC400_xxxx).
    const PSCI_VERSION: u64 = 0x8400_0000;
    const PSCI_CPU_SUSPEND: u64 = 0x8400_0001;
    const PSCI_CPU_OFF: u64 = 0x8400_0002;
    const PSCI_CPU_ON: u64 = 0x8400_0003;
    const PSCI_AFFINITY_INFO: u64 = 0x8400_0004;
    const PSCI_SYSTEM_OFF: u64 = 0x8400_0008;
    const PSCI_SYSTEM_RESET: u64 = 0x8400_0009;
    const PSCI_FEATURES: u64 = 0x8400_000A;
    const SUCCESS: u64 = 0;
    const NOT_SUPPORTED: u64 = 0xFFFF_FFFF; // -1
    const ALREADY_ON: u64 = 0xFFFF_FFFC; // -4

    let fn_id = cpu.gpr(0);
    let fn32 = fn_id & 0xFFFF_FFFF;
    let is_psci = fn_id & 0xFFFF_0000 == 0x8400_0000 || fn_id & 0xFFFF_0000 == 0xC400_0000;
    if !is_psci {
        return cpu.raise_sync(class, imm16, insn_addr);
    }
    match fn32 {
        PSCI_VERSION => {
            cpu.set_gpr(0, 0x0001_0001); // PSCI 1.1
            StepResult::Continue
        }
        PSCI_CPU_SUSPEND => {
            exec_wfi(cpu);
            cpu.set_gpr(0, SUCCESS);
            StepResult::Continue
        }
        PSCI_CPU_OFF => StepResult::Halt,
        PSCI_CPU_ON => {
            // single core: CPU 0 is always on
            cpu.set_gpr(0, ALREADY_ON);
            StepResult::Continue
        }
        PSCI_AFFINITY_INFO => {
            cpu.set_gpr(0, SUCCESS); // ON
            StepResult::Continue
        }
        PSCI_SYSTEM_OFF | PSCI_SYSTEM_RESET => StepResult::Halt,
        PSCI_FEATURES => {
            cpu.set_gpr(0, NOT_SUPPORTED); // nothing optional is advertised
            StepResult::Continue
        }
        _ => {
            cpu.set_gpr(0, NOT_SUPPORTED);
            StepResult::Continue
        }
    }
}

fn exec_system(cpu: &mut Cpu, bus: &mut dyn Bus, insn: u32, _insn_addr: u64) -> StepResult {
    let op0 = (insn >> 19) & 3;
    let op1 = (insn >> 16) & 7;
    let crn = (insn >> 12) & 0xF;
    let crm = (insn >> 8) & 0xF;
    let op2 = (insn >> 5) & 7;
    let rt = insn & 0x1F;

    match op0 {
        0 => {
            match crn {
                2 => {
                    // HINT space: NOP / YIELD / WFE / SEV / SEVL are NOPs.
                    // WFI (CRm=0, op2=3) idles time forward so pending timer
                    // interrupts can be delivered.
                    if crm == 0 && op2 == 3 {
                        exec_wfi(cpu);
                    }
                }
                3 => {
                    // CLREX / DSB / DMB / ISB / SB
                    if op2 == 2 {
                        cpu.exclusive = None; // CLREX (any CRm)
                    }
                    // barriers: semantics are invisible to a single-core interpreter
                }
                4 => {
                    // MSR (immediate) — PSTATE fields
                    if rt == 0x1F {
                        // PSTATE writes are selected by (op1, op2):
                        //   (000, 011) SPSel, (011, 110) DAIFSet,
                        //   (011, 111) DAIFClr — (000, 100/101) PAN/UAO: NOP.
                        match (op1, op2) {
                            (0b000, 0b011) => {
                                // SPSel: bit 0 of imm4 selects SP_ELx vs SP_EL0
                                let spsel = crm & 1;
                                let el = cpu.el as usize;
                                if spsel == 0 {
                                    cpu.sp_el[el] = cpu.sp;
                                    cpu.sp = cpu.sp_el[0];
                                } else {
                                    cpu.sp_el[0] = cpu.sp;
                                    cpu.sp = cpu.sp_el[el];
                                }
                            }
                            (0b011, 0b110) => {
                                // DAIFSet
                                let mask = ((crm & 0xF) as u64) << 6;
                                cpu.pstate |= mask;
                            }
                            (0b011, 0b111) => {
                                // DAIFClr
                                let mask = ((crm & 0xF) as u64) << 6;
                                cpu.pstate &= !mask;
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        1 => {
            // SYS: cache / TLB maintenance. Only DC ZVA does visible work.
            if op1 == 3 && crn == 7 && crm == 4 && op2 == 1 {
                // DC ZVA: zero one cache block at Xn (we model 64-byte blocks)
                let addr = cpu.gpr_sp(rt);
                let block = 64u64;
                let aligned = addr & !(block - 1);
                for off in (0..block).step_by(8) {
                    let _ = cpu.store(bus, aligned.wrapping_add(off), MemSize::B8, 0);
                }
            } else if crn == 7 {
                // TLBI variants (VMALLE1, VAE1, ASIDE1, ...) — flush the TLB
                cpu.mmu.invalidate_all();
            }
            // IC IALLU, AT*: NOP in this model
        }
        _ => {
            // MRS / MSR (register)
            let key: sysreg::SysRegKey = (op0 as u8, op1 as u8, crn as u8, crm as u8, op2 as u8);
            let is_read = (insn >> 21) & 1 != 0;
            if is_read {
                let val = match key {
                    sysreg::keys::NZCV => cpu.pstate & 0xF000_0000,
                    sysreg::keys::DAIF => cpu.pstate & 0x3C0,
                    sysreg::keys::CURRENT_EL => (cpu.el as u64) << 2,
                    sysreg::keys::SP_EL0 => cpu.sp_el[0],
                    _ => cpu.sysregs.read(key),
                };
                cpu.set_gpr(rt, val);
            } else {
                let val = cpu.gpr(rt);
                match key {
                    sysreg::keys::NZCV => {
                        cpu.pstate = (cpu.pstate & !0xF000_0000) | (val & 0xF000_0000);
                    }
                    sysreg::keys::DAIF => {
                        cpu.pstate = (cpu.pstate & !0x3C0) | (val & 0x3C0);
                    }
                    sysreg::keys::SP_EL0 => cpu.sp_el[0] = val,
                    _ => {
                        cpu.sysregs.write(key, val);
                        // translation-state changes must invalidate the TLB
                        if key == sysreg::keys::TTBR0_EL1
                            || key == sysreg::keys::TTBR1_EL1
                            || key == sysreg::keys::TCR_EL1
                            || key == sysreg::keys::SCTLR_EL1
                        {
                            cpu.mmu.invalidate_all();
                        }
                    }
                }
            }
        }
    }
    StepResult::Continue
}

// ---------------------------------------------------------------------------
// group 1011: unconditional branch (register)
// ---------------------------------------------------------------------------

fn exec_branch_register(cpu: &mut Cpu, insn: u32) -> StepResult {
    let rn = bits(insn, 9, 5);
    let target = cpu.gpr(rn);
    if insn & 0xFFFF_FC1F == 0xD61F_0000 {
        // BR
        cpu.pc = target;
    } else if insn & 0xFFFF_FC1F == 0xD63F_0000 {
        // BLR
        cpu.set_gpr(30, cpu.pc); // pc already points at the next instruction
        cpu.pc = target;
    } else if insn & 0xFFFF_FC1F == 0xD65F_0000 {
        // RET
        cpu.pc = target;
    } else if insn & 0xFFFF_FFFF == 0xD69F_03E0 {
        // ERET: return from exception
        let spsr = cpu.sysregs.spsr_el1();
        let elr = cpu.sysregs.elr_el1();
        cpu.pstate = spsr & 0xffff_ffff;
        cpu.el = ((spsr >> 2) & 3) as u8;
        cpu.pc = elr;
    } else {
        return unknown(cpu, insn, cpu.pc.wrapping_sub(4));
    }
    StepResult::Continue
}

// ---------------------------------------------------------------------------
// groups 0110 / 1110 / 1111: SIMD & FP
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fmt {
    H,
    S,
    D,
}

/// FP element size from the type field (bits 23:22): 00=S 01=D 11=H.
fn fmt_of(insn: u32) -> Option<Fmt> {
    match bits(insn, 23, 22) {
        0 => Some(Fmt::S),
        1 => Some(Fmt::D),
        3 => Some(Fmt::H),
        _ => None,
    }
}

/// Raw element bits (zero-extended) at the given format.
fn fp_get(cpu: &Cpu, fmt: Fmt, i: u32) -> u64 {
    match fmt {
        Fmt::H => (cpu.vreg(i) as u16) as u64,
        Fmt::S => (cpu.vreg(i) as u32) as u64,
        Fmt::D => cpu.vreg(i) as u64,
    }
}

/// Write an element, zeroing the rest of the V register (scalar semantics).
fn fp_set(cpu: &mut Cpu, fmt: Fmt, i: u32, raw: u64) {
    cpu.set_vreg(i, raw as u128);
    let _ = fmt;
}

/// Interpret raw element bits as f64 (H/S widen).
fn fp_val(fmt: Fmt, raw: u64) -> f64 {
    match fmt {
        Fmt::H => fp::f16_to_f32(raw as u16) as f64,
        Fmt::S => f32::from_bits(raw as u32) as f64,
        Fmt::D => f64::from_bits(raw),
    }
}

/// Round an f64 into the element format's raw bits.
fn fp_raw(fmt: Fmt, v: f64) -> u64 {
    match fmt {
        Fmt::H => fp::f32_to_f16(v as f32) as u64,
        Fmt::S => (v as f32).to_bits() as u64,
        Fmt::D => v.to_bits(),
    }
}

/// Binary FP op at native width (single rounding).
fn fp_binop(fmt: Fmt, op: u8, a: u64, b: u64) -> u64 {
    macro_rules! w2 {
        ($t:ty, $from:expr, $to:expr) => {{
            let from = $from;
            let to = $to;
            let x: $t = from(a);
            let y: $t = from(b);
            let nan_pick = |p: $t, q: $t| if p.is_nan() { p } else { q };
            let r: $t = match op {
                0 => x * y,       // FMUL
                1 => x / y,       // FDIV
                2 => x + y,       // FADD
                3 => x - y,       // FSUB
                4 => {
                    if x.is_nan() || y.is_nan() {
                        nan_pick(x, y)
                    } else if x > y {
                        x
                    } else {
                        y
                    }
                } // FMAX
                5 => {
                    if x.is_nan() || y.is_nan() {
                        nan_pick(x, y)
                    } else if x < y {
                        x
                    } else {
                        y
                    }
                } // FMIN
                6 => {
                    if x.is_nan() && y.is_nan() {
                        x
                    } else if y.is_nan() || x > y {
                        x
                    } else {
                        y
                    }
                } // FMAXNM
                7 => {
                    if x.is_nan() && y.is_nan() {
                        x
                    } else if y.is_nan() || x < y {
                        x
                    } else {
                        y
                    }
                } // FMINNM
                8 => -(x * y), // FNMUL
                _ => x,
            };
            to(r)
        }};
    }
    match fmt {
        Fmt::S => w2!(
            f32,
            |v: u64| f32::from_bits(v as u32),
            |v: f32| v.to_bits() as u64
        ),
        Fmt::D => w2!(f64, f64::from_bits, f64::to_bits),
        Fmt::H => w2!(
            f32,
            |v: u64| fp::f16_to_f32(v as u16),
            |v: f32| fp::f32_to_f16(v) as u64
        ),
    }
}

/// Unary FP op at native width. `op`: 0 copy, 1 abs, 2 neg, 3 sqrt,
/// 4..10 rint (N/P/M/Z/A/X/I).
fn fp_unop(fmt: Fmt, op: u8, a: u64) -> u64 {
    macro_rules! w1 {
        ($t:ty, $from:expr, $to:expr) => {{
            let from = $from;
            let to = $to;
            let x: $t = from(a);
            let r: $t = match op {
                0 => x,
                1 => x.abs(),
                2 => -x,
                3 => x.sqrt(),
                4 => x.round_ties_even(),
                5 => x.ceil(),
                6 => x.floor(),
                7 => x.trunc(),
                8 => x.round(),
                _ => x.round_ties_even(),
            };
            to(r)
        }};
    }
    match fmt {
        Fmt::S => w1!(
            f32,
            |v: u64| f32::from_bits(v as u32),
            |v: f32| v.to_bits() as u64
        ),
        Fmt::D => w1!(f64, f64::from_bits, f64::to_bits),
        Fmt::H => w1!(
            f32,
            |v: u64| fp::f16_to_f32(v as u16),
            |v: f32| fp::f32_to_f16(v) as u64
        ),
    }
}

/// FP fused multiply-add family. `negate_product` (M): negate the whole
/// result; `negate_c` (o0): subtract Ra instead of adding.
///   FMADD a*b+c   FMSUB a*b-c   FNMADD -(a*b+c)   FNMSUB -(a*b-c)
fn fp_madd(fmt: Fmt, a: u64, b: u64, c: u64, negate_product: bool, negate_c: bool) -> u64 {
    macro_rules! wm {
        ($t:ty, $from:expr, $to:expr) => {{
            let from = $from;
            let to = $to;
            let x: $t = from(a);
            let y: $t = from(b);
            let z: $t = from(c);
            let z = if negate_c { -z } else { z };
            let r = x.mul_add(y, z);
            to(if negate_product { -r } else { r })
        }};
    }
    match fmt {
        Fmt::S => wm!(
            f32,
            |v: u64| f32::from_bits(v as u32),
            |v: f32| v.to_bits() as u64
        ),
        Fmt::D => wm!(f64, f64::from_bits, f64::to_bits),
        Fmt::H => wm!(
            f32,
            |v: u64| fp::f16_to_f32(v as u16),
            |v: f32| fp::f32_to_f16(v) as u64
        ),
    }
}

/// FP compare: sets NZCV (N=0, Z=eq, C=1 ordered-less-or-equal, V=unordered).
fn fp_compare(cpu: &mut Cpu, fmt: Fmt, a: u64, b: u64, signal: bool) {
    let x = fp_val(fmt, a);
    let y = fp_val(fmt, b);
    if x.is_nan() || y.is_nan() {
        // unordered -> NZCV = 0011
        cpu.pstate = (cpu.pstate & !0xF000_0000) | fp::nzcv_bits(false, false, true, true);
        if signal {
            cpu.fpsr |= 1; // IOC
        } else {
            cpu.fpsr |= 1 << 7; // IDC
        }
    } else {
        let (n, z, c, v) = if x == y {
            (false, true, true, false)
        } else if x < y {
            (true, false, false, false)
        } else {
            (false, false, true, false)
        };
        cpu.pstate = (cpu.pstate & !0xF000_0000) | fp::nzcv_bits(n, z, c, v);
    }
}

/// Load `size` bytes (1/2/4/8/16) at `va` into a V-register value.
fn fp_ld(cpu: &mut Cpu, bus: &mut dyn Bus, va: u64, size: u64) -> Result<u128, crate::mmu::Fault> {
    let v = match size {
        1 => cpu.load(bus, va, MemSize::B1)? as u128,
        2 => cpu.load(bus, va, MemSize::B2)? as u128,
        4 => cpu.load(bus, va, MemSize::B4)? as u128,
        8 => cpu.load(bus, va, MemSize::B8)? as u128,
        16 => {
            let lo = cpu.load(bus, va, MemSize::B8)?;
            let hi = cpu.load(bus, va.wrapping_add(8), MemSize::B8)?;
            lo as u128 | ((hi as u128) << 64)
        }
        _ => return Err(crate::mmu::Fault::external(va, crate::mmu::Access::Read)),
    };
    Ok(v)
}

fn fp_st(
    cpu: &mut Cpu,
    bus: &mut dyn Bus,
    va: u64,
    size: u64,
    v: u128,
) -> Result<(), crate::mmu::Fault> {
    match size {
        1 => cpu.store(bus, va, MemSize::B1, v as u64),
        2 => cpu.store(bus, va, MemSize::B2, v as u64),
        4 => cpu.store(bus, va, MemSize::B4, v as u64),
        8 => cpu.store(bus, va, MemSize::B8, v as u64),
        16 => {
            cpu.store(bus, va, MemSize::B8, v as u64)?;
            cpu.store(bus, va.wrapping_add(8), MemSize::B8, (v >> 64) as u64)
        }
        _ => Err(crate::mmu::Fault::external(va, crate::mmu::Access::Write)),
    }
}

/// group 0110: SIMD&FP load/store pair (LDP/STP S/D/Q).
fn exec_fp_pair_ldst(cpu: &mut Cpu, bus: &mut dyn Bus, insn: u32, insn_addr: u64) -> StepResult {
    let elem = match bits(insn, 31, 30) {
        0 => 4u64,
        1 => 8,
        2 => 16,
        _ => return unknown(cpu, insn, insn_addr),
    };
    let l = bits(insn, 22, 22);
    // bits 25:23: 000/010 = offset (000 = non-temporal), 001 = post, 011 = pre
    let mode = bits(insn, 25, 23);
    let imm7 = sxt(bits(insn, 21, 15) as u64, 7).wrapping_mul(elem);
    let rt2 = bits(insn, 14, 10);
    let rn = bits(insn, 9, 5);
    let rt = bits(insn, 4, 0);
    let base = cpu.gpr_sp(rn);
    let (addr, writeback) = match mode {
        0b000 | 0b010 => (base.wrapping_add(imm7), None),
        0b001 => (base, Some(base.wrapping_add(imm7))),
        0b011 => (base.wrapping_add(imm7), Some(base.wrapping_add(imm7))),
        _ => return unknown(cpu, insn, insn_addr),
    };
    let res = if l != 0 {
        let v1 = match fp_ld(cpu, bus, addr, elem) {
            Ok(v) => v,
            Err(f) => return cpu.raise_fault(f, insn_addr),
        };
        let v2 = match fp_ld(cpu, bus, addr.wrapping_add(elem), elem) {
            Ok(v) => v,
            Err(f) => return cpu.raise_fault(f, insn_addr),
        };
        cpu.set_vreg(rt, v1);
        cpu.set_vreg(rt2, v2);
        StepResult::Continue
    } else {
        let v1 = cpu.vreg(rt);
        let v2 = cpu.vreg(rt2);
        if let Err(f) = fp_st(cpu, bus, addr, elem, v1) {
            return cpu.raise_fault(f, insn_addr);
        }
        if let Err(f) = fp_st(cpu, bus, addr.wrapping_add(elem), elem, v2) {
            return cpu.raise_fault(f, insn_addr);
        }
        StepResult::Continue
    };
    if let Some(wb) = writeback {
        cpu.set_gpr_sp(rn, wb);
    }
    res
}

/// group 1110: SIMD&FP load/store single + literal (LDR/STR B/H/S/D/Q).
fn exec_fp_single_ldst(cpu: &mut Cpu, bus: &mut dyn Bus, insn: u32, insn_addr: u64) -> StepResult {
    let rt = bits(insn, 4, 0);

    // LDR (literal): opc 011 100 imm19 — opc selects S(00)/D(01)/Q(10).
    if bits(insn, 29, 24) == 0b011_100 {
        let size = match bits(insn, 31, 30) {
            0 => 4u64,
            1 => 8,
            2 => 16,
            _ => return unknown(cpu, insn, insn_addr),
        };
        let imm = sxt(bits(insn, 23, 5) as u64, 19) << 2;
        let addr = insn_addr.wrapping_add(imm);
        let v = match fp_ld(cpu, bus, addr, size) {
            Ok(v) => v,
            Err(f) => return cpu.raise_fault(f, insn_addr),
        };
        cpu.set_vreg(rt, v);
        return StepResult::Continue;
    }

    let size_field = bits(insn, 31, 30);
    let opc = bits(insn, 23, 22);
    let size = if size_field == 0 && opc >= 2 {
        16u64 // Q register
    } else {
        1u64 << size_field
    };
    let is_load = opc & 1 == 1;
    let rn = bits(insn, 9, 5);
    let base = cpu.gpr_sp(rn);

    let (addr, writeback) = if bits(insn, 25, 24) == 0b01 {
        // unsigned scaled immediate
        let imm12 = bits(insn, 21, 10) as u64;
        (base.wrapping_add(imm12 * size), None)
    } else if bits(insn, 21, 21) == 1 && bits(insn, 11, 10) == 0b10 {
        // register offset
        let rm = bits(insn, 20, 16);
        let option = bits(insn, 15, 13);
        let s = bits(insn, 12, 12);
        let shift = if s != 0 { size.trailing_zeros() } else { 0 };
        let off = extend_val(cpu.gpr(rm), option, shift);
        (base.wrapping_add(off), None)
    } else {
        // imm9: unscaled / post / pre / unprivileged
        let imm9 = sxt(bits(insn, 20, 12) as u64, 9);
        match bits(insn, 11, 10) {
            0b00 | 0b10 => (base.wrapping_add(imm9), None),
            0b01 => (base, Some(base.wrapping_add(imm9))),
            _ => (base.wrapping_add(imm9), Some(base.wrapping_add(imm9))),
        }
    };

    let res = if is_load {
        match fp_ld(cpu, bus, addr, size) {
            Ok(v) => {
                cpu.set_vreg(rt, v);
                StepResult::Continue
            }
            Err(f) => return cpu.raise_fault(f, insn_addr),
        }
    } else {
        let v = cpu.vreg(rt);
        match fp_st(cpu, bus, addr, size, v) {
            Ok(()) => StepResult::Continue,
            Err(f) => return cpu.raise_fault(f, insn_addr),
        }
    };
    if let Some(wb) = writeback {
        cpu.set_gpr_sp(rn, wb);
    }
    res
}

/// group 1111: FP/SIMD data processing (scalar FP subset; SIMD integer
/// encodings still route to `unknown` and are detected by the tests).
fn exec_fp_dp(cpu: &mut Cpu, insn: u32, insn_addr: u64) -> StepResult {
    // FP 3-source: FMADD/FMSUB/FNMADD/FNMSUB.
    if bits(insn, 31, 24) == 0b0001_1111 {
        let fmt = match fmt_of(insn) {
            Some(f) => f,
            None => return unknown(cpu, insn, insn_addr),
        };
        let m = bits(insn, 21, 21) != 0;
        let o0 = bits(insn, 15, 15) != 0;
        let rm = bits(insn, 20, 16);
        let ra = bits(insn, 14, 10);
        let rn = bits(insn, 9, 5);
        let rd = bits(insn, 4, 0);
        let a = fp_get(cpu, fmt, rn);
        let b = fp_get(cpu, fmt, rm);
        let c = fp_get(cpu, fmt, ra);
        let r = fp_madd(fmt, a, b, c, m, o0);
        fp_set(cpu, fmt, rd, r);
        return StepResult::Continue;
    }

    // Everything below lives in the 0011110 class (sf bit31, type 23:22).
    if bits(insn, 30, 24) != 0b001_1110 {
        return unknown(cpu, insn, insn_addr);
    }
    let sf = bits(insn, 31, 31);

    // Fixed-point <-> FP conversions (SCVTF/UCVTF/FCVTZS/FCVTZU with #fbits).
    let opc2116 = bits(insn, 21, 16);
    if matches!(opc2116, 0b000010 | 0b000011 | 0b011000 | 0b011001) {
        let fmt = match fmt_of(insn) {
            Some(f) => f,
            None => return unknown(cpu, insn, insn_addr),
        };
        let scale_field = bits(insn, 15, 10);
        let fbits = if sf == 0 { 32 - scale_field } else { 64 - scale_field };
        let rn = bits(insn, 9, 5);
        let rd = bits(insn, 4, 0);
        match opc2116 {
            0b000010 | 0b000011 => {
                // SCVTF / UCVTF fixed-point: int * 2^-fbits
                let iv = cpu.gpr(rn);
                let v = if opc2116 == 0b000010 {
                    if sf == 0 {
                        (iv as u32 as i32) as f64
                    } else {
                        iv as i64 as f64
                    }
                } else if sf == 0 {
                    iv as u32 as f64
                } else {
                    iv as f64
                };
                let scaled = v * f64::exp2(-(fbits as f64));
                fp_set(cpu, fmt, rd, fp_raw(fmt, scaled));
            }
            _ => {
                // FCVTZS / FCVTZU fixed-point: int = trunc(fp * 2^fbits)
                let v = fp_val(fmt, fp_get(cpu, fmt, rn)) * f64::exp2(fbits as f64);
                let out = if opc2116 == 0b011000 {
                    if sf == 0 {
                        (v as i32) as u32 as u64
                    } else {
                        v as i64 as u64
                    }
                } else if sf == 0 {
                    (v as u32) as u64
                } else {
                    v as u64
                };
                cpu.set_gpr(rd, out);
            }
        }
        return StepResult::Continue;
    }

    // Integer <-> FP conversions and FMOV general <-> FP (bits 15:10 = 0).
    if bits(insn, 15, 10) == 0b000000 {
        let fmt = match fmt_of(insn) {
            Some(f) => f,
            None => return unknown(cpu, insn, insn_addr),
        };
        let rn = bits(insn, 9, 5);
        let rd = bits(insn, 4, 0);
        match opc2116 {
            0b100010 | 0b100011 => {
                // SCVTF / UCVTF
                let iv = cpu.gpr(rn);
                let v = if opc2116 == 0b100010 {
                    if sf == 0 {
                        iv as u32 as i32 as f64
                    } else {
                        iv as i64 as f64
                    }
                } else if sf == 0 {
                    iv as u32 as f64
                } else {
                    iv as f64
                };
                fp_set(cpu, fmt, rd, fp_raw(fmt, v));
            }
            0b100000 | 0b100001 | 0b101000 | 0b101001 | 0b110000 | 0b110001 | 0b111000
            | 0b111001 | 0b100100 | 0b100101 => {
                // FP -> integer with rounding mode in bits 21:20 (via opc)
                let v = fp_val(fmt, fp_get(cpu, fmt, rn));
                let rounded = match opc2116 {
                    0b100000 | 0b100001 => v.round_ties_even(), // NS/NU
                    0b101000 | 0b101001 => v.ceil(),            // PS/PU
                    0b110000 | 0b110001 => v.floor(),           // MS/MU
                    0b111000 | 0b111001 => v.trunc(),           // ZS/ZU
                    _ => v.round(),                             // AS/AU
                };
                let signed = matches!(opc2116, 0b100000 | 0b101000 | 0b110000 | 0b111000 | 0b100100);
                let out = if signed {
                    if sf == 0 {
                        (rounded as i32) as u32 as u64
                    } else {
                        rounded as i64 as u64
                    }
                } else if sf == 0 {
                    (rounded as u32) as u64
                } else {
                    rounded as u64
                };
                cpu.set_gpr(rd, out);
            }
            0b100110 => {
                // FMOV W/X -> S/D (bit patterns)
                cpu.set_vreg(rd, cpu.gpr(rn) as u128);
            }
            0b100111 => {
                // FMOV S/D -> W/X (bit patterns; S zero-extends)
                cpu.set_gpr(rd, fp_get(cpu, fmt, rn));
            }
            0b101110 => {
                // FMOV X -> V.d[1]
                let cur = cpu.vreg(rd);
                cpu.set_vreg(rd, (cur & 0xFFFF_FFFF_FFFF_FFFF) | ((cpu.gpr(rn) as u128) << 64));
            }
            0b101111 => {
                // FMOV V.d[1] -> X
                cpu.set_gpr(rd, (cpu.vreg(rn) >> 64) as u64);
            }
            _ => return unknown(cpu, insn, insn_addr),
        }
        return StepResult::Continue;
    }

    // FMOV (immediate): bits 12:10 = 100, bits 9:5 = 00000.
    if bits(insn, 12, 10) == 0b100 && bits(insn, 9, 5) == 0 {
        let fmt = match fmt_of(insn) {
            Some(f) => f,
            None => return unknown(cpu, insn, insn_addr),
        };
        let imm8 = bits(insn, 20, 13) as u8;
        let mut expanded: u64 = 0;
        for i in 0..8 {
            if imm8 & (0x80 >> i) != 0 {
                expanded |= 0xff << (8 * i);
            }
        }
        fp_set(cpu, fmt, bits(insn, 4, 0), expanded);
        return StepResult::Continue;
    }

    let fmt = match fmt_of(insn) {
        Some(f) => f,
        None => return unknown(cpu, insn, insn_addr),
    };
    let rm = bits(insn, 20, 16);
    let rn = bits(insn, 9, 5);
    let rd = bits(insn, 4, 0);

    // FP 2-source: opcode at bits 15:10, low two bits = 10.
    if bits(insn, 11, 10) == 0b10 {
        let op = bits(insn, 15, 10);
        let a = fp_get(cpu, fmt, rn);
        let b = fp_get(cpu, fmt, rm);
        let r = match op {
            0b000010 | 0b000110 | 0b001010 | 0b001110 | 0b010010 | 0b010110 | 0b011010
            | 0b011110 | 0b100010 => {
                let sub = match op {
                    0b000010 => 0,  // FMUL
                    0b000110 => 1,  // FDIV
                    0b001010 => 2,  // FADD
                    0b001110 => 3,  // FSUB
                    0b010010 => 4,  // FMAX
                    0b010110 => 5,  // FMIN
                    0b011010 => 6,  // FMAXNM
                    0b011110 => 7,  // FMINNM
                    _ => 8,         // FNMUL
                };
                fp_binop(fmt, sub, a, b)
            }
            _ => return unknown(cpu, insn, insn_addr),
        };
        fp_set(cpu, fmt, rd, r);
        return StepResult::Continue;
    }

    // FCSEL: bits 11:10 = 11, cond at 15:12.
    if bits(insn, 11, 10) == 0b11 {
        let cond = bits(insn, 15, 12);
        let src = if cond_passed(cpu, cond) { rn } else { rm };
        let v = fp_get(cpu, fmt, src);
        fp_set(cpu, fmt, rd, v);
        return StepResult::Continue;
    }

    // FCCMP / FCCMPE: bits 11:10 = 01.
    if bits(insn, 11, 10) == 0b01 {
        let cond = bits(insn, 15, 12);
        let signal = bits(insn, 4, 4) != 0;
        let nzcv = bits(insn, 3, 0);
        if cond_passed(cpu, cond) {
            fp_compare(cpu, fmt, fp_get(cpu, fmt, rn), fp_get(cpu, fmt, rm), signal);
        } else {
            cpu.pstate = (cpu.pstate & !0xF000_0000) | ((nzcv as u64) << 28);
        }
        return StepResult::Continue;
    }

    // FCMP / FCMPE / FCMP #0.0: bits 15:10 = 001000.
    if bits(insn, 15, 10) == 0b001000 {
        let signal = bits(insn, 4, 4) != 0;
        let z = bits(insn, 3, 3) != 0;
        let b = if z { 0 } else { fp_get(cpu, fmt, rm) };
        fp_compare(cpu, fmt, fp_get(cpu, fmt, rn), b, signal);
        return StepResult::Continue;
    }

    // FP 1-source: bits 14:10 = 10000, opcode at 20:15.
    if bits(insn, 14, 10) == 0b10000 {
        let op = bits(insn, 20, 15);
        match op {
            0b000000 | 0b000001 | 0b000010 | 0b000011 | 0b001000..=0b001111 => {
                let sub = match op {
                    0b000000 => 0,
                    0b000001 => 1,
                    0b000010 => 2,
                    0b000011 => 3,
                    0b001000 => 4,
                    0b001001 => 5,
                    0b001010 => 6,
                    0b001011 => 7,
                    0b001100 => 8,
                    _ => 9, // FRINTX/I -> ties-even fallback
                };
                if (0b001101..=0b001101).contains(&op) {
                    return unknown(cpu, insn, insn_addr);
                }
                let r = fp_unop(fmt, sub, fp_get(cpu, fmt, rn));
                fp_set(cpu, fmt, rd, r);
                StepResult::Continue
            }
            0b000100 | 0b000101 | 0b000111 => {
                // FCVT: source format from opcode, dest from type field.
                let src_fmt = match op {
                    0b000100 => Fmt::S,
                    0b000101 => Fmt::D,
                    _ => Fmt::H,
                };
                let v = fp_val(src_fmt, fp_get(cpu, src_fmt, rn));
                fp_set(cpu, fmt, rd, fp_raw(fmt, v));
                StepResult::Continue
            }
            _ => unknown(cpu, insn, insn_addr),
        }
    } else {
        // Advanced SIMD encodings land here for now.
        unknown(cpu, insn, insn_addr)
    }
}

// ---------------------------------------------------------------------------
// group 0100 smoke tests: LSE atomics + pair exclusives (decode hazards)
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bus::Bus;
    use crate::sysreg::{SharedCounter, SharedTimer, TimerRegs};
    use crate::{SysRegs, TestBus};
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex};

    pub(crate) fn cpu_bus(prog: &[u32], mem: &[(u64, u64)]) -> (Cpu, TestBus) {
        let counter: SharedCounter = Arc::new(AtomicU64::new(0));
        let timer: SharedTimer = Arc::new(Mutex::new(TimerRegs::default()));
        let mut cpu = Cpu::new(SysRegs::new(counter, timer));
        cpu.pc = 0x4000_0000;
        let mut bus = TestBus::new();
        for (i, w) in prog.iter().enumerate() {
            let a = 0x4000_0000 + (i as u64) * 4;
            bus.write(a, MemSize::B4, *w as u64).unwrap();
        }
        for &(a, v) in mem {
            bus.write(a, MemSize::B8, v).unwrap();
        }
        (cpu, bus)
    }

    #[test]
    fn swp_and_ldadd() {
        // SWP x1, x2, [x0]; LDADD x2, x3, [x0]
        let prog = [0xF822_8001u32, 0xF822_0003];
        let (mut cpu, mut bus) = cpu_bus(&prog, &[(0x1000, 5)]);
        cpu.set_gpr(0, 0x1000);
        cpu.set_gpr(2, 99);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(bus.read(0x1000, MemSize::B8).unwrap(), 99); // SWP stores Rs
        assert_eq!(cpu.gpr(1), 5); // SWP returns the old value
        cpu.set_gpr(2, 3);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(bus.read(0x1000, MemSize::B8).unwrap(), 102); // 99 + 3
        assert_eq!(cpu.gpr(3), 99); // LDADD returns the old value
    }

    #[test]
    fn cas_success_and_mismatch() {
        // CAS x1, x2, [x0]
        let prog = [0xC8A1_7C02u32, 0xC8A1_7C02];
        let (mut cpu, mut bus) = cpu_bus(&prog, &[(0x1000, 5)]);
        cpu.set_gpr(0, 0x1000);
        cpu.set_gpr(1, 5); // expected == memory -> swap
        cpu.set_gpr(2, 7); // desired
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(bus.read(0x1000, MemSize::B8).unwrap(), 7);
        assert_eq!(cpu.gpr(1), 5); // old value
        cpu.set_gpr(1, 6); // expected != memory -> no swap
        cpu.set_gpr(2, 9);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(bus.read(0x1000, MemSize::B8).unwrap(), 7); // unchanged
        assert_eq!(cpu.gpr(1), 7); // still the old value
    }

    #[test]
    fn ldxp_stxp_pair() {
        // LDXP x1, x2, [x3]; STXP w0, x4, x5, [x3]
        let prog = [0xC862_7C61u32, 0xC824_1464];
        let (mut cpu, mut bus) = cpu_bus(&prog, &[(0x1000, 0xAA), (0x1008, 0xBB)]);
        cpu.set_gpr(3, 0x1000);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.gpr(1), 0xAA);
        assert_eq!(cpu.gpr(2), 0xBB);
        cpu.set_gpr(4, 11);
        cpu.set_gpr(5, 22);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.gpr(0), 0); // STXP status: success
        assert_eq!(bus.read(0x1000, MemSize::B8).unwrap(), 11);
        assert_eq!(bus.read(0x1008, MemSize::B8).unwrap(), 22);
    }

    #[test]
    fn register_offset_load_not_confused_with_lse() {
        // LDR x1, [x0, x2, lsl #3] must decode as a register-offset load,
        // not as an LSE atomic (the bits 11:10 == 0b10 discriminator).
        let prog = [0xF862_7801u32];
        let (mut cpu, mut bus) = cpu_bus(&prog, &[(0x2000, 0x1234)]);
        cpu.set_gpr(0, 0x1000);
        cpu.set_gpr(2, 0x200); // offset 0x200 << 3 = 0x1000
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.gpr(1), 0x1234);
    }
}

// ---------------------------------------------------------------------------
// SIMD&FP + PSCI + WFI smoke tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod fp_tests {
    use super::tests::cpu_bus;
    use super::*;
    use crate::bus::Bus;

    /// Enable FP access (CPACR_EL1.FPEN = 0b11).
    fn enable_fp(cpu: &mut Cpu) {
        cpu.sysregs
            .write(sysreg::keys::CPACR_EL1, 0b11 << 20);
    }

    const ONE_HALF: u64 = 0x3FF8_0000_0000_0000;
    const TWO: u64 = 0x4000_0000_0000_0000;
    const QUARTER: u64 = 0x3FD0_0000_0000_0000;

    #[test]
    fn fp_mul_add_convert() {
        // LDR D0,[X0]; LDR D1,[X0,#8]; FMUL D2,D0,D1; FADD D2,D2,D2; FCVTZS X3,D2
        let prog = [0xFD400000u32, 0xFD400401, 0x1E610802, 0x1E622842, 0x9E780043];
        let (mut cpu, mut bus) = cpu_bus(&prog, &[(0x1000, ONE_HALF), (0x1008, TWO)]);
        enable_fp(&mut cpu);
        cpu.set_gpr(0, 0x1000);
        for _ in 0..5 {
            assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        }
        // 1.5 * 2.0 = 3.0; + 3.0 = 6.0; trunc -> 6
        assert_eq!(cpu.gpr(3), 6);
    }

    #[test]
    fn fp_madd_fused() {
        // LDR D0,[X0]; LDR D1,[X0,#8]; LDR D3,[X0,#16]; FMADD D2,D0,D1,D3; FCVTZS X3,D2
        // 1.5 * 2.0 + 0.25 = 3.25 -> trunc 3
        let prog = [0xFD400000u32, 0xFD400401, 0xFD400803, 0x1F410C02, 0x9E780043];
        let (mut cpu, mut bus) = cpu_bus(
            &prog,
            &[(0x1000, ONE_HALF), (0x1008, TWO), (0x1010, QUARTER)],
        );
        enable_fp(&mut cpu);
        cpu.set_gpr(0, 0x1000);
        for _ in 0..5 {
            assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        }
        assert_eq!(cpu.gpr(3), 3);
    }

    #[test]
    fn fp_mov_gp_roundtrip() {
        // FMOV D0,X1; FMOV X2,D0
        let prog = [0x9E660020u32, 0x9E670002];
        let (mut cpu, mut bus) = cpu_bus(&prog, &[]);
        enable_fp(&mut cpu);
        cpu.set_gpr(1, 0xDEAD_BEEF_CAFE_F00D);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.gpr(2), 0xDEAD_BEEF_CAFE_F00D);
    }

    #[test]
    fn fp_cmp_csel() {
        // FCMP D0,D1; FCSEL D2,D0,D1,lt; FCVTZS X3,D2  -> picks D0 (1.5) -> 1
        // then FCSEL D2,D0,D1,gt picks D1 (2.0) -> 2
        let prog = [
            0x1E612000u32, // FCMP D0,D1
            0x1E61BC02,    // FCSEL D2,D0,D1,lt
            0x9E780043,    // FCVTZS X3,D2
            0x1E61CC02,    // FCSEL D2,D0,D1,gt
            0x9E780043,    // FCVTZS X3,D2
        ];
        let (mut cpu, mut bus) = cpu_bus(&prog, &[(0x1000, ONE_HALF), (0x1008, TWO)]);
        enable_fp(&mut cpu);
        // load D0/D1 by poking the registers directly (fp_set zeroes the rest)
        cpu.set_vreg(0, ONE_HALF as u128);
        cpu.set_vreg(1, TWO as u128);
        cpu.step(&mut bus); // FCMP
        assert!(cpu.pstate & 0x2000_0000 == 0); // Z clear (1.5 != 2.0)
        assert!(cpu.pstate & 0x2000_0000 == 0);
        cpu.step(&mut bus); // FCSEL lt -> D2 = D0
        cpu.step(&mut bus); // FCVTZS X3
        assert_eq!(cpu.gpr(3), 1);
        cpu.step(&mut bus); // FCSEL gt -> D2 = D1
        cpu.step(&mut bus); // FCVTZS X3
        assert_eq!(cpu.gpr(3), 2);
    }

    #[test]
    fn fp_pair_stldp() {
        // STP S0,S1,[X0]; LDP S2,S3,[X0]
        let prog = [0x2D000400u32, 0x2D400C02];
        let (mut cpu, mut bus) = cpu_bus(&prog, &[]);
        enable_fp(&mut cpu);
        cpu.set_gpr(0, 0x2000);
        cpu.set_vreg(0, 0x1111_1111_AAAA_AAAA);
        cpu.set_vreg(1, 0x2222_2222_BBBB_BBBB);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        // S-pair stores the low 32 bits of each register
        assert_eq!(bus.read(0x2000, MemSize::B4).unwrap(), 0xAAAA_AAAA);
        assert_eq!(bus.read(0x2004, MemSize::B4).unwrap(), 0xBBBB_BBBB);
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        // scalar S loads zero the upper bits
        assert_eq!(cpu.vreg(2), 0xAAAA_AAAA);
        assert_eq!(cpu.vreg(3), 0xBBBB_BBBB);
    }

    #[test]
    fn fp_trap_when_cpacr_denies() {
        // fresh CPU has FPEN = 0: any V-register access traps (EC 0x07)
        let prog = [0x1E604000u32]; // FMOV D0,D0
        let (mut cpu, mut bus) = cpu_bus(&prog, &[]);
        match cpu.step(&mut bus) {
            StepResult::Exception(e) => assert_eq!(e.class, crate::ec::FP_ACCESS_TRAP),
            other => panic!("expected FP trap, got {other:?}"),
        }
    }

    #[test]
    fn wfi_advances_to_timer_deadline() {
        use std::sync::atomic::Ordering;
        let prog = [0xD503207Fu32]; // WFI
        let (mut cpu, mut bus) = cpu_bus(&prog, &[]);
        cpu.sysregs.counter.store(0, Ordering::Relaxed);
        {
            let mut t = cpu.sysregs.timer.lock().unwrap();
            t.ctl = 1; // enabled
            t.cval = 5000;
        }
        assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        assert_eq!(cpu.sysregs.counter.load(Ordering::Relaxed), 5000);
    }

    #[test]
    fn psci_version_over_hvc() {
        // MOVZ X0,#0; MOVK X0,#0x8400,LSL#16; HVC #0
        let prog = [0xD2800000u32, 0xF2B0_8000, 0xD4000002];
        let (mut cpu, mut bus) = cpu_bus(&prog, &[]);
        for _ in 0..3 {
            assert_eq!(cpu.step(&mut bus), StepResult::Continue);
        }
        assert_eq!(cpu.gpr(0), 0x0001_0001); // PSCI 1.1
    }

    #[test]
    fn non_psci_hvc_raises() {
        let prog = [0xD4000002u32]; // HVC #0 with x0 not a PSCI ID
        let (mut cpu, mut bus) = cpu_bus(&prog, &[]);
        cpu.set_gpr(0, 0x1234);
        match cpu.step(&mut bus) {
            StepResult::Exception(e) => assert_eq!(e.class, crate::ec::HVC_A64),
            other => panic!("expected HVC exception, got {other:?}"),
        }
    }
}
