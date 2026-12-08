//! `atan2`, a port of fdlibm 5.3's `e_atan2.c` (which `StrictMath.atan2` ports and which
//! `Math.atan2` delegates to on HotSpot).
//!
//! fdlibm is Copyright (C) 1993 by Sun Microsystems, Inc.: "Permission to use, copy, modify,
//! and distribute this software is freely granted, provided that this notice is preserved."
//! The `libm` crate's (musl) `atan2` differs from it when `|y/x|` is huge and `x < 0`
//! (fdlibm adds half of the low part of π/2 before subtracting from π).

const PI_O_4: f64 = f64::from_bits(0x3fe9_21fb_5444_2d18);
const PI_O_2: f64 = f64::from_bits(0x3ff9_21fb_5444_2d18);
const PI: f64 = f64::from_bits(0x4009_21fb_5444_2d18);
const PI_LO: f64 = f64::from_bits(0x3ca1_a626_3314_5c07);
const TINY: f64 = 1.0e-300;

/// fdlibm `__ieee754_atan2(y, x)`.
pub(crate) fn atan2(y: f64, x: f64) -> f64 {
    let (xb, yb) = (x.to_bits(), y.to_bits());
    let hx = (xb >> 32) as i32;
    let ix = hx & 0x7fff_ffff;
    let lx = xb as u32;
    let hy = (yb >> 32) as i32;
    let iy = hy & 0x7fff_ffff;
    let ly = yb as u32;
    if x.is_nan() || y.is_nan() {
        return x + y;
    }
    if hx.wrapping_sub(0x3ff0_0000) as u32 | lx == 0 {
        return libm::atan(y); // x = 1.0
    }
    let m = ((hy >> 31) & 1) | ((hx >> 30) & 2); // 2 * sign(x) + sign(y)

    if iy as u32 | ly == 0 {
        return match m {
            0 | 1 => y,
            2 => PI + TINY,
            _ => -PI - TINY,
        };
    }
    if ix as u32 | lx == 0 {
        return if hy < 0 {
            -PI_O_2 - TINY
        } else {
            PI_O_2 + TINY
        };
    }
    if ix == 0x7ff0_0000 {
        return if iy == 0x7ff0_0000 {
            match m {
                0 => PI_O_4 + TINY,
                1 => -PI_O_4 - TINY,
                2 => 3.0 * PI_O_4 + TINY,
                _ => -3.0 * PI_O_4 - TINY,
            }
        } else {
            match m {
                0 => 0.0,
                1 => -0.0,
                2 => PI + TINY,
                _ => -PI - TINY,
            }
        };
    }
    if iy == 0x7ff0_0000 {
        return if hy < 0 {
            -PI_O_2 - TINY
        } else {
            PI_O_2 + TINY
        };
    }

    let k = (iy - ix) >> 20;
    let z = if k > 60 {
        PI_O_2 + 0.5 * PI_LO // |y/x| > 2^60
    } else if hx < 0 && k < -60 {
        0.0 // |y|/x < -2^60
    } else {
        libm::atan((y / x).abs())
    };
    match m {
        0 => z,
        1 => -z,
        2 => PI - (z - PI_LO),
        _ => (z - PI_LO) - PI,
    }
}
