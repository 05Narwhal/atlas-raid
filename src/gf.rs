// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 Julian A. Loy.

//! Arithmetic in GF(2^8) with the polynomial x^8 + x^4 + x^3 + x^2 + 1 and generator 2, which
//! RAID 6's second parity is defined over (H. Peter Anvin, "The mathematics of RAID-6").

#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::cast_possible_truncation
)]

const fn tables() -> ([u8; 512], [u8; 256]) {
    let mut exp = [0u8; 512];
    let mut log = [0u8; 256];
    let mut x: u16 = 1;
    let mut i = 0;
    while i < 255 {
        exp[i] = x as u8;
        log[x as usize] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= 0x11D;
        }
        i += 1;
    }
    while i < 512 {
        exp[i] = exp[i - 255];
        i += 1;
    }
    (exp, log)
}

static TABLES: ([u8; 512], [u8; 256]) = tables();

/// `2^e`.
pub(crate) fn pow2(e: u8) -> u8 {
    TABLES.0[usize::from(e)]
}

/// `a * b`.
pub(crate) fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        0
    } else {
        TABLES.0[usize::from(TABLES.1[usize::from(a)]) + usize::from(TABLES.1[usize::from(b)])]
    }
}

/// `1 / a`; zero has none.
pub(crate) fn inv(a: u8) -> Option<u8> {
    (a != 0).then(|| TABLES.0[255 - usize::from(TABLES.1[usize::from(a)])])
}

/// `dst ^= coef * src`, byte by byte.
pub(crate) fn mul_acc(dst: &mut [u8], src: &[u8], coef: u8) {
    if coef == 0 {
        return;
    }
    let mut row = [0u8; 256];
    for (value, slot) in (0..=255u8).zip(row.iter_mut()) {
        *slot = mul(value, coef);
    }
    for (d, s) in dst.iter_mut().zip(src) {
        *d ^= row[usize::from(*s)];
    }
}

/// `dst ^= src`.
pub(crate) fn xor(dst: &mut [u8], src: &[u8]) {
    for (d, s) in dst.iter_mut().zip(src) {
        *d ^= *s;
    }
}

/// `data *= coef`.
pub(crate) fn scale(data: &mut [u8], coef: u8) {
    for byte in data {
        *byte = mul(*byte, coef);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_field_is_a_field() {
        for a in 1..=255u8 {
            assert_eq!(mul(a, inv(a).unwrap()), 1);
        }
        assert_eq!(pow2(0), 1);
        assert_eq!(pow2(1), 2);
        assert_eq!(pow2(8), 0x1D);
        assert_eq!(mul(0x80, 2), 0x1D);
        assert_eq!(pow2(254), inv(2).unwrap());
    }
}
