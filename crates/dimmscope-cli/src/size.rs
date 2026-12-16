//! Memory size (`1G`, `512MiB`, `75%`, `0`) and duration (`90`, `30m`,
//! `8h`, `1h30m`) parsing.

use dimmscope_core::DimmScopeError;

/// A requested test size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemorySize {
    /// An exact number of bytes.
    Bytes(u64),
    /// A percentage (1-100) of currently available memory.
    PercentAvailable(u8),
}

/// Share of available memory used when the size is given as `0`.
pub const AUTO_PERCENT: u8 = 90;

impl MemorySize {
    /// Resolve to bytes given the currently available memory.
    pub fn resolve(&self, available_bytes: u64) -> u64 {
        match *self {
            MemorySize::Bytes(b) => b,
            MemorySize::PercentAvailable(p) => {
                // Round down to whole MiB.
                let bytes = (available_bytes as u128 * u128::from(p) / 100) as u64;
                bytes & !((1 << 20) - 1)
            }
        }
    }
}

impl std::fmt::Display for MemorySize {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MemorySize::Bytes(b) => write!(f, "{b} bytes"),
            MemorySize::PercentAvailable(p) => write!(f, "{p}% of available memory"),
        }
    }
}

/// Parse a size such as `1G`, `512M`, `64KiB`, `1073741824`, `75%`, or `0`
/// (= [`AUTO_PERCENT`]% of available memory). Units are binary (1K = 1024).
pub fn parse_size(input: &str) -> Result<MemorySize, DimmScopeError> {
    let err = |m: &str| DimmScopeError::ConfigError(format!("invalid size '{input}': {m}"));
    let s = input.trim().to_ascii_lowercase().replace('_', "");
    if s.is_empty() {
        return Err(err("empty"));
    }
    if let Some(p) = s.strip_suffix('%') {
        let p: u8 = p.trim().parse().map_err(|_| err("expected 1-100%"))?;
        if p == 0 || p > 100 {
            return Err(err("percentage must be between 1 and 100"));
        }
        return Ok(MemorySize::PercentAvailable(p));
    }
    let digits_end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (num, unit) = s.split_at(digits_end);
    if num.is_empty() {
        return Err(err("expected a number"));
    }
    let n: u64 = num.parse().map_err(|_| err("number too large"))?;
    let shift = match unit.trim() {
        "" | "b" => 0,
        "k" | "kb" | "kib" => 10,
        "m" | "mb" | "mib" => 20,
        "g" | "gb" | "gib" => 30,
        "t" | "tb" | "tib" => 40,
        _ => return Err(err("unknown unit (use K, M, G or T)")),
    };
    if n == 0 {
        return Ok(MemorySize::PercentAvailable(AUTO_PERCENT));
    }
    let bytes = n
        .checked_shl(shift)
        .filter(|b| b >> shift == n)
        .ok_or_else(|| err("too large"))?;
    if bytes < 8 {
        return Err(err("must be at least 8 bytes"));
    }
    Ok(MemorySize::Bytes(bytes))
}

/// Longest accepted duration: 30 days.
pub const MAX_DURATION_SECS: u64 = 30 * 24 * 3600;

/// Parse a duration: plain seconds (`3600`) or units `s`, `m`, `h`, `d`,
/// combinable (`1h30m`, `2h 15m`). Returns seconds.
pub fn parse_duration(input: &str) -> Result<u64, DimmScopeError> {
    let err = |m: &str| DimmScopeError::ConfigError(format!("invalid duration '{input}': {m}"));
    let s: String = input
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_')
        .collect();
    if s.is_empty() {
        return Err(err("empty"));
    }
    if s.chars().all(|c| c.is_ascii_digit()) {
        let n: u64 = s.parse().map_err(|_| err("number too large"))?;
        return if n > MAX_DURATION_SECS {
            Err(err("longer than 30 days"))
        } else {
            Ok(n)
        };
    }
    let mut total: u64 = 0;
    let mut num = String::new();
    let mut last_unit = u64::MAX;
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => return Err(err("use s, m, h or d")),
        };
        if num.is_empty() {
            return Err(err("unit without a number"));
        }
        if unit >= last_unit {
            return Err(err("units must go from largest to smallest"));
        }
        last_unit = unit;
        let n: u64 = num.parse().map_err(|_| err("number too large"))?;
        total = n
            .checked_mul(unit)
            .and_then(|v| total.checked_add(v))
            .ok_or_else(|| err("too large"))?;
        num.clear();
    }
    if !num.is_empty() {
        return Err(err("number without a unit at the end"));
    }
    if total > MAX_DURATION_SECS {
        return Err(err("longer than 30 days"));
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("3600").unwrap(), 3600);
        assert_eq!(parse_duration("90s").unwrap(), 90);
        assert_eq!(parse_duration("30m").unwrap(), 1800);
        assert_eq!(parse_duration("8h").unwrap(), 8 * 3600);
        assert_eq!(parse_duration("1h30m").unwrap(), 5400);
        assert_eq!(parse_duration(" 2H 15M ").unwrap(), 8100);
        assert_eq!(parse_duration("1d").unwrap(), 86_400);
        assert_eq!(parse_duration("0").unwrap(), 0);
        for bad in [
            "",
            "h",
            "1x",
            "30m1h",
            "1h1h",
            "5m3",
            "31d",
            "-1",
            "1.5h",
            "99999999999999999999",
        ] {
            assert!(parse_duration(bad).is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn parses_units() {
        assert_eq!(parse_size("1G").unwrap(), MemorySize::Bytes(1 << 30));
        assert_eq!(parse_size("512m").unwrap(), MemorySize::Bytes(512 << 20));
        assert_eq!(parse_size("64KiB").unwrap(), MemorySize::Bytes(64 << 10));
        assert_eq!(parse_size(" 2 GB ").unwrap(), MemorySize::Bytes(2 << 30));
        assert_eq!(parse_size("4096").unwrap(), MemorySize::Bytes(4096));
        assert_eq!(parse_size("1_024").unwrap(), MemorySize::Bytes(1024));
        assert_eq!(parse_size("1T").unwrap(), MemorySize::Bytes(1 << 40));
    }

    #[test]
    fn parses_percent_and_auto() {
        assert_eq!(parse_size("75%").unwrap(), MemorySize::PercentAvailable(75));
        assert_eq!(
            parse_size("0").unwrap(),
            MemorySize::PercentAvailable(AUTO_PERCENT)
        );
        assert_eq!(MemorySize::PercentAvailable(50).resolve(10 << 20), 5 << 20);
    }

    #[test]
    fn rejects_garbage() {
        for bad in [
            "",
            "G",
            "1X",
            "-1G",
            "1.5G",
            "0%",
            "101%",
            "4",
            "99999999999999999999",
            "20000000T",
        ] {
            assert!(parse_size(bad).is_err(), "accepted {bad}");
        }
    }
}
