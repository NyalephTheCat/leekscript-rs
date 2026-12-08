//! `java.lang.Math` functions as the reference's JVM computes them (stdlib §3 "Precision").
//!
//! On HotSpot x86_64 (measured with OpenJDK 27), `Math.asin acos atan atan2 hypot sqrt` equal
//! `StrictMath`, i.e. fdlibm 5.3, on every argument: they are reproduced bit for bit here
//! (`atan2` is ported from fdlibm, whose `libm`-crate port differs for huge `|y/x|` with
//! `x < 0`). `Math.sin cos tan exp log log10 pow cbrt` are instead served by HotSpot's
//! CPU-specific Intel LIBM stubs, which differ from fdlibm in the last bit on 0.2–8 % of
//! arguments; they are computed with the `libm` crate (a musl/fdlibm port, identical on every
//! target), a known gap of at most one ulp.

mod atan2;

/// `Math.sin(x)` (≤ 1 ulp from HotSpot's stub).
pub fn sin(x: f64) -> f64 {
    libm::sin(x)
}

/// `Math.cos(x)` (≤ 1 ulp from HotSpot's stub).
pub fn cos(x: f64) -> f64 {
    libm::cos(x)
}

/// `Math.tan(x)` (≤ 1 ulp from HotSpot's stub).
pub fn tan(x: f64) -> f64 {
    libm::tan(x)
}

/// `Math.asin(x)` (fdlibm; the `libm` crate's port agrees with `StrictMath` bit for bit).
pub fn asin(x: f64) -> f64 {
    libm::asin(x)
}

/// `Math.acos(x)` (fdlibm; the `libm` crate's port agrees with `StrictMath` bit for bit).
pub fn acos(x: f64) -> f64 {
    libm::acos(x)
}

/// `Math.atan(x)` (fdlibm; the `libm` crate's port agrees with `StrictMath` bit for bit).
pub fn atan(x: f64) -> f64 {
    libm::atan(x)
}

/// `Math.atan2(y, x)` (fdlibm 5.3, bit for bit).
pub fn atan2(y: f64, x: f64) -> f64 {
    atan2::atan2(y, x)
}

/// `Math.exp(x)` (≤ 1 ulp from HotSpot's stub).
pub fn exp(x: f64) -> f64 {
    libm::exp(x)
}

/// `Math.log(x)`, the natural logarithm (≤ 1 ulp from HotSpot's stub).
pub fn log(x: f64) -> f64 {
    libm::log(x)
}

/// `Math.log10(x)` (≤ 1 ulp from HotSpot's stub).
pub fn log10(x: f64) -> f64 {
    libm::log10(x)
}

/// `Math.log(x) / Math.log(2)`, the reference implementation's `log2`.
pub fn log2(x: f64) -> f64 {
    log(x) / log(2.0)
}

/// `Math.sqrt(x)` (correctly rounded).
pub fn sqrt(x: f64) -> f64 {
    x.sqrt()
}

/// `Math.cbrt(x)` (≤ 1 ulp from HotSpot's stub).
pub fn cbrt(x: f64) -> f64 {
    libm::cbrt(x)
}

/// `Math.pow(x, y)`, with Java's special cases (a NaN exponent gives NaN, `±1 ** ±∞` gives
/// NaN, `x ** ±0` gives 1); otherwise ≤ 1 ulp from HotSpot's stub.
pub fn pow(x: f64, y: f64) -> f64 {
    if y == 0.0 {
        return 1.0;
    }
    if y.is_nan() || x.is_nan() {
        return f64::NAN;
    }
    if x.abs() == 1.0 && y.is_infinite() {
        return f64::NAN;
    }
    libm::pow(x, y)
}

/// `Math.hypot(x, y)` (fdlibm, as `StrictMath.hypot`, bit for bit).
pub fn hypot(x: f64, y: f64) -> f64 {
    crate::stdlib::number::java_hypot(x, y)
}

/// Whether this module's function `name` reproduces the reference's JVM bit for bit (`false`
/// for the functions HotSpot serves from CPU-specific stubs).
pub fn is_exact(name: &str) -> bool {
    matches!(name, "asin" | "acos" | "atan" | "atan2" | "hypot" | "sqrt")
}
