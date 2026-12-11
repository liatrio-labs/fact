//! Find `--color` before clap parses, so `--help` and usage errors honor it too.

use std::ffi::OsString;

use clap::ValueEnum;

use crate::cli::ColorWhen;

/// The value of the first `--color` flag in `args`, if it is valid.
///
/// Scanning stops at `--`. An invalid value is ignored here; clap reports it.
pub(crate) fn from_args(args: &[OsString]) -> Option<ColorWhen> {
    let mut args = args.iter().skip(1).filter_map(|arg| arg.to_str());
    while let Some(arg) = args.next() {
        if arg == "--" {
            return None;
        }
        let value = if arg == "--color" {
            args.next()
        } else {
            arg.strip_prefix("--color=")
        };
        if let Some(value) = value {
            return ColorWhen::from_str(value, true).ok();
        }
    }
    None
}

impl ColorWhen {
    /// The matching setting for clap's own help and error output.
    pub(crate) fn for_clap(self) -> clap::ColorChoice {
        match self {
            Self::Auto => clap::ColorChoice::Auto,
            Self::Always => clap::ColorChoice::Always,
            Self::Never => clap::ColorChoice::Never,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn reads_separate_and_joined_values() {
        assert_eq!(
            from_args(&args(&["fact", "--color", "never", "--help"])),
            Some(ColorWhen::Never)
        );
        assert_eq!(
            from_args(&args(&["fact", "plan", "--color=always"])),
            Some(ColorWhen::Always)
        );
    }

    #[test]
    fn ignores_missing_invalid_and_later_arguments() {
        assert_eq!(from_args(&args(&["fact", "--help"])), None);
        assert_eq!(from_args(&args(&["fact", "--color", "purple"])), None);
        assert_eq!(from_args(&args(&["fact", "--color"])), None);
        assert_eq!(from_args(&args(&["fact", "--", "--color", "never"])), None);
        assert_eq!(from_args(&args(&["fact", "--colorful"])), None);
        assert_eq!(
            from_args(&args(&["fact", "--colorful", "--color", "never"])),
            Some(ColorWhen::Never)
        );
    }
}
