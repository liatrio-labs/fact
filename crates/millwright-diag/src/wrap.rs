//! Word wrapping for text that a terminal shows, so that a line never breaks inside a word.

/// Wraps each line of `text` to at most `width` columns, breaking only between words. A line
/// that already fits is kept as written. A word longer than `width` stays whole on a line of
/// its own. `width` counts characters, not display cells.
#[must_use]
pub fn wrap(text: &str, width: usize) -> String {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        if paragraph.chars().count() <= width {
            lines.push(paragraph.to_owned());
            continue;
        }
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        lines.push(line);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breaks_only_between_words() {
        let text = "one two three four five six seven eight nine ten";
        let wrapped = wrap(text, 16);
        assert_eq!(
            wrapped,
            "one two three\nfour five six\nseven eight nine\nten"
        );
        assert!(wrapped.lines().all(|line| line.chars().count() <= 16));
    }

    #[test]
    fn keeps_a_long_word_whole_and_paragraphs_apart() {
        assert_eq!(
            wrap("a verylongwordhere b\n\nc", 8),
            "a\nverylongwordhere\nb\n\nc"
        );
    }

    #[test]
    fn keeps_a_line_that_fits_as_written() {
        assert_eq!(wrap("a  spaced   line", 40), "a  spaced   line");
    }
}
