//! `ActiveSupport::JSON.encode` of a parsed JSON value, as Rails writes the values it read back
//! (a broadcast's payload, a `jsonb` column): keys in order, `<`, `>`, `&`, U+2028 and U+2029
//! escaped, and floats spelled as Ruby's `Float#to_s` spells them (`ruby_float`).

use serde_json::Value;

/// `ActiveSupport::JSON.encode`: `<`, `>`, `&`, U+2028 and U+2029 escaped, floats as Ruby
/// spells them.
pub fn encode(value: &Value) -> String {
    let mut out = String::new();
    write_json(value, &mut out);
    out
}

fn write_json(value: &Value, out: &mut String) {
    match value {
        Value::Number(n) if n.is_f64() => {
            let f = n.as_f64().unwrap_or(0.0);
            out.push_str(&ruby_float(f));
        }
        Value::String(s) => {
            for c in Value::from(s.as_str()).to_string().chars() {
                match c {
                    '<' => out.push_str("\\u003c"),
                    '>' => out.push_str("\\u003e"),
                    '&' => out.push_str("\\u0026"),
                    '\u{2028}' => out.push_str("\\u2028"),
                    '\u{2029}' => out.push_str("\\u2029"),
                    c => out.push(c),
                }
            }
        }
        Value::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(v, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(&Value::from(k.as_str()), out);
                out.push(':');
                write_json(v, out);
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// Ruby's `Float#to_s`: decimal for exponents -4..=14, else `1.0e+20`.
pub fn ruby_float(f: f64) -> String {
    if !f.is_finite() {
        return if f.is_nan() {
            "NaN".into()
        } else if f > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    let sci = format!("{f:e}");
    let (mantissa, exponent) = sci.split_once('e').expect("an exponent");
    let exponent: i32 = exponent.parse().expect("an exponent");
    if (-4..15).contains(&exponent) {
        let plain = format!("{f}");
        if plain.contains('.') {
            plain
        } else {
            format!("{plain}.0")
        }
    } else {
        let mantissa = if mantissa.contains('.') {
            mantissa.to_string()
        } else {
            format!("{mantissa}.0")
        };
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("{mantissa}e{sign}{:02}", exponent.abs())
    }
}

/// `JSON.generate` (the JSON gem, what a `json` column stores and Sidekiq pushes): compact,
/// strings escaped as serde escapes them (no HTML escapes), floats as `json_gem_float` spells
/// them. `None` for a float it would spell in scientific notation, which Rust does not print.
pub fn json_gem_generate(value: &Value) -> Option<String> {
    let mut out = String::new();
    write_gem(value, &mut out)?;
    Some(out)
}

fn write_gem(value: &Value, out: &mut String) -> Option<()> {
    match value {
        Value::Number(n) if n.is_f64() => out.push_str(&json_gem_float(n.as_f64()?)?),
        Value::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_gem(v, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::from(k.as_str()).to_string());
                out.push(':');
                write_gem(v, out)?;
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
    Some(())
}

/// A float as the JSON gem's generator spells it (json 2.10+, `fpconv_dtoa`): the shortest
/// digits, written out as an integer with `.0` while the exponent stays under the digits plus 7
/// (`100.0`), as a decimal while the exponent is above -7 or the number's own exponent under 4
/// (`0.00001`, `0.1234567`). `None` for the scientific spellings and for NaN and infinities
/// (`GeneratorError`).
pub fn json_gem_float(f: f64) -> Option<String> {
    if !f.is_finite() {
        return None;
    }
    let sign = if f.is_sign_negative() { "-" } else { "" };
    if f == 0.0 {
        return Some(format!("{sign}0.0"));
    }
    let sci = format!("{:e}", f.abs());
    let (mantissa, exponent) = sci.split_once('e')?;
    let exponent: i32 = exponent.parse().ok()?;
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let ndigits = i32::try_from(digits.len()).ok()?;
    // `value = digits * 10^k`.
    let k = exponent - (ndigits - 1);
    let exp = exponent.abs();
    if k >= 0 && exp < ndigits + 7 {
        let zeros = "0".repeat(usize::try_from(k).ok()?);
        return Some(format!("{sign}{digits}{zeros}.0"));
    }
    if k < 0 && (k > -7 || exp < 4) {
        let offset = ndigits + k;
        if offset <= 0 {
            let zeros = "0".repeat(usize::try_from(-offset).ok()?);
            return Some(format!("{sign}0.{zeros}{digits}"));
        }
        let (whole, fraction) = digits.split_at(usize::try_from(offset).ok()?);
        return Some(format!("{sign}{whole}.{fraction}"));
    }
    None
}

/// Whether serde writes `f` as the JSON gem does (`0.7`, `1.0`; not `1e-5`, `0.00001` there).
pub fn serde_spells_as_json_gem(f: f64) -> bool {
    json_gem_float(f).is_some_and(|gem| Value::from(f).to_string() == gem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_as_the_json_gem_spells_them() {
        for (f, gem) in [
            (0.7, Some("0.7")),
            (1.0, Some("1.0")),
            (0.0, Some("0.0")),
            (1e-5, Some("0.00001")),
            (1.5e-6, Some("0.0000015")),
            (0.1234567, Some("0.1234567")),
            (100.0, Some("100.0")),
            (-2.5, Some("-2.5")),
            (1e20, None),
            (1e-7, None),
            (f64::NAN, None),
        ] {
            assert_eq!(json_gem_float(f).as_deref(), gem, "{f}");
        }
        assert!(serde_spells_as_json_gem(0.7));
        assert!(!serde_spells_as_json_gem(1e-5));
        assert_eq!(
            json_gem_generate(&serde_json::json!({"t": 1e-5, "s": "<a>", "n": [1, true]}))
                .as_deref(),
            Some(r#"{"t":0.00001,"s":"<a>","n":[1,true]}"#)
        );
    }

    #[test]
    fn floats_as_ruby_spells_them() {
        assert_eq!(ruby_float(1e20), "1.0e+20");
        assert_eq!(ruby_float(1.5e-5), "1.5e-05");
        assert_eq!(ruby_float(2.0), "2.0");
    }

    #[test]
    fn encodes_as_active_support() {
        let value: Value =
            serde_json::from_str(r#"{"b":"<a & b>","a":[1,2.5,null,true]}"#).unwrap();
        assert_eq!(
            encode(&value),
            r#"{"b":"\u003ca \u0026 b\u003e","a":[1,2.5,null,true]}"#
        );
    }
}
