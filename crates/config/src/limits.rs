pub fn parse_memory_size(text: &str) -> Result<u64, String> {
    let lower = text.trim().to_ascii_lowercase();
    let fail = |reason: &str| format!("invalid memory limit {text:?}: {reason}");
    if lower.is_empty() {
        return Err(fail("empty"));
    }
    let split = lower.find(|ch: char| !ch.is_ascii_digit() && ch != '.').unwrap_or(lower.len());
    let (number, unit) = (&lower[..split], lower[split..].trim());
    let multiplier: f64 = match unit {
        "" | "b" => 1.0,
        "k" | "kib" => 1024.0,
        "kb" => 1e3,
        "m" | "mib" => 1024.0 * 1024.0,
        "mb" => 1e6,
        "g" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "gb" => 1e9,
        "t" | "tib" => 1024.0_f64.powi(4),
        "tb" => 1e12,
        other => return Err(fail(&format!("unknown unit {other:?}"))),
    };
    if number.is_empty() {
        return Err(fail("missing number"));
    }
    let value: f64 = number.parse().map_err(|_| fail("not a number"))?;
    Ok((value * multiplier) as u64)
}

pub fn parse_cpu(text: &str) -> Result<f64, String> {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return Ok(0.0);
    }
    let fail = |reason: &str| format!("invalid cpu limit {text:?}: {reason}");
    let (number, scale) = match lower.strip_suffix('m') {
        Some(millis) => (millis, 1000.0),
        None => (lower.as_str(), 1.0),
    };
    let value: f64 = number.parse().map_err(|_| fail("not a number"))?;
    if value < 0.0 || !value.is_finite() {
        return Err(fail("negative"));
    }
    Ok(value / scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_units() {
        assert_eq!(parse_memory_size("512m"), Ok(512 << 20));
        assert_eq!(parse_memory_size("1.5GiB"), Ok(1_610_612_736));
        assert_eq!(parse_memory_size("2gb"), Ok(2_000_000_000));
        assert_eq!(parse_memory_size("1024"), Ok(1024));
        assert!(parse_memory_size("").is_err());
        assert!(parse_memory_size("m").is_err());
        assert!(parse_memory_size("5 parsecs").is_err());
    }

    #[test]
    fn cpu_quota() {
        assert_eq!(parse_cpu("500m"), Ok(0.5));
        assert_eq!(parse_cpu("2"), Ok(2.0));
        assert_eq!(parse_cpu(""), Ok(0.0));
        assert!(parse_cpu("-1").is_err());
        assert!(parse_cpu("lots").is_err());
    }
}
