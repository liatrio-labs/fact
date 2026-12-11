//! Error and lint codes: the type, the lookup, and near-miss suggestions.
//!
//! Every code is a `static` in [`crate::codes`]. A `Diagnostic` takes a `&'static CodeInfo`,
//! so a code that is not registered cannot be reported.

use serde::Serialize;

/// Whether a diagnostic stops the command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The command fails.
    Error,
    /// The command succeeds, and the finding is shown.
    Warning,
}

impl Severity {
    /// The word shown before the code, for example `error` in `error[MW0402]`.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

/// One registered code: its id, its usual severity, a title, and the long explanation.
#[derive(Debug, PartialEq, Eq)]
pub struct CodeInfo {
    /// The stable id, for example `MW0402` or `MW-S009`.
    pub id: &'static str,
    /// The severity the code usually has. A finding can differ where the spec says so.
    pub default_severity: Severity,
    /// One line, lowercase, without a trailing period.
    pub title: &'static str,
    /// The long form, shown by `fact explain`.
    pub explain: &'static str,
}

/// Every registered code, in id order.
#[must_use]
pub fn all() -> &'static [&'static CodeInfo] {
    crate::codes::ALL
}

/// The code with this id. The match ignores case, so `mw0402` finds `MW0402`.
#[must_use]
pub fn lookup(id: &str) -> Option<&'static CodeInfo> {
    all()
        .iter()
        .copied()
        .find(|info| info.id.eq_ignore_ascii_case(id))
}

/// The registered code closest to `id`, if it is within two edits.
#[must_use]
pub fn suggest(id: &str) -> Option<&'static CodeInfo> {
    let wanted = id.to_ascii_uppercase();
    all()
        .iter()
        .copied()
        .map(|info| (edit_distance(&wanted, info.id), info))
        .filter(|(distance, _)| *distance <= 2)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, info)| info)
}

/// The number of single-character edits that turn `a` into `b`. Used for did-you-mean hints.
#[must_use]
pub fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, a_char) in a.chars().enumerate() {
        let mut diagonal = row.first().copied().unwrap_or_default();
        if let Some(first) = row.first_mut() {
            *first = i + 1;
        }
        for (j, b_char) in b.iter().enumerate() {
            let above = row.get(j + 1).copied().unwrap_or_default();
            let left = row.get(j).copied().unwrap_or_default();
            let cost = usize::from(a_char != *b_char);
            let value = (above + 1).min(left + 1).min(diagonal + cost);
            if let Some(cell) = row.get_mut(j + 1) {
                *cell = value;
            }
            diagonal = above;
        }
    }
    row.last().copied().unwrap_or_default()
}
