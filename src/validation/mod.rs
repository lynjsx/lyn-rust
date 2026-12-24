//! Fail-closed input validation returning only validated keys and structured HTTP 422 errors (H-23).
//! - Numeric rules (`min`, `max`, `between`) check numeric value when `integer` or `numeric` is declared,
//!   and string/array length otherwise.
//! - Unknown validation rules fail closed with an explicit error (never silently pass).

use std::collections::BTreeMap;

use crate::http::rpc::RpcError;
use crate::json::Json;

#[derive(Debug, Clone)]
pub struct ValidationError {
    pub message: String,
    pub errors: BTreeMap<String, Vec<String>>,
}

impl ValidationError {
    pub fn to_rpc_error(&self) -> RpcError {
        let mut map = Json::object();
        for (field, msgs) in &self.errors {
            map.insert(
                field.clone(),
                Json::Array(msgs.iter().map(|m| Json::Str(m.clone())).collect()),
            );
        }
        RpcError::with_data(422, self.message.clone(), map)
    }
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ValidationError: {}", self.message)
    }
}

impl std::error::Error for ValidationError {}

/// Validates `data` against pipe-delimited rules (e.g. `"required|string|min:3|max:80"`).
/// Returns ONLY the keys specified in `rules` (mass-assignment safe).
pub fn validate(
    data: &Json,
    rules: &[(&str, &str)],
) -> Result<BTreeMap<String, Json>, ValidationError> {
    let mut validated = BTreeMap::new();
    let mut errors: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for &(field, rule_str) in rules {
        let parts: Vec<&str> = rule_str
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let val = data.get(field);

        let is_nullable = parts.iter().any(|&r| r == "nullable");
        let is_sometimes = parts.iter().any(|&r| r == "sometimes");
        let is_numeric_field = parts.iter().any(|&r| r == "integer" || r == "numeric");

        if is_sometimes && val.is_none() {
            continue;
        }
        if is_nullable && matches!(val, None | Some(Json::Null)) {
            validated.insert(field.to_string(), Json::Null);
            continue;
        }

        let mut field_errs = Vec::new();
        for rule in &parts {
            if matches!(*rule, "nullable" | "sometimes") {
                continue;
            }
            let (name, arg) = match rule.split_once(':') {
                Some((n, a)) => (n, Some(a)),
                None => (*rule, None),
            };
            if let Err(msg) = check_rule(field, val, data, name, arg, is_numeric_field) {
                field_errs.push(msg);
            }
        }

        if field_errs.is_empty() {
            if let Some(v) = val {
                validated.insert(field.to_string(), v.clone());
            }
        } else {
            errors.insert(field.to_string(), field_errs);
        }
    }

    if errors.is_empty() {
        Ok(validated)
    } else {
        let first_msg = errors
            .values()
            .next()
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_else(|| "Validation failed".to_string());
        Err(ValidationError {
            message: first_msg,
            errors,
        })
    }
}

fn check_rule(
    field: &str,
    val: Option<&Json>,
    all: &Json,
    name: &str,
    arg: Option<&str>,
    is_numeric_field: bool,
) -> Result<(), String> {
    match name {
        "required" => {
            let missing = match val {
                None | Some(Json::Null) => true,
                Some(Json::Str(s)) => s.trim().is_empty(),
                Some(Json::Array(a)) => a.is_empty(),
                _ => false,
            };
            if missing {
                return Err(format!("The {} field is required.", field));
            }
        }
        "string" => {
            if let Some(v) = val {
                if !matches!(v, Json::Str(_)) {
                    return Err(format!("The {} field must be a string.", field));
                }
            }
        }
        "integer" => {
            if let Some(v) = val {
                let ok = match v {
                    Json::Int(_) => true,
                    Json::Str(s) => s.trim_matches(' ').parse::<i64>().is_ok(),
                    _ => false,
                };
                if !ok {
                    return Err(format!("The {} field must be an integer.", field));
                }
            }
        }
        "numeric" => {
            if let Some(v) = val {
                if extract_number(v).is_none() {
                    return Err(format!("The {} field must be a number.", field));
                }
            }
        }
        "boolean" => {
            if let Some(v) = val {
                let ok = match v {
                    Json::Bool(_) => true,
                    Json::Int(0 | 1) => true,
                    Json::Str(s) => matches!(s.as_str(), "true" | "false" | "0" | "1"),
                    _ => false,
                };
                if !ok {
                    return Err(format!("The {} field must be a boolean.", field));
                }
            }
        }
        "array" => {
            if let Some(v) = val {
                if !matches!(v, Json::Array(_)) {
                    return Err(format!("The {} field must be an array.", field));
                }
            }
        }
        "email" => {
            if val.is_some_and(|v| !v.as_str().is_some_and(is_email)) {
                return Err(format!("The {} field must be a valid email address.", field));
            }
        }
        "url" => {
            if let Some(Json::Str(s)) = val {
                if !is_url(s) {
                    return Err(format!("The {} field must be a valid http(s) URL.", field));
                }
            } else if val.is_some() {
                return Err(format!("The {} field must be a valid URL.", field));
            }
        }
        "min" => {
            let min_val: f64 = arg
                .and_then(|a| a.parse().ok())
                .ok_or_else(|| format!("Invalid min rule parameter on {}", field))?;
            if let Some(v) = val {
                if is_numeric_field {
                    let n = extract_number(v).ok_or_else(|| format!("The {} field must be numeric.", field))?;
                    if n < min_val {
                        return Err(format!("The {} field must be at least {}.", field, min_val));
                    }
                } else {
                    let len = measure_len(v) as f64;
                    if len < min_val {
                        return Err(format!("The {} field must be at least {} characters/items.", field, min_val));
                    }
                }
            }
        }
        "max" => {
            let max_val: f64 = arg
                .and_then(|a| a.parse().ok())
                .ok_or_else(|| format!("Invalid max rule parameter on {}", field))?;
            if let Some(v) = val {
                if is_numeric_field {
                    let n = extract_number(v).ok_or_else(|| format!("The {} field must be numeric.", field))?;
                    if n > max_val {
                        return Err(format!("The {} field must not exceed {}.", field, max_val));
                    }
                } else {
                    let len = measure_len(v) as f64;
                    if len > max_val {
                        return Err(format!("The {} field must not exceed {} characters/items.", field, max_val));
                    }
                }
            }
        }
        "between" => {
            let (lo, hi) = arg
                .and_then(|a| a.split_once(','))
                .and_then(|(l, h)| Some((l.trim().parse::<f64>().ok()?, h.trim().parse::<f64>().ok()?)))
                .ok_or_else(|| format!("Invalid between rule parameter on {}", field))?;
            if let Some(v) = val {
                let actual = if is_numeric_field {
                    extract_number(v).ok_or_else(|| format!("The {} field must be numeric.", field))?
                } else {
                    measure_len(v) as f64
                };
                if actual < lo || actual > hi {
                    return Err(format!("The {} field must be between {} and {}.", field, lo, hi));
                }
            }
        }
        "in" => {
            let allowed: Vec<&str> = arg.unwrap_or("").split(',').map(str::trim).collect();
            if let Some(v) = val {
                let s = v.to_string_value();
                if !allowed.iter().any(|a| *a == s) {
                    return Err(format!("The selected {} is invalid.", field));
                }
            }
        }
        "not_in" => {
            let blocked: Vec<&str> = arg.unwrap_or("").split(',').map(str::trim).collect();
            if let Some(v) = val {
                let s = v.to_string_value();
                if blocked.iter().any(|b| *b == s) {
                    return Err(format!("The selected {} is disallowed.", field));
                }
            }
        }
        // (a list or an object isn't made of letters, whatever is in it)
        "alpha" => {
            if val.is_some_and(|v| !v.as_str().is_some_and(|s| s.chars().all(char::is_alphabetic))) {
                return Err(format!("The {} field must only contain letters.", field));
            }
        }
        "alpha_num" => {
            if val.is_some_and(|v| !v.as_str().is_some_and(|s| s.chars().all(char::is_alphanumeric))) {
                return Err(format!("The {} field must only contain letters and numbers.", field));
            }
        }
        "uuid" => {
            let is_uuid = |s: &str| {
                let parts: Vec<&str> = s.split('-').collect();
                parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12]) && parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_hexdigit()))
            };
            if val.is_some_and(|v| !v.as_str().is_some_and(is_uuid)) {
                return Err(format!("The {} field must be a valid UUID.", field));
            }
        }
        "confirmed" => {
            let confirm_key = format!("{}_confirmation", field);
            if val != all.get(&confirm_key) {
                return Err(format!("The {} confirmation does not match.", field));
            }
        }
        // H-23: Unknown rules ALWAYS fail closed!
        unknown => {
            return Err(format!("Unknown validation rule '{}' on field '{}'", unknown, field));
        }
    }
    Ok(())
}

/// A number: neither "NaN", which is under no maximum and above no minimum, nor one without an end.
fn extract_number(v: &Json) -> Option<f64> {
    match v {
        Json::Int(i) => Some(*i as f64),
        Json::Float(f) => Some(*f),
        Json::Str(s) => s.trim_matches(' ').parse::<f64>().ok(),
        _ => None,
    }
    .filter(|n| n.is_finite())
}

/// One email address. Letters of every alphabet will do, but nothing that begins another address, a name or a header.
pub(crate) fn is_email(s: &str) -> bool {
    s.len() <= 254
        && !s.contains(|c: char| c.is_whitespace() || c.is_control() || "<>,;:\"()[]\\".contains(c))
        && s.split_once('@').is_some_and(|(who, at)| !who.is_empty() && !at.contains('@') && at.contains('.') && at.split('.').all(|part| !part.is_empty()))
}

/// An address on the web, with a host in it.
fn is_url(s: &str) -> bool {
    s.strip_prefix("http://").or_else(|| s.strip_prefix("https://")).is_some_and(|s| !s.is_empty() && !s.starts_with(['/', '?', '#', ':', '@'])) && !s.contains(|c: char| c.is_whitespace() || c.is_control())
}

fn measure_len(v: &Json) -> usize {
    match v {
        Json::Str(s) => s.chars().count(),
        Json::Array(a) => a.len(),
        Json::Object(o) => o.len(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_rules_and_unknown_rules_fail_closed() {
        let mut data = Json::object();
        data.insert("age", Json::Int(20));
        data.insert("extra_admin", Json::Bool(true));

        let ok = validate(&data, &[("age", "required|integer|min:18|max:120")]).unwrap();
        assert_eq!(ok.get("age"), Some(&Json::Int(20)));
        assert!(!ok.contains_key("extra_admin"));

        // Numeric min:18 rejects 9 (not string length!)
        let mut young = Json::object();
        young.insert("age", Json::Int(9));
        assert!(validate(&young, &[("age", "required|integer|min:18")]).is_err());

        // Unknown rule fails closed (H-23)
        let err = validate(&data, &[("age", "required|nonexistent_rule")]).unwrap_err();
        assert_eq!(err.to_rpc_error().status, 422);
        assert_eq!(err.to_string(), "ValidationError: Unknown validation rule 'nonexistent_rule' on field 'age'");
    }

    /// Each rule with what it takes and what it refuses.
    #[test]
    fn every_rule() {
        let fits: &[(&str, &[&str], &[&str])] = &[
            ("required", &[r#""a""#, "0", "false", "[0]", "{}"], &["null", r#""""#, r#"" \n""#, "[]"]),
            ("string", &[r#""""#, r#""é""#], &["1", "null", "[]"]),
            ("integer", &["7", "-1", r#"" 12 ""#], &["1.5", r#""1.5""#, r#""x""#, "true", "9223372036854775808", r#""12\t""#]),
            ("numeric", &["7", "1.5", r#""1.5""#, r#""-2e3 ""#], &[r#""x""#, "true", "null", "[1]", r#""NaN""#, r#""inf""#, r#""-Infinity""#, r#""1e999""#]),
            ("boolean", &["true", "0", "1", r#""false""#, r#""1""#], &["2", r#""yes""#, "null", "[]"]),
            ("array", &["[]", "[1]"], &["{}", r#""a""#]),
            ("email", &[r#""ann@example.com""#, r#""zoë@bücher.example""#], &[r#""ann""#, r#""ann@local""#, r#""a b@example.com""#, "7", r#""@example.com""#, r#""ann@example..com""#, r#""ann@.com""#, r#""ann@example.""#, r#""ann@example.com,bob@example.com""#, r#""ann,bob@example.com""#, r#""ann@example.com@example.net""#, r#""Ann <ann@example.com>""#, r#""ann\u0000@example.com""#, "null"]),
            ("url", &[r#""https://lynjsx.com""#, r#""http://a""#, r#""https://bücher.example:8080/é?a=b%20c""#], &[r#""javascript:alert(1)""#, r#""ftp://a""#, r#""""#, "7", r#""https://""#, r#""https:///etc/passwd""#, r#""http://?x""#, r#""http://a b""#, r#""http://a\u0000""#, "null"]),
            ("min:2", &[r#""éé""#, "[1,2]", r#"{"a":1,"b":2}"#], &[r#""é""#, "[1]", "7"]),
            ("max:2", &[r#""éé""#, "[]", "7"], &[r#""abc""#, "[1,2,3]"]),
            ("integer|max:2", &["2", r#""2""#], &["3", r#""3""#, r#""x""#]),
            ("numeric|min:0.5", &["0.5"], &["0.4", "true"]),
            ("between:1, 3", &[r#""a""#, "[1,2,3]"], &[r#""""#, r#""abcd""#]),
            ("numeric|between:1,3", &["1", "2.5", r#""3""#], &["0", "3.1", r#""x""#, r#""NaN""#]),
            ("in:red, green,1", &[r#""red""#, r#""green""#, "1"], &[r#""blue""#, r#""Red""#, r#""""#]),
            ("not_in:root,admin", &[r#""ann""#], &[r#""root""#, r#""admin""#]),
            ("alpha", &[r#""Zoë""#], &[r#""a1""#, r#""a b""#, "7", r#"["a"]"#, r#"{"a":1}"#]),
            ("alpha_num", &[r#""Zoë1""#], &[r#""a-b""#, "7", r#"["a"]"#]),
            ("uuid", &[r#""123e4567-e89b-12d3-a456-426614174000""#], &[r#""123e4567e89b12d3a456426614174000""#, r#""123e4567-e89b-12d3-a456-42661417400g""#, r#""x""#, "7", "[]"]),
            ("min:x", &[], &["1"]), ("max", &[], &["1"]), ("between:1", &[], &["1"]), ("between:a,b", &[], &["1"]),
        ];
        let with = |rule: &str, value: &str| validate(&Json::parse(&format!(r#"{{"f":{value}}}"#)).unwrap(), &[("f", rule)]);
        for (rule, right, wrong) in fits {
            for v in *right {
                assert_eq!(with(rule, v).map(|m| m["f"].clone()).map_err(|e| e.message), Ok(Json::parse(v).unwrap()), "{rule} {v}");
            }
            for v in *wrong {
                let e = with(rule, v).unwrap_err();
                assert!(e.message.contains(" f ") || e.message.ends_with(" f"), "{rule} {v}: {}", e.message);
            }
        }
        // A line break after what fits is a part of the value: it would go with it into a header, a log or the name of a file
        for (rule, fits) in [("integer", "12"), ("numeric", "1.5"), ("boolean", "true"), ("in:red,green", "red"), ("email", "ann@example.com"), ("url", "https://lynjsx.com/a"), ("uuid", "123e4567-e89b-12d3-a456-426614174000"), ("alpha", "Zoë"), ("alpha_num", "Zoë1")] {
            assert!(with(rule, &format!("\"{fits}\"")).is_ok(), "{rule}");
            for end in ["\\n", "\\r\\n", "\\u2028", "\\u0000"] {
                assert!(with(rule, &format!("\"{fits}{end}\"")).is_err(), "{rule}: {fits}{end}");
            }
        }
        // A field that isn't there: only `required` minds, and what may be left out stays out
        let none = Json::object();
        assert!(validate(&none, &[("f", "string|integer|email|url|min:3|uuid")]).unwrap().is_empty());
        assert!(validate(&none, &[("f", "sometimes|required")]).unwrap().is_empty());
        assert_eq!(validate(&none, &[("f", "nullable|required|string")]).unwrap()["f"], Json::Null);
        assert_eq!(validate(&none, &[("f", "required")]).unwrap_err().message, "The f field is required.");
        // The same value twice, and each field's errors with all it broke
        let twice = Json::parse(r#"{"p":"abc","p_confirmation":"abc","q":"abc","q_confirmation":"abd"}"#).unwrap();
        assert!(validate(&twice, &[("p", "confirmed")]).is_ok());
        let e = validate(&twice, &[("p", "integer|min:5"), ("q", "confirmed|max:2")]).unwrap_err();
        assert_eq!((e.errors["p"].len(), e.errors["q"].len(), e.message.as_str()), (2, 2, "The p field must be an integer."));
        assert_eq!(e.to_rpc_error().data.unwrap()["q"][0].as_str(), Some("The q confirmation does not match."));
    }
}
