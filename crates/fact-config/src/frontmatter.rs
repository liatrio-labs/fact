//! The frontmatter splitter. A file starts with a line that is exactly `---`. The settings end
//! at the next line that is exactly `---`. No other fence style is accepted.

use std::ops::Range;

/// The fence line, without its line ending.
pub const FENCE: &str = "---";

/// A file cut into its settings and its body. Offsets are byte offsets into the whole file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Split<'a> {
    /// The settings, between the two fences, without the fence lines.
    pub frontmatter: &'a str,
    /// Where `frontmatter` starts in the file.
    pub frontmatter_offset: usize,
    /// The opening fence.
    pub opening: Range<usize>,
    /// The prompt, after the closing fence.
    pub body: &'a str,
}

/// Why a file has no usable frontmatter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitError {
    /// The first line is not `---`.
    MissingOpening {
        /// The first line, which the message points at.
        first_line: Range<usize>,
    },
    /// The opening fence has no closing fence.
    Unclosed {
        /// The opening fence.
        opening: Range<usize>,
    },
}

/// Splits `text` into settings and body.
pub fn split(text: &str) -> Result<Split<'_>, SplitError> {
    let mut lines = lines(text);
    let Some((start, content, end)) = lines.next() else {
        return Err(SplitError::MissingOpening { first_line: 0..0 });
    };
    if content != FENCE {
        return Err(SplitError::MissingOpening {
            first_line: start..start + content.len(),
        });
    }
    let opening = start..start + FENCE.len();
    for (closing_start, content, closing_end) in lines {
        if content == FENCE {
            return Ok(Split {
                frontmatter: &text[end..closing_start],
                frontmatter_offset: end,
                opening,
                body: &text[closing_end..],
            });
        }
    }
    Err(SplitError::Unclosed { opening })
}

/// The byte offset of a 1-based line and a 1-based character column. A position past the end
/// of the text is clamped to the end.
#[must_use]
pub fn byte_offset(text: &str, line: u64, column: u64) -> usize {
    let mut offset = 0;
    for _ in 1..line {
        match text.get(offset..).and_then(|rest| rest.find('\n')) {
            Some(newline) => offset += newline + 1,
            None => return text.len(),
        }
    }
    let rest = text.get(offset..).unwrap_or_default();
    let line_text = rest.split('\n').next().unwrap_or_default();
    let skip = usize::try_from(column.saturating_sub(1)).unwrap_or(usize::MAX);
    let within = line_text
        .char_indices()
        .nth(skip)
        .map_or(line_text.len(), |(index, _)| index);
    offset + within
}

/// Each line as (start offset, content without its line ending, end offset including the
/// line ending).
fn lines(text: &str) -> impl Iterator<Item = (usize, &str, usize)> + '_ {
    let mut start = 0;
    std::iter::from_fn(move || {
        let rest = text.get(start..).filter(|rest| !rest.is_empty())?;
        let length = rest.find('\n').map_or(rest.len(), |index| index + 1);
        let line = rest.get(..length).unwrap_or_default();
        let content = line.strip_suffix('\n').unwrap_or(line);
        let content = content.strip_suffix('\r').unwrap_or(content);
        let item = (start, content, start + length);
        start += length;
        Some(item)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_settings_from_body() {
        let text = "---\nname: coder\n---\nDo the work.\n";
        let split = split(text).expect("split");
        assert_eq!(split.frontmatter, "name: coder\n");
        assert_eq!(split.frontmatter_offset, 4);
        assert_eq!(split.opening, 0..3);
        assert_eq!(split.body, "Do the work.\n");
    }

    #[test]
    fn empty_settings_are_allowed() {
        let split = split("---\n---\nbody").expect("split");
        assert_eq!(split.frontmatter, "");
        assert_eq!(split.body, "body");
    }

    #[test]
    fn crlf_fences_are_accepted() {
        let split = split("---\r\nname: coder\r\n---\r\nbody").expect("split");
        assert_eq!(split.frontmatter, "name: coder\r\n");
        assert_eq!(split.body, "body");
    }

    #[test]
    fn a_file_without_an_opening_fence_is_rejected() {
        assert_eq!(
            split("name: coder\n---\n"),
            Err(SplitError::MissingOpening { first_line: 0..11 })
        );
        assert_eq!(
            split(""),
            Err(SplitError::MissingOpening { first_line: 0..0 })
        );
    }

    #[test]
    fn a_fence_with_extra_text_does_not_close_the_settings() {
        assert_eq!(
            split("---\nname: coder\n--- trailing\n"),
            Err(SplitError::Unclosed { opening: 0..3 })
        );
    }

    #[test]
    fn a_missing_closing_fence_is_rejected() {
        assert_eq!(
            split("---\nname: coder\n"),
            Err(SplitError::Unclosed { opening: 0..3 })
        );
    }

    #[test]
    fn byte_offsets_count_characters_in_columns() {
        let text = "héllo\nwörld";
        assert_eq!(byte_offset(text, 1, 1), 0);
        assert_eq!(byte_offset(text, 1, 3), 3);
        assert_eq!(byte_offset(text, 2, 2), 8);
        assert_eq!(byte_offset(text, 9, 1), text.len());
        assert_eq!(byte_offset(text, 1, 99), 6);
    }
}
