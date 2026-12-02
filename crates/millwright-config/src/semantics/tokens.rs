//! `MW0202`: a file of the factory directory holds text with the shape of a known credential.

use millwright_diag::{Diagnostic, codes, find_tokens};

use crate::layers::{SourceFile, plain_source};

/// Scans the frontmatter and the body of every file. A finding names the kind of token and where
/// it is. It never carries the token itself, and the renderers redact the snippet.
#[must_use]
pub(crate) fn scan(files: &[SourceFile]) -> Vec<Diagnostic> {
    let mut findings = Vec::new();
    for file in files {
        let source = plain_source(file);
        for token in find_tokens(&file.text) {
            findings.push(
                source
                    .finding(
                        &codes::MW0202,
                        format!("this looks like {}", token.kind),
                        token.marker.clone(),
                    )
                    .help(
                        "remove the value and rotate it if it was real, then use a secret \
                         reference such as `{ secret: NAME }`; store the value with `mw secrets set NAME`",
                    ),
            );
        }
    }
    findings
}
