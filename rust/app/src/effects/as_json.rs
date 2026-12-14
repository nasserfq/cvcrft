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

#[cfg(test)]
mod tests {
    use super::*;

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
