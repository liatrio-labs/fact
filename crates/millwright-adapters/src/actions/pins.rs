//! The actions that generated workflows use, each pinned to a full commit SHA.
//!
//! These are the pins that ship with this version of `mw`. `millwright.lock` records the ones
//! that a factory's workflows use, and `mw apply` checks that each tag still names the same
//! commit.

/// One pinned action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pin {
    /// `owner/repo` or `owner/repo/path`.
    pub action: &'static str,
    /// The full commit SHA.
    pub sha: &'static str,
    /// The tag that the SHA was resolved from, shown in a trailing comment.
    pub tag: &'static str,
}

impl Pin {
    /// The `uses:` value: `owner/repo@sha # tag`.
    #[must_use]
    pub fn uses(&self) -> String {
        format!("{}@{} # {}", self.action, self.sha, self.tag)
    }
}

/// `actions/checkout`.
pub const CHECKOUT: Pin = Pin {
    action: "actions/checkout",
    sha: "3d3c42e5aac5ba805825da76410c181273ba90b1",
    tag: "v7.0.1",
};

/// `actions/upload-artifact`.
pub const UPLOAD_ARTIFACT: Pin = Pin {
    action: "actions/upload-artifact",
    sha: "cf430e030ddbb5b0abf93d22962f4752f3646cd9",
    tag: "v7.0.2",
};

/// `actions/download-artifact`.
pub const DOWNLOAD_ARTIFACT: Pin = Pin {
    action: "actions/download-artifact",
    sha: "9000827ccba6bdab643e8b6fd33ac0654aef8333",
    tag: "v8.0.2",
};

/// `anthropics/claude-code-action`.
pub const CLAUDE_CODE_ACTION: Pin = Pin {
    action: "anthropics/claude-code-action",
    sha: "9f8ede8e419ef9c96137a6e6da7e943d25a08412",
    tag: "v1",
};

/// `actions/create-github-app-token`, which mints the agent step's read-only token from the
/// factory app, so no token passes through a step output.
pub const CREATE_GITHUB_APP_TOKEN: Pin = Pin {
    action: "actions/create-github-app-token",
    sha: "f418cff399f7aef4c2f0ad47e25ca7a6abbdd6fc",
    tag: "v3.4.0",
};

/// The setup action of this repository, which installs a verified `mw`.
pub const SETUP: Pin = Pin {
    action: "liatrio-labs/millwright/setup",
    sha: "b124da7f6d2db9f4d1f890c24a4ad1e4005ef47e",
    tag: "v0.0.14",
};

/// Every pin.
pub const ALL: [Pin; 6] = [
    CHECKOUT,
    UPLOAD_ARTIFACT,
    DOWNLOAD_ARTIFACT,
    CLAUDE_CODE_ACTION,
    CREATE_GITHUB_APP_TOKEN,
    SETUP,
];
