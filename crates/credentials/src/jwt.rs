use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::Value;

pub fn jwt_expiry(token: &str) -> Option<i64> {
    let token = token.trim();
    let token = token.strip_prefix("Bearer ").unwrap_or(token).trim();
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 || parts[0].is_empty() || parts[1].is_empty() {
        return None;
    }
    let payload = URL_SAFE_NO_PAD.decode(parts[1].trim_end_matches('=')).ok()?;
    let claims: Value = serde_json::from_slice(&payload).ok()?;
    match claims.get("exp")? {
        Value::Number(n) => n.as_i64().filter(|v| *v > 0).or_else(|| n.as_f64().filter(|v| *v > 0.0).map(|v| v as i64)),
        Value::String(s) => {
            s.parse::<i64>().ok().filter(|v| *v > 0).or_else(|| s.parse::<f64>().ok().filter(|v| *v > 0.0).map(|v| v as i64))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(claims: &str) -> String {
        format!("eyJhbGciOiJIUzI1NiJ9.{}.sig", URL_SAFE_NO_PAD.encode(claims))
    }

    #[test]
    fn reads_exp_claims() {
        assert_eq!(jwt_expiry(&token(r#"{"exp":1700000000}"#)), Some(1_700_000_000));
        assert_eq!(jwt_expiry(&format!("Bearer {}", token(r#"{"exp":1700000000.9}"#))), Some(1_700_000_000));
        assert_eq!(jwt_expiry(&token(r#"{"sub":"x"}"#)), None);
        assert_eq!(jwt_expiry(&token(r#"{"exp":0}"#)), None);
        assert_eq!(jwt_expiry("not-a-jwt"), None);
    }
}
