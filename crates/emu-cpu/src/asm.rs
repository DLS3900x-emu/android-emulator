//! A small AArch64 assembler.
//!
//! Emits machine code words for the instruction subset the emulator executes,
//! with label support for branches. Used by integration tests to build
//! firmware-style payloads, and by tooling that needs to synthesize guest code
//! (e.g. the keymapping trampolines later on).

use std::collections::HashMap;

/// Condition codes for B.cond / CSEL.
pub mod cond {
    pub const EQ: u32 = 0b0000;
    pub const NE: u32 = 0b0001;
    pub const CS: u32 = 0b0010;
    pub const CC: u32 = 0b0011;
    pub const MI: u32 = 0b0100;
    pub const PL: u32 = 0b0101;
    pub const VS: u32 = 0b0110;
    pub const VC: u32 = 0b0111;
    pub const HI: u32 = 0b1000;
    pub const LS: u32 = 0b1001;
    pub const GE: u32 = 0b1010;
    pub const LT: u32 = 0b1011;
    pub const GT: u32 = 0b1100;
    pub const LE: u32 = 0b1101;
    pub const AL: u32 = 0b1110;
}

enum Fixup {
    Branch26 { at: usize, label: String }, // B / BL
    Branch19 { at: usize, label: String }, // B.cond / CBZ / CBNZ
    Branch14 { at: usize, label: String }, // TBZ / TBNZ
}

impl Fixup {
    fn at(&self) -> usize {
        match self {
            Fixup::Branch26 { at, .. }
            | Fixup::Branch19 { at, .. }
            | Fixup::Branch14 { at, .. } => *at,
        }
    }

    fn label(&self) -> &str {
        match self {
            Fixup::Branch26 { label, .. }
            | Fixup::Branch19 { label, .. }
            | Fixup::Branch14 { label, .. } => label,
        }
    }
}

/// An assembler for one code blob.
pub struct Asm {
    words: Vec<u32>,
    labels: HashMap<String, usize>,
    fixups: Vec<Fixup>,
}

impl Asm {
    pub fn new() -> Self {
        Asm {
            words: Vec::new(),
            labels: HashMap::new(),
            fixups: Vec::new(),
        }
    }

    /// Current word index (== instruction offset / 4).
    pub fn here(&self) -> usize {
        self.words.len()
    }

    /// Define a label at the current position.
    pub fn label(&mut self, name: &str) -> &mut Self {
        self.labels.insert(name.to_string(), self.words.len());
        self
    }

    /// Emit a raw instruction word.
    pub fn emit(&mut self, word: u32) -> &mut Self {
        self.words.push(word);
        self
    }

    // ---- data processing -------------------------------------------------

    /// MOVZ Xd, #imm16, LSL #shift (shift = 0/16/32/48)
    pub fn movz(&mut self, rd: u32, imm16: u32, shift: u32) -> &mut Self {
        self.emit(0xD280_0000 | (((shift / 16) & 3) << 21) | ((imm16 & 0xffff) << 5) | rd)
    }

    /// MOVK Xd, #imm16, LSL #shift (shift = 0/16/32/48)
    pub fn movk(&mut self, rd: u32, imm16: u32, shift: u32) -> &mut Self {
        self.emit(0xF280_0000 | (((shift / 16) & 3) << 21) | ((imm16 & 0xffff) << 5) | rd)
    }

    /// MOVN Xd, #imm16, LSL #shift (shift = 0/16/32/48)
    pub fn movn(&mut self, rd: u32, imm16: u32, shift: u32) -> &mut Self {
        self.emit(0x9280_0000 | (((shift / 16) & 3) << 21) | ((imm16 & 0xffff) << 5) | rd)
    }

    /// MOV Xd, Xm (ORR Xd, XZR, Xm)
    pub fn mov_reg(&mut self, rd: u32, rm: u32) -> &mut Self {
        self.orr_reg(rd, 31, rm)
    }

    /// ADD Xd, Xn, #imm12 (SP-aware)
    pub fn add_imm(&mut self, rd: u32, rn: u32, imm12: u32) -> &mut Self {
        self.emit(0x9100_0000 | ((imm12 & 0xfff) << 10) | (rn << 5) | rd)
    }

    /// SUB Xd, Xn, #imm12 (SP-aware)
    pub fn sub_imm(&mut self, rd: u32, rn: u32, imm12: u32) -> &mut Self {
        self.emit(0xD100_0000 | ((imm12 & 0xfff) << 10) | (rn << 5) | rd)
    }

    /// ADDS Xd, Xn, #imm12
    pub fn adds_imm(&mut self, rd: u32, rn: u32, imm12: u32) -> &mut Self {
        self.emit(0xB100_0000 | ((imm12 & 0xfff) << 10) | (rn << 5) | rd)
    }

    /// SUBS Xd, Xn, #imm12
    pub fn subs_imm(&mut self, rd: u32, rn: u32, imm12: u32) -> &mut Self {
        self.emit(0xF100_0000 | ((imm12 & 0xfff) << 10) | (rn << 5) | rd)
    }

    /// CMP Xn, #imm12 (SUBS XZR, Xn, #imm12)
    pub fn cmp_imm(&mut self, rn: u32, imm12: u32) -> &mut Self {
        self.subs_imm(31, rn, imm12)
    }

    /// ADD Xd, Xn, Xm
    pub fn add_reg(&mut self, rd: u32, rn: u32, rm: u32) -> &mut Self {
        self.emit(0x8B00_0000 | (rm << 16) | (rn << 5) | rd)
    }

    /// SUB Xd, Xn, Xm
    pub fn sub_reg(&mut self, rd: u32, rn: u32, rm: u32) -> &mut Self {
        self.emit(0xCB00_0000 | (rm << 16) | (rn << 5) | rd)
    }

    /// SUBS Xd, Xn, Xm
    pub fn subs_reg(&mut self, rd: u32, rn: u32, rm: u32) -> &mut Self {
        self.emit(0xEB00_0000 | (rm << 16) | (rn << 5) | rd)
    }

    /// CMP Xn, Xm (SUBS XZR, Xn, Xm)
    pub fn cmp_reg(&mut self, rn: u32, rm: u32) -> &mut Self {
        self.subs_reg(31, rn, rm)
    }

    /// AND Xd, Xn, Xm
    pub fn and_reg(&mut self, rd: u32, rn: u32, rm: u32) -> &mut Self {
        self.emit(0x8A00_0000 | (rm << 16) | (rn << 5) | rd)
    }

    /// ORR Xd, Xn, Xm
    pub fn orr_reg(&mut self, rd: u32, rn: u32, rm: u32) -> &mut Self {
        self.emit(0xAA00_0000 | (rm << 16) | (rn << 5) | rd)
    }

    /// EOR Xd, Xn, Xm
    pub fn eor_reg(&mut self, rd: u32, rn: u32, rm: u32) -> &mut Self {
        self.emit(0xCA00_0000 | (rm << 16) | (rn << 5) | rd)
    }

    /// MUL Xd, Xn, Xm (MADD Xd, Xn, Xm, XZR)
    pub fn mul(&mut self, rd: u32, rn: u32, rm: u32) -> &mut Self {
        self.emit(0x9B00_0000 | (rm << 16) | (31 << 10) | (rn << 5) | rd)
    }

    /// MSUB Xd, Xn, Xm, Xa
    pub fn msub(&mut self, rd: u32, rn: u32, rm: u32, ra: u32) -> &mut Self {
        self.emit(0x9B00_8000 | (rm << 16) | (ra << 10) | (rn << 5) | rd)
    }

    /// UDIV Xd, Xn, Xm
    pub fn udiv(&mut self, rd: u32, rn: u32, rm: u32) -> &mut Self {
        self.emit(0x9AC0_0800 | (rm << 16) | (rn << 5) | rd)
    }

    /// SDIV Xd, Xn, Xm
    pub fn sdiv(&mut self, rd: u32, rn: u32, rm: u32) -> &mut Self {
        self.emit(0x9AC0_0C00 | (rm << 16) | (rn << 5) | rd)
    }

    /// LSL Xd, Xn, #shift (UBFM alias)
    pub fn lsl_imm(&mut self, rd: u32, rn: u32, shift: u32) -> &mut Self {
        self.emit(0xD340_0000 | (((64 - shift) % 64) << 16) | ((63 - shift) << 10) | (rn << 5) | rd)
    }

    /// LSR Xd, Xn, #shift (UBFM alias)
    pub fn lsr_imm(&mut self, rd: u32, rn: u32, shift: u32) -> &mut Self {
        self.emit(0xD340_0000 | (shift << 16) | (63 << 10) | (rn << 5) | rd)
    }

    /// ASR Xd, Xn, #shift (SBFM alias)
    pub fn asr_imm(&mut self, rd: u32, rn: u32, shift: u32) -> &mut Self {
        self.emit(0x9340_0000 | (shift << 16) | (63 << 10) | (rn << 5) | rd)
    }

    /// CLZ Xd, Xn
    pub fn clz(&mut self, rd: u32, rn: u32) -> &mut Self {
        self.emit(0xDAC0_1000 | (rn << 5) | rd)
    }

    /// ADR Xd, label-ish manual offset (no fixup): PC + imm
    pub fn adr(&mut self, rd: u32, imm: i32) -> &mut Self {
        let u = imm as u32;
        let immlo = u & 0x3;
        let immhi = (u >> 2) & 0x7ffff;
        self.emit(0x1000_0000 | (immlo << 29) | (immhi << 5) | rd)
    }

    // ---- memory ---------------------------------------------------------

    /// LDR Xt, [Xn, #imm] (unsigned, scaled by 8)
    pub fn ldr_x(&mut self, rt: u32, rn: u32, imm_bytes: u64) -> &mut Self {
        self.emit(0xF940_0000 | (((imm_bytes / 8) as u32 & 0xfff) << 10) | (rn << 5) | rt)
    }

    /// STR Xt, [Xn, #imm] (unsigned, scaled by 8)
    pub fn str_x(&mut self, rt: u32, rn: u32, imm_bytes: u64) -> &mut Self {
        self.emit(0xF900_0000 | (((imm_bytes / 8) as u32 & 0xfff) << 10) | (rn << 5) | rt)
    }

    /// LDR Wt, [Xn, #imm] (unsigned, scaled by 4)
    pub fn ldr_w(&mut self, rt: u32, rn: u32, imm_bytes: u64) -> &mut Self {
        self.emit(0xB940_0000 | (((imm_bytes / 4) as u32 & 0xfff) << 10) | (rn << 5) | rt)
    }

    /// STR Wt, [Xn, #imm] (unsigned, scaled by 4)
    pub fn str_w(&mut self, rt: u32, rn: u32, imm_bytes: u64) -> &mut Self {
        self.emit(0xB900_0000 | (((imm_bytes / 4) as u32 & 0xfff) << 10) | (rn << 5) | rt)
    }

    /// LDRB Wt, [Xn, #imm]
    pub fn ldrb(&mut self, rt: u32, rn: u32, imm_bytes: u64) -> &mut Self {
        self.emit(0x3940_0000 | ((imm_bytes as u32 & 0xfff) << 10) | (rn << 5) | rt)
    }

    /// STRB Wt, [Xn, #imm]
    pub fn strb(&mut self, rt: u32, rn: u32, imm_bytes: u64) -> &mut Self {
        self.emit(0x3900_0000 | ((imm_bytes as u32 & 0xfff) << 10) | (rn << 5) | rt)
    }

    /// LDRH Wt, [Xn, #imm]
    pub fn ldrh(&mut self, rt: u32, rn: u32, imm_bytes: u64) -> &mut Self {
        self.emit(0x7940_0000 | (((imm_bytes / 2) as u32 & 0xfff) << 10) | (rn << 5) | rt)
    }

    /// STRH Wt, [Xn, #imm]
    pub fn strh(&mut self, rt: u32, rn: u32, imm_bytes: u64) -> &mut Self {
        self.emit(0x7900_0000 | (((imm_bytes / 2) as u32 & 0xfff) << 10) | (rn << 5) | rt)
    }

    /// STP Xt1, Xt2, [Xn, #-imm]! (pre-index, scaled by 8)
    pub fn stp_pre(&mut self, rt: u32, rt2: u32, rn: u32, imm_bytes: i64) -> &mut Self {
        let imm7 = ((imm_bytes / 8) as u32) & 0x7f;
        self.emit(0xA980_0000 | (imm7 << 15) | (rt2 << 10) | (rn << 5) | rt)
    }

    /// LDP Xt1, Xt2, [Xn], #imm (post-index, scaled by 8)
    pub fn ldp_post(&mut self, rt: u32, rt2: u32, rn: u32, imm_bytes: i64) -> &mut Self {
        let imm7 = ((imm_bytes / 8) as u32) & 0x7f;
        self.emit(0xA8C0_0000 | (imm7 << 15) | (rt2 << 10) | (rn << 5) | rt)
    }

    /// LDP Xt1, Xt2, [Xn, #imm] (signed offset, scaled by 8)
    pub fn ldp_off(&mut self, rt: u32, rt2: u32, rn: u32, imm_bytes: i64) -> &mut Self {
        let imm7 = ((imm_bytes / 8) as u32) & 0x7f;
        self.emit(0xA940_0000 | (imm7 << 15) | (rt2 << 10) | (rn << 5) | rt)
    }

    /// STP Xt1, Xt2, [Xn, #imm] (signed offset, scaled by 8)
    pub fn stp_off(&mut self, rt: u32, rt2: u32, rn: u32, imm_bytes: i64) -> &mut Self {
        let imm7 = ((imm_bytes / 8) as u32) & 0x7f;
        self.emit(0xA900_0000 | (imm7 << 15) | (rt2 << 10) | (rn << 5) | rt)
    }

    /// STR Xt, [Xn, #imm]! (pre-index)
    pub fn str_x_pre(&mut self, rt: u32, rn: u32, imm_bytes: i64) -> &mut Self {
        let imm9 = ((imm_bytes as u32) & 0x1ff) << 12;
        self.emit(0xF800_0C00 | imm9 | (rn << 5) | rt)
    }

    /// LDR Xt, [Xn], #imm (post-index)
    pub fn ldr_x_post(&mut self, rt: u32, rn: u32, imm_bytes: i64) -> &mut Self {
        let imm9 = ((imm_bytes as u32) & 0x1ff) << 12;
        self.emit(0xF840_0400 | imm9 | (rn << 5) | rt)
    }

    /// LDXR Xt, [Xn]
    pub fn ldxr(&mut self, rt: u32, rn: u32) -> &mut Self {
        self.emit(0xC85F_7C00 | (rn << 5) | rt)
    }

    /// STXR Ws, Xt, [Xn]
    pub fn stxr(&mut self, rs: u32, rt: u32, rn: u32) -> &mut Self {
        self.emit(0xC800_7C00 | (rs << 16) | (rn << 5) | rt)
    }

    // ---- branches -------------------------------------------------------

    /// B label
    pub fn b(&mut self, label: &str) -> &mut Self {
        self.fixups.push(Fixup::Branch26 {
            at: self.words.len(),
            label: label.to_string(),
        });
        self.emit(0x1400_0000)
    }

    /// BL label
    pub fn bl(&mut self, label: &str) -> &mut Self {
        self.fixups.push(Fixup::Branch26 {
            at: self.words.len(),
            label: label.to_string(),
        });
        self.emit(0x9400_0000)
    }

    /// B.cond label
    pub fn b_cond(&mut self, cond: u32, label: &str) -> &mut Self {
        self.fixups.push(Fixup::Branch19 {
            at: self.words.len(),
            label: label.to_string(),
        });
        self.emit(0x5400_0000 | cond)
    }

    /// CBZ Xt, label
    pub fn cbz(&mut self, rt: u32, label: &str) -> &mut Self {
        self.fixups.push(Fixup::Branch19 {
            at: self.words.len(),
            label: label.to_string(),
        });
        self.emit(0xB400_0000 | rt)
    }

    /// CBNZ Xt, label
    pub fn cbnz(&mut self, rt: u32, label: &str) -> &mut Self {
        self.fixups.push(Fixup::Branch19 {
            at: self.words.len(),
            label: label.to_string(),
        });
        self.emit(0xB500_0000 | rt)
    }

    /// TBZ Xt, #bit, label
    pub fn tbz(&mut self, rt: u32, bit: u32, label: &str) -> &mut Self {
        self.fixups.push(Fixup::Branch14 {
            at: self.words.len(),
            label: label.to_string(),
        });
        let b5 = (bit >> 5) & 1;
        let b40 = bit & 0x1f;
        self.emit(0x3600_0000 | (b5 << 31) | (b40 << 19) | rt)
    }

    /// TBNZ Xt, #bit, label
    pub fn tbnz(&mut self, rt: u32, bit: u32, label: &str) -> &mut Self {
        self.fixups.push(Fixup::Branch14 {
            at: self.words.len(),
            label: label.to_string(),
        });
        let b5 = (bit >> 5) & 1;
        let b40 = bit & 0x1f;
        self.emit(0x3700_0000 | (b5 << 31) | (b40 << 19) | rt)
    }

    /// BR Xn
    pub fn br(&mut self, rn: u32) -> &mut Self {
        self.emit(0xD61F_0000 | (rn << 5))
    }

    /// BLR Xn
    pub fn blr(&mut self, rn: u32) -> &mut Self {
        self.emit(0xD63F_0000 | (rn << 5))
    }

    /// RET (Xn = X30)
    pub fn ret(&mut self) -> &mut Self {
        self.emit(0xD65F_0000 | (30 << 5))
    }

    // ---- system ---------------------------------------------------------

    /// NOP
    pub fn nop(&mut self) -> &mut Self {
        self.emit(0xD503_201F)
    }

    /// HLT #imm
    pub fn hlt(&mut self, imm: u32) -> &mut Self {
        self.emit(0xD440_0000 | ((imm & 0xffff) << 5))
    }

    /// BRK #imm
    pub fn brk(&mut self, imm: u32) -> &mut Self {
        self.emit(0xD420_0000 | ((imm & 0xffff) << 5))
    }

    /// SVC #imm
    pub fn svc(&mut self, imm: u32) -> &mut Self {
        self.emit(0xD400_0001 | ((imm & 0xffff) << 5))
    }

    /// WFI
    pub fn wfi(&mut self) -> &mut Self {
        self.emit(0xD503_207F)
    }

    /// MRS Xt, sysreg
    pub fn mrs(&mut self, rt: u32, key: (u8, u8, u8, u8, u8)) -> &mut Self {
        let (op0, op1, crn, crm, op2) = key;
        self.emit(
            0xD530_0000
                | ((op0 as u32) << 19)
                | ((op1 as u32) << 16)
                | ((crn as u32) << 12)
                | ((crm as u32) << 8)
                | ((op2 as u32) << 5)
                | rt,
        )
    }

    /// MSR sysreg, Xt
    pub fn msr(&mut self, key: (u8, u8, u8, u8, u8), rt: u32) -> &mut Self {
        let (op0, op1, crn, crm, op2) = key;
        self.emit(
            0xD510_0000
                | ((op0 as u32) << 19)
                | ((op1 as u32) << 16)
                | ((crn as u32) << 12)
                | ((crm as u32) << 8)
                | ((op2 as u32) << 5)
                | rt,
        )
    }

    /// MSR DAIFSet, #imm4
    pub fn msr_daifset(&mut self, imm4: u32) -> &mut Self {
        self.emit(0xD503_4FDF & !0xF00 | ((imm4 & 0xf) << 8))
    }

    /// MSR DAIFClr, #imm4
    pub fn msr_daifclr(&mut self, imm4: u32) -> &mut Self {
        self.emit(0xD507_4FDF & !0xF00 | ((imm4 & 0xf) << 8))
    }

    // ---- assembly -------------------------------------------------------

    /// Resolve labels and produce the final word vector.
    pub fn build(mut self) -> Result<Vec<u32>, String> {
        let labels = std::mem::take(&mut self.labels);
        for fix in &self.fixups {
            let target = *labels
                .get(fix.label())
                .ok_or_else(|| format!("undefined label '{}'", fix.label()))?;
            let at = fix.at();
            let delta = target as i64 - at as i64;
            match fix {
                Fixup::Branch26 { at, .. } => {
                    if !(-33_554_432..33_554_432).contains(&delta) {
                        return Err("branch out of range".into());
                    }
                    self.words[*at] |= (delta as u32) & 0x03ff_ffff;
                }
                Fixup::Branch19 { at, .. } => {
                    if !(-1_048_576..1_048_576).contains(&delta) {
                        return Err("branch out of range".into());
                    }
                    self.words[*at] |= ((delta as u32) & 0x7ffff) << 5;
                }
                Fixup::Branch14 { at, .. } => {
                    if !(-32_768..32_768).contains(&delta) {
                        return Err("branch out of range".into());
                    }
                    self.words[*at] |= ((delta as u32) & 0x3fff) << 5;
                }
            }
        }
        Ok(self.words)
    }
}

impl Default for Asm {
    fn default() -> Self {
        Self::new()
    }
}

/// Convert instruction words to little-endian bytes.
pub fn words_to_bytes(words: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(words.len() * 4);
    for w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movz_movk_assemble() {
        let mut a = Asm::new();
        a.movz(0, 0x4000, 0).movk(0, 0x0900, 16);
        let words = a.build().unwrap();
        assert_eq!(words[0], 0xD288_0000); // MOVZ X0, #0x4000
        assert_eq!(words[1], 0xF2A1_2000); // MOVK X0, #0x0900, LSL #16
    }

    #[test]
    fn label_fixup_backward_branch() {
        let mut a = Asm::new();
        a.label("loop").nop().b("loop");
        let words = a.build().unwrap();
        // B to word 0 from word 1: delta = -1 -> imm26 = 0x3ff_ffff
        assert_eq!(words[1], 0x17FF_FFFF);
    }

    #[test]
    fn undefined_label_is_error() {
        let mut a = Asm::new();
        a.b("nowhere");
        assert!(a.build().is_err());
    }
}
