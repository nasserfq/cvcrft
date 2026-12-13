//! Ruby's `Integer` and `Float` as pdf-reader computes with them: integer arithmetic stays exact
//! (`Integer + Integer`), a `Float` on either side makes a `Float`, `/` on two integers floors,
//! comparisons between the two are exact, and `Float#round(n)` rounds as Ruby 3.3's `float.c`
//! does. What Ruby would answer with a `Bignum`, an exception or a value Rust does not model is
//! [`Unsupported`], and the PDF goes to Rails.

use std::cmp::Ordering;

use super::{R, Unsupported};

/// The largest integer every `f64` between it and zero represents exactly (2**53).
const EXACT: i64 = 1 << 53;

#[derive(Clone, Copy, Debug)]
pub enum Num {
    Int(i64),
    Float(f64),
}

use Num::{Float, Int};

fn fail(why: &'static str) -> Unsupported {
    Unsupported(why)
}

impl Num {
    pub const ZERO: Num = Int(0);

    pub fn f64(self) -> f64 {
        match self {
            Int(i) => i as f64,
            Float(f) => f,
        }
    }

    pub fn is_float(self) -> bool {
        matches!(self, Float(_))
    }

    /// An integer Rust can mix with floats as Ruby does (`Integer#to_f` exact).
    fn mixable(i: i64) -> R<f64> {
        if i.unsigned_abs() > EXACT as u64 {
            return Err(fail("an integer past 2**53 next to a float"));
        }
        Ok(i as f64)
    }

    pub fn add(self, other: Num) -> R<Num> {
        Ok(match (self, other) {
            (Int(a), Int(b)) => Int(a.checked_add(b).ok_or(fail("Bignum"))?),
            (a, b) => Float(a.as_mixed()? + b.as_mixed()?),
        })
    }

    pub fn sub(self, other: Num) -> R<Num> {
        Ok(match (self, other) {
            (Int(a), Int(b)) => Int(a.checked_sub(b).ok_or(fail("Bignum"))?),
            (a, b) => Float(a.as_mixed()? - b.as_mixed()?),
        })
    }

    pub fn mul(self, other: Num) -> R<Num> {
        Ok(match (self, other) {
            (Int(a), Int(b)) => Int(a.checked_mul(b).ok_or(fail("Bignum"))?),
            (a, b) => Float(a.as_mixed()? * b.as_mixed()?),
        })
    }

    /// `/`: `Integer#/` floors (and raises `ZeroDivisionError` on 0), a float divides.
    pub fn div(self, other: Num) -> R<Num> {
        Ok(match (self, other) {
            (Int(_), Int(0)) => return Err(fail("ZeroDivisionError")),
            (Int(i64::MIN), Int(-1)) => return Err(fail("Bignum")),
            (Int(a), Int(b)) => Int(floor_div(a, b)),
            (a, b) => Float(a.as_mixed()? / b.as_mixed()?),
        })
    }

    pub fn neg(self) -> R<Num> {
        Ok(match self {
            Int(a) => Int(a.checked_neg().ok_or(fail("Bignum"))?),
            Float(f) => Float(-f),
        })
    }

    pub fn abs(self) -> R<Num> {
        Ok(match self {
            Int(a) => Int(a.checked_abs().ok_or(fail("Bignum"))?),
            Float(f) => Float(f.abs()),
        })
    }

    fn as_mixed(self) -> R<f64> {
        match self {
            Int(i) => Self::mixable(i),
            Float(f) => Ok(f),
        }
    }

    /// `<=>`: `None` where Ruby answers `nil` (a NaN).
    pub fn cmp(self, other: Num) -> R<Option<Ordering>> {
        Ok(match (self, other) {
            (Int(a), Int(b)) => Some(a.cmp(&b)),
            (a, b) => a.as_mixed()?.partial_cmp(&b.as_mixed()?),
        })
    }

    /// `==`.
    pub fn eq(self, other: Num) -> R<bool> {
        Ok(self.cmp(other)? == Some(Ordering::Equal))
    }

    pub fn lt(self, other: Num) -> R<bool> {
        self.ordered(other).map(|o| o == Ordering::Less)
    }

    pub fn le(self, other: Num) -> R<bool> {
        self.ordered(other).map(|o| o != Ordering::Greater)
    }

    pub fn gt(self, other: Num) -> R<bool> {
        self.ordered(other).map(|o| o == Ordering::Greater)
    }

    pub fn ge(self, other: Num) -> R<bool> {
        self.ordered(other).map(|o| o != Ordering::Less)
    }

    /// `<`, `<=`, `>`, `>=` answer false next to a NaN in Ruby; Rust follows no NaN.
    fn ordered(self, other: Num) -> R<Ordering> {
        self.cmp(other)?.ok_or(fail("a NaN compared"))
    }

    pub fn is_zero(self) -> bool {
        match self {
            Int(a) => a == 0,
            Float(f) => f == 0.0,
        }
    }

    /// `to_i`: `Float#to_i` truncates, and raises `FloatDomainError` on a NaN or an infinity.
    pub fn to_i(self) -> R<i64> {
        match self {
            Int(a) => Ok(a),
            Float(f) => float_to_int(f.trunc()),
        }
    }

    /// `to_f`.
    pub fn to_f(self) -> R<Num> {
        Ok(Float(self.as_mixed()?))
    }

    /// `round` (no digits): `Float#round` rounds half away from zero.
    pub fn round(self) -> R<i64> {
        match self {
            Int(a) => Ok(a),
            Float(f) => float_to_int(f.round()),
        }
    }

    /// `floor`.
    pub fn floor(self) -> R<i64> {
        match self {
            Int(a) => Ok(a),
            Float(f) => float_to_int(f.floor()),
        }
    }

    /// `round(ndigits)` with `ndigits > 0`: `Integer#round` keeps the integer.
    pub fn round_digits(self, ndigits: i32) -> R<Num> {
        match self {
            Int(a) => Ok(Int(a)),
            Float(f) => Ok(Float(float_round(f, ndigits)?)),
        }
    }
}

fn floor_div(a: i64, b: i64) -> i64 {
    let q = a / b;
    if (a % b != 0) && ((a < 0) != (b < 0)) {
        q - 1
    } else {
        q
    }
}

fn float_to_int(f: f64) -> R<i64> {
    if !f.is_finite() {
        return Err(fail("FloatDomainError"));
    }
    if f.abs() >= 9.2e18 {
        return Err(fail("Bignum"));
    }
    Ok(f as i64)
}

/// `frexp`'s exponent: `x = m * 2**e` with `0.5 <= |m| < 1`.
fn frexp_exp(x: f64) -> i32 {
    if x == 0.0 || !x.is_finite() {
        return 0;
    }
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32;
    if exp == 0 {
        // Subnormal: scale up first.
        frexp_exp(x * 2f64.powi(64)) - 64
    } else {
        exp - 1022
    }
}

/// `rb_float_round` for `ndigits` between 1 and 14, the default `half: :up` mode.
fn float_round(number: f64, ndigits: i32) -> R<f64> {
    if !(1..=14).contains(&ndigits) {
        return Err(fail("round digits Rust does not port"));
    }
    if number.is_nan() || number.is_infinite() {
        // `Float#round(n)` answers the NaN or the infinity itself.
        return Err(fail("rounding a NaN or an infinity"));
    }
    if number == 0.0 {
        return Ok(number);
    }
    let binexp = frexp_exp(number);
    // float_round_overflow: the number has no digits past `ndigits` places.
    const FLOAT_DIG: i32 = 15 + 2;
    let limit = if binexp > 0 {
        binexp / 4
    } else {
        binexp / 3 - 1
    };
    if ndigits >= FLOAT_DIG - limit {
        return Ok(number);
    }
    // float_round_underflow.
    let under = if binexp > 0 {
        binexp / 3 + 1
    } else {
        binexp / 4
    };
    if number > 0.0 && ndigits < -under {
        return Ok(0.0);
    }
    let s = 10f64.powi(ndigits);
    Ok(round_half_up(number, s) / s)
}

/// `round_half_up(x, s)` in float.c.
fn round_half_up(x: f64, s: f64) -> f64 {
    let xs = x * s;
    let mut f = xs.round();
    if s == 1.0 {
        return f;
    }
    if x > 0.0 {
        if (f + 0.5) / s <= x {
            f += 1.0;
        }
    } else if (f - 0.5) / s >= x {
        f -= 1.0;
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_as_ruby() {
        // `x.round(n)` in Ruby 3.3.
        for (x, n, ruby) in [
            (2.675, 2, 2.68),
            (1.23456789012345, 10, 1.2345678901),
            (12.000000000000002, 10, 12.0),
            (9.999999999999999e-11, 10, 1e-10),
            (0.5, 2, 0.5),
            (-2.675, 2, -2.68),
            (1.005, 2, 1.01),
            (8.000_000_000_005, 10, 8.0),
        ] {
            assert_eq!(float_round(x, n).unwrap(), ruby, "{x}.round({n})");
        }
    }

    #[test]
    fn integer_division_floors() {
        assert_eq!(Int(-7).div(Int(2)).unwrap().to_i().unwrap(), -4);
        assert_eq!(Int(7).div(Int(-2)).unwrap().to_i().unwrap(), -4);
        assert_eq!(Int(7).div(Int(2)).unwrap().to_i().unwrap(), 3);
        assert!(Int(1).div(Int(0)).is_err());
        assert!(Int(1).div(Float(0.0)).unwrap().f64().is_infinite());
    }
}
