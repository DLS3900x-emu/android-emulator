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
//!
//! FP/SIMD is not implemented yet (raises an `UNKNOWN` exception) and lands in
//! a later milestone.

use crate::bus::{Bus, MemSize};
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
        0b1000 => exec_dp_imm_basic(cpu, insn, insn_addr),
        0b1001 => exec_dp_imm_logic(cpu, insn),
        // NB: B/BL immediates overlap the group bits (bit 25 of imm26), so
        // both 1010 and 1011 route to the branch/system handler.
        0b1010 | 0b1011 => exec_branch_exception_system(cpu, bus, insn, insn_addr),
        0b1100 => exec_load_store(cpu, bus, insn, insn_addr),
        0b1101 => exec_dp_23source(cpu, insn),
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
            (0b001, 0b00010) => {
                // HVC
                return cpu.raise_sync(crate::ec::HVC_A64, imm16, insn_addr);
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
                    // HINT space: NOP / YIELD / WFE / WFI / SEV / SEVL — all fine as NOP.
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
                        match op1 {
                            0b000 => {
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
                            0b011 => {
                                // DAIFSet
                                let mask = ((crm & 0xF) as u64) << 6;
                                cpu.pstate |= mask;
                            }
                            0b111 => {
                                // DAIFClr
                                let mask = ((crm & 0xF) as u64) << 6;
                                cpu.pstate &= !mask;
                            }
                            _ => {} // PAN / UAO: not modelled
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
// group 0100 smoke tests: LSE atomics + pair exclusives (decode hazards)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::Bus;
    use crate::sysreg::{SharedCounter, SharedTimer, TimerRegs};
    use crate::{SysRegs, TestBus};
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex};

    fn cpu_bus(prog: &[u32], mem: &[(u64, u64)]) -> (Cpu, TestBus) {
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
