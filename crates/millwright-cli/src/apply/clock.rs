//! Times in the journal: the id of an apply, and how long ago one started.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use std::collections::BTreeMap;

use millwright_adapters::plan::digest;

/// An id for one apply: `ap_` and eight hex digits from the time, the process, and the
/// repository. It tells applies apart in the journal and the commit messages; it is not a secret.
pub(super) fn apply_id(now: SystemTime, repository: &str) -> String {
    let nanos = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos();
    let fields = BTreeMap::from([
        ("nanos".to_owned(), nanos.to_string()),
        ("pid".to_owned(), std::process::id().to_string()),
        ("repository".to_owned(), repository.to_owned()),
    ]);
    let text = digest(&fields);
    let mut id = String::from("ap_");
    id.extend(text.trim_start_matches("sha256:").chars().take(8));
    id
}

/// The seconds since an `YYYY-MM-DDTHH:MM:SSZ` time, or `None` when the text is not one or is in
/// the future.
pub(super) fn age(started: &str, now: SystemTime) -> Option<u64> {
    let then = parse(started)?;
    now.duration_since(then).ok().map(|span| span.as_secs())
}

fn parse(text: &str) -> Option<SystemTime> {
    let bytes = text.as_bytes();
    if bytes.len() != 20 || bytes.get(10) != Some(&b'T') || bytes.get(19) != Some(&b'Z') {
        return None;
    }
    let number = |from: usize, to: usize| text.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let shifted_year = year - i64::from(month <= 2);
    let era = shifted_year.div_euclid(400);
    let year_of_era = shifted_year.rem_euclid(400);
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second;
    u64::try_from(seconds)
        .ok()
        .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds))
}

/// `12 minutes ago`, `3 hours ago`, and so on.
pub(super) fn ago(seconds: u64) -> String {
    let (count, unit) = match seconds {
        0..=59 => (seconds, "second"),
        60..=3_599 => (seconds / 60, "minute"),
        3_600..=86_399 => (seconds / 3_600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_parses_and_its_age_is_the_difference() {
        let now = UNIX_EPOCH + Duration::from_secs(1_796_172_012);
        assert_eq!(age("2026-12-02T00:40:12Z", now), Some(0));
        assert_eq!(age("2026-12-01T23:40:12Z", now), Some(3_600));
        assert_eq!(age("2026-12-02T00:40:13Z", now), None);
    }

    #[test]
    fn text_that_is_not_a_time_has_no_age() {
        let now = UNIX_EPOCH + Duration::from_secs(1_796_172_012);
        for text in [
            "",
            "yesterday",
            "2026-13-02T00:40:12Z",
            "2026-12-02 00:40:12Z",
        ] {
            assert_eq!(age(text, now), None, "{text}");
        }
    }

    #[test]
    fn ages_read_as_a_count_and_a_unit() {
        assert_eq!(ago(1), "1 second ago");
        assert_eq!(ago(120), "2 minutes ago");
        assert_eq!(ago(3 * 3_600), "3 hours ago");
        assert_eq!(ago(2 * 86_400), "2 days ago");
    }

    #[test]
    fn an_apply_id_is_short_and_depends_on_the_time() {
        let a = apply_id(UNIX_EPOCH, "acme/web");
        let b = apply_id(UNIX_EPOCH + Duration::from_secs(1), "acme/web");
        assert!(a.starts_with("ap_") && a.len() == 11, "{a}");
        assert_ne!(a, b);
    }
}
