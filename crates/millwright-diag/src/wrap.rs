//! Word wrapping for text that a terminal shows, so that a line never breaks inside a word or
//! inside a code span written between backticks.

/// Wraps each line of `text` to at most `width` columns, breaking only between words. A line
/// that already fits is kept as written. A word, or a code span in backticks, longer than
/// `width` stays whole on a line of its own. `width` counts characters, not display cells.
#[must_use]
pub fn wrap(text: &str, width: usize) -> String {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        if paragraph.chars().count() <= width {
            lines.push(paragraph.to_owned());
            continue;
        }
        let mut line = String::new();
        for word in words(paragraph, width) {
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

/// The words of a paragraph. Whitespace inside a pair of backticks does not end a word, unless
/// the backticks do not pair up or the span is wider than `width`.
fn words(paragraph: &str, width: usize) -> Vec<&str> {
    if paragraph.matches('`').count() % 2 == 1 {
        return paragraph.split_whitespace().collect();
    }
    let mut words = Vec::new();
    let mut start = None;
    let mut in_code = false;
    for (index, c) in paragraph.char_indices() {
        if c == '`' {
            in_code = !in_code;
        }
        if c.is_whitespace() && !in_code {
            if let Some(from) = start.take() {
                words.push(&paragraph[from..index]);
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(from) = start {
        words.push(&paragraph[from..]);
    }
    words
        .into_iter()
        .flat_map(|word| {
            if word.chars().count() > width {
                word.split_whitespace().collect()
            } else {
                vec![word]
            }
        })
        .collect()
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

    #[test]
    fn keeps_a_code_span_whole() {
        let wrapped = wrap("write `{ secret: NAME }` or `{ variable: NAME }` now", 24);
        assert_eq!(
            wrapped,
            "write `{ secret: NAME }`\nor `{ variable: NAME }`\nnow"
        );
    }

    #[test]
    fn unpaired_backticks_wrap_like_plain_text() {
        let wrapped = wrap("one ` two three four five", 10);
        assert!(
            wrapped.lines().all(|line| line.chars().count() <= 10),
            "{wrapped}"
        );
    }
}
