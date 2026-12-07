//! The one-term duration grammar used by the configuration file.

use std::time::Duration;

use serde::{Deserialize, Deserializer};

/// Why a duration string is invalid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DurationError {
    /// The value does not have the form `<u64><unit>`.
    #[error("duration must be one decimal integer followed by ms, s, m or h")]
    Grammar,
    /// A zero duration is not meaningful for any configured timeout or backoff.
    #[error("duration must be greater than zero")]
    Zero,
    /// The value does not fit in `Duration`.
    #[error("duration is too large")]
    Overflow,
}

/// Parses `<u64><unit>` where unit is `ms`, `s`, `m` or `h`.
///
/// # Errors
/// Returns [`DurationError`] for malformed, zero or overflowing values.
pub fn parse(text: &str) -> Result<Duration, DurationError> {
    let split = text
        .bytes()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(text.len());
    let (digits, unit) = text.split_at(split);
    if digits.is_empty() {
        return Err(DurationError::Grammar);
    }
    let value: u64 = digits.parse().map_err(|_| DurationError::Grammar)?;
    if value == 0 {
        return Err(DurationError::Zero);
    }
    match unit {
        "ms" => Ok(Duration::from_millis(value)),
        "s" => Ok(Duration::from_secs(value)),
        "m" => value
            .checked_mul(60)
            .map(Duration::from_secs)
            .ok_or(DurationError::Overflow),
        "h" => value
            .checked_mul(60 * 60)
            .map(Duration::from_secs)
            .ok_or(DurationError::Overflow),
        _ => Err(DurationError::Grammar),
    }
}

/// Serde deserializer for the duration grammar.
///
/// # Errors
/// Returns a serde error when the value is not a string or violates the grammar.
pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
where
    D: Deserializer<'de>,
{
    let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
    parse(&text).map_err(serde::de::Error::custom)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{DurationError, parse};

    #[test]
    fn parses_every_unit() {
        assert_eq!(parse("1ms"), Ok(Duration::from_millis(1)));
        assert_eq!(parse("2s"), Ok(Duration::from_secs(2)));
        assert_eq!(parse("3m"), Ok(Duration::from_secs(180)));
        assert_eq!(parse("4h"), Ok(Duration::from_secs(14_400)));
    }

    #[test]
    fn refuses_compound_zero_and_bad_units() {
        assert_eq!(parse("1h30m"), Err(DurationError::Grammar));
        assert_eq!(parse("0s"), Err(DurationError::Zero));
        assert_eq!(parse("1d"), Err(DurationError::Grammar));
        assert_eq!(parse("s"), Err(DurationError::Grammar));
    }
}
