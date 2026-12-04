//! Durations on the command line and in the environment: `30d`, `10s`,
//! `1h30m`, `2 weeks` or ISO 8601 (`P30D`). Days are 24 hours.

use std::time::Duration;

use jiff::{Span, SpanRelativeTo};

pub fn parse(input: &str) -> Result<Duration, String> {
    let span: Span = input
        .parse()
        .map_err(|error| format!("invalid duration `{input}`: {error}"))?;
    let duration = span
        .to_duration(SpanRelativeTo::days_are_24_hours())
        .map_err(|error| format!("invalid duration `{input}`: {error}"))?;
    Duration::try_from(duration).map_err(|_| format!("the duration `{input}` must not be negative"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_friendly_and_iso_durations() {
        assert_eq!(parse("30d"), Ok(Duration::from_secs(30 * 86_400)));
        assert_eq!(parse("10s"), Ok(Duration::from_secs(10)));
        assert_eq!(parse("1h30m"), Ok(Duration::from_secs(5_400)));
        assert_eq!(parse("2 weeks"), Ok(Duration::from_secs(14 * 86_400)));
        assert_eq!(parse("P30D"), Ok(Duration::from_secs(30 * 86_400)));
        assert_eq!(parse("0s"), Ok(Duration::ZERO));
        assert_eq!(parse("500ms"), Ok(Duration::from_millis(500)));
    }

    #[test]
    fn rejects_months_garbage_and_negatives() {
        // A month has no fixed length.
        assert!(parse("1mo").is_err());
        assert!(parse("soon").is_err());
        assert!(parse("-1d").is_err());
    }
}
