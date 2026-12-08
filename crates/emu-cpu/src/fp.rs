//! FP/SIMD architectural support: half-precision conversions and the
//! scalar rounding helpers used by the executor.
//!
//! The 32 x 128-bit SIMD&FP registers live in [`crate::Cpu::fpr`] as raw
//! `u128` values (bit 0 = byte 0 of the architectural V register). Scalar
//! FP operations read/write the low 32 (S) or 64 (D) bits; this module
//! supplies the IEEE-754 binary16 <-> binary32/64 conversions (the host
//! Rust `f16` type is unstable, so we roll the bit manipulation).

#![allow(dead_code)]

/// Convert IEEE-754 binary16 bits to f32.
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) & 1) as u32;
    let exp = ((h >> 10) & 0x1f) as u32;
    let frac = (h & 0x3ff) as u32;
    let s = sign << 31;
    if exp == 0 {
        if frac == 0 {
            return f32::from_bits(s); // signed zero
        }
        // subnormal: renormalize
        let mut e = 127 - 15 + 1;
        let mut f = frac;
        while f & 0x400 == 0 {
            f <<= 1;
            e -= 1;
        }
        f &= 0x3ff;
        return f32::from_bits(s | ((e as u32) << 23) | (f << 13));
    }
    if exp == 0x1f {
        // inf / NaN
        return f32::from_bits(s | 0x7f80_0000 | (frac << 13));
    }
    let e = exp + (127 - 15);
    f32::from_bits(s | (e << 23) | (frac << 13))
}

/// Convert f32 to IEEE-754 binary16 bits (round-to-nearest-even).
pub fn f32_to_f16(f: f32) -> u16 {
    let bits = f.to_bits();
    let sign = ((bits >> 31) & 1) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let frac = bits & 0x7f_ffff;
    if exp == 0xff {
        // inf / NaN
        return (sign << 15) | 0x7c00 | if frac != 0 { 0x200 | ((frac >> 13) & 0x3ff) as u16 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return (sign << 15) | 0x7c00; // overflow -> inf
    }
    if e <= 0 {
        // subnormal or zero
        if e < -10 {
            return sign << 15;
        }
        let f2 = (frac | 0x80_0000) >> (1 - e); // implicit 1, shift into place
        // round to nearest even on the 13 dropped bits
        let rem = f2 & 0x1fff;
        let mut out = (f2 >> 13) as u16;
        if rem > 0x1000 || (rem == 0x1000 && (out & 1) != 0) {
            out += 1;
        }
        return (sign << 15) | out;
    }
    let rem = frac & 0x1fff;
    let mut out = ((e as u16) << 10) | ((frac >> 13) as u16);
    if rem > 0x1000 || (rem == 0x1000 && (out & 1) != 0) {
        out += 1;
        if out & 0x7c00 == 0x7c00 {
            out &= 0x7c00; // rounded up into inf: keep inf, drop frac
        }
    }
    (sign << 15) | out
}

/// FP compare result -> NZCV values (N Z C V) for FCMP.
pub fn fcmp_nzcv(n: bool, z: bool, c: bool, v: bool) -> u32 {
    ((n as u32) << 3) | ((z as u32) << 2) | ((c as u32) << 1) | (v as u32)
}

/// Set PSTATE NZCV from a compare-result nibble.
pub fn nzcv_bits(n: bool, z: bool, c: bool, v: bool) -> u64 {
    (((n as u64) << 3) | ((z as u64) << 2) | ((c as u64) << 1) | (v as u64)) << 28
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_roundtrip_values() {
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xc000), -2.0);
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0x8000), -0.0);
        assert_eq!(f16_to_f32(0x7c00), f32::INFINITY);
        assert!(f16_to_f32(0x7e00).is_nan());
        assert_eq!(f16_to_f32(0x0001), f32::from_bits(0x3380_0000)); // 2^-24
    }

    #[test]
    fn f32_to_f16_roundtrip() {
        assert_eq!(f32_to_f16(1.0), 0x3c00);
        assert_eq!(f32_to_f16(-2.0), 0xc000);
        assert_eq!(f32_to_f16(0.0), 0x0000);
        assert_eq!(f32_to_f16(f32::INFINITY), 0x7c00);
        assert_eq!(f32_to_f16(65504.0), 0x7bff); // max normal
        assert_eq!(f32_to_f16(65536.0), 0x7c00); // overflow -> inf
        for h in [0x3c00u16, 0xc000, 0x1234, 0x3801, 0x7bff] {
            assert_eq!(f32_to_f16(f16_to_f32(h)), h);
        }
    }
}
