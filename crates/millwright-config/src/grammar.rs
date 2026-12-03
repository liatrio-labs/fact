//! The duration and amount grammars (`docs/specs/0002-agent-files.md`, "Durations and amounts").
//!
//! A duration is `^\d+(s|m|h|d)$`. An amount is `^\d+(\.\d{1,2})?usd$`. Each parser returns a
//! value for every accepted string. Each printer returns the canonical spelling, and the
//! canonical spelling parses back to the same value.

use std::fmt;
use std::time::Duration;

use thiserror::Error;

const DAY: u64 = 86_400;
const HOUR: u64 = 3_600;
const MINUTE: u64 = 60;

/// Why a string is not a duration or an amount.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GrammarError {
    /// The text does not match the grammar. `hint` is a corrected spelling when one is clear.
    #[error("not in the required form")]
    Malformed {
        /// A corrected spelling, when the input is one clear mistake away from the grammar.
        hint: Option<String>,
    },
    /// The number is too large to represent.
    #[error("too large")]
    Overflow,
}

/// An amount of US dollars, in cents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Amount {
    cents: u64,
}

impl Amount {
    /// An amount from a number of cents.
    #[must_use]
    pub const fn from_cents(cents: u64) -> Amount {
        Amount { cents }
    }

    /// The amount in cents.
    #[must_use]
    pub const fn cents(self) -> u64 {
        self.cents
    }
}

impl fmt::Display for Amount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let dollars = self.cents / 100;
        let cents = self.cents % 100;
        if cents == 0 {
            write!(f, "{dollars}usd")
        } else {
            write!(f, "{dollars}.{cents:02}usd")
        }
    }
}

/// Parses a duration such as `90s`, `30m`, `2h`, or `1d`.
pub fn parse_duration(text: &str) -> Result<Duration, GrammarError> {
    let Some(unit) = text.chars().last() else {
        return Err(duration_malformed(text));
    };
    let (digits, multiplier) = match unit {
        's' => (&text[..text.len() - 1], 1),
        'm' => (&text[..text.len() - 1], MINUTE),
        'h' => (&text[..text.len() - 1], HOUR),
        'd' => (&text[..text.len() - 1], DAY),
        _ => return Err(duration_malformed(text)),
    };
    if !is_digits(digits) {
        return Err(duration_malformed(text));
    }
    let number: u64 = digits.parse().map_err(|_| GrammarError::Overflow)?;
    number
        .checked_mul(multiplier)
        .map(Duration::from_secs)
        .ok_or(GrammarError::Overflow)
}

/// The canonical spelling of a duration: the largest unit that divides it exactly.
#[must_use]
pub fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds == 0 {
        "0s".to_owned()
    } else if seconds.is_multiple_of(DAY) {
        format!("{}d", seconds / DAY)
    } else if seconds.is_multiple_of(HOUR) {
        format!("{}h", seconds / HOUR)
    } else if seconds.is_multiple_of(MINUTE) {
        format!("{}m", seconds / MINUTE)
    } else {
        format!("{seconds}s")
    }
}

/// Parses an amount such as `5usd` or `0.50usd`.
pub fn parse_amount(text: &str) -> Result<Amount, GrammarError> {
    let malformed = || GrammarError::Malformed { hint: None };
    let number = text.strip_suffix("usd").ok_or_else(malformed)?;
    let (dollars, cents) = match number.split_once('.') {
        None => (number, None),
        Some((dollars, cents)) => (dollars, Some(cents)),
    };
    if !is_digits(dollars) {
        return Err(malformed());
    }
    let dollars: u64 = dollars.parse().map_err(|_| GrammarError::Overflow)?;
    let cents = match cents {
        None => 0,
        Some(cents) if matches!(cents.len(), 1 | 2) && is_digits(cents) => {
            let value: u64 = cents.parse().map_err(|_| malformed())?;
            if cents.len() == 1 { value * 10 } else { value }
        }
        Some(_) => return Err(malformed()),
    };
    let cents = dollars
        .checked_mul(100)
        .and_then(|cents_of_dollars| cents_of_dollars.checked_add(cents))
        .ok_or(GrammarError::Overflow)?;
    Ok(Amount { cents })
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

fn duration_malformed(text: &str) -> GrammarError {
    GrammarError::Malformed {
        hint: duration_hint(text),
    }
}

/// Reads `1h30m` as `90m`: one or more `<digits><unit>` segments, summed.
fn duration_hint(text: &str) -> Option<String> {
    let mut total: u64 = 0;
    let mut digits = String::new();
    let mut segments = 0;
    for character in text.chars() {
        if character.is_ascii_digit() {
            digits.push(character);
            continue;
        }
        let multiplier = match character {
            's' => 1,
            'm' => MINUTE,
            'h' => HOUR,
            'd' => DAY,
            _ => return None,
        };
        if !is_digits(&digits) {
            return None;
        }
        let number: u64 = digits.parse().ok()?;
        total = total.checked_add(number.checked_mul(multiplier)?)?;
        digits.clear();
        segments += 1;
    }
    if !digits.is_empty() || segments < 2 {
        return None;
    }
    Some(format_duration(Duration::from_secs(total)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_parse_each_unit() {
        assert_eq!(parse_duration("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("30m"), Ok(Duration::from_secs(1_800)));
        assert_eq!(parse_duration("2h"), Ok(Duration::from_secs(7_200)));
        assert_eq!(parse_duration("1d"), Ok(Duration::from_secs(86_400)));
        assert_eq!(parse_duration("0s"), Ok(Duration::ZERO));
    }

    #[test]
    fn a_compound_duration_gets_a_one_unit_hint() {
        assert_eq!(
            parse_duration("1h30m"),
            Err(GrammarError::Malformed {
                hint: Some("90m".to_owned())
            })
        );
    }

    #[test]
    fn malformed_durations_are_rejected() {
        for text in [
            "",
            "m",
            "30",
            "30x",
            "-5m",
            "3.5h",
            " 30m",
            "30 m",
            "ten minutes",
        ] {
            assert!(parse_duration(text).is_err(), "{text:?} should be rejected");
        }
    }

    #[test]
    fn a_huge_duration_overflows_instead_of_wrapping() {
        assert_eq!(
            parse_duration("99999999999999999999d"),
            Err(GrammarError::Overflow)
        );
        assert_eq!(
            parse_duration("18446744073709551615d"),
            Err(GrammarError::Overflow)
        );
    }

    #[test]
    fn durations_print_their_largest_exact_unit() {
        assert_eq!(format_duration(Duration::from_secs(90)), "90s");
        assert_eq!(format_duration(Duration::from_secs(5_400)), "90m");
        assert_eq!(format_duration(Duration::from_secs(7_200)), "2h");
        assert_eq!(format_duration(Duration::from_secs(172_800)), "2d");
        assert_eq!(format_duration(Duration::ZERO), "0s");
    }

    #[test]
    fn amounts_parse_whole_and_fractional_dollars() {
        assert_eq!(parse_amount("5usd").map(Amount::cents), Ok(500));
        assert_eq!(parse_amount("0.50usd").map(Amount::cents), Ok(50));
        assert_eq!(parse_amount("0.5usd").map(Amount::cents), Ok(50));
        assert_eq!(parse_amount("12.05usd").map(Amount::cents), Ok(1_205));
    }

    #[test]
    fn amounts_print_canonically() {
        assert_eq!(
            parse_amount("5usd").map(|a| a.to_string()),
            Ok("5usd".to_owned())
        );
        assert_eq!(
            parse_amount("0.5usd").map(|a| a.to_string()),
            Ok("0.50usd".to_owned())
        );
    }

    #[test]
    fn malformed_amounts_are_rejected() {
        for text in [
            "", "usd", "5", "5.usd", ".5usd", "5.567usd", "5eur", "5 usd", "-5usd", "5.5.5usd",
        ] {
            assert!(parse_amount(text).is_err(), "{text:?} should be rejected");
        }
    }

    #[test]
    fn other_currencies_and_trailing_text_are_malformed() {
        assert_eq!(
            parse_amount("5.5eur"),
            Err(GrammarError::Malformed { hint: None })
        );
        assert_eq!(
            parse_amount("5usd5"),
            Err(GrammarError::Malformed { hint: None })
        );
    }

    #[test]
    fn a_huge_amount_overflows_instead_of_wrapping() {
        assert_eq!(
            parse_amount("99999999999999999999usd"),
            Err(GrammarError::Overflow)
        );
    }
}
