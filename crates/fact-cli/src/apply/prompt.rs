//! Asking a person. The one place that reads an answer, so that tests can give scripted ones.

use std::io::IsTerminal;

use crate::cli::GlobalArgs;

/// Something that can ask a yes or no question.
pub(crate) trait Prompter {
    /// True when there is a person to ask.
    fn interactive(&self) -> bool;
    /// Asks. The answer is no unless the person says yes.
    fn confirm(&mut self, question: &str) -> bool;
}

/// Asks on the terminal. cliclack draws on stderr, so stdout stays for results.
pub(crate) struct LivePrompter {
    interactive: bool,
}

impl LivePrompter {
    pub(crate) fn new(global: &GlobalArgs) -> Self {
        let ci = std::env::var("CI").ok();
        let interactive = !global.prompts_disabled(ci.as_deref())
            && std::io::stdin().is_terminal()
            && std::io::stderr().is_terminal();
        Self { interactive }
    }
}

impl Prompter for LivePrompter {
    fn interactive(&self) -> bool {
        self.interactive
    }

    fn confirm(&mut self, question: &str) -> bool {
        cliclack::confirm(question)
            .initial_value(false)
            .interact()
            .unwrap_or(false)
    }
}
