//! One parsed agent file.

use crate::node::Entry;
use crate::source::Source;

/// An agent file whose frontmatter parsed. Its id is the file name without `.md`.
#[derive(Debug)]
pub struct AgentFile {
    /// The agent id.
    pub id: String,
    /// The file text and where its frontmatter is.
    pub source: Source,
    /// The settings, in file order.
    pub entries: Vec<Entry>,
}
