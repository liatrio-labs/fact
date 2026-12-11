//! The git bundle that carries an `open-pr` from the agent job to the finish job
//! (`docs/specs/0004-providers.md#claude-code-action`).
//!
//! The agent job holds a read-only token and a checkout without push credentials, so the commits
//! the agent made stay in that checkout. The job packs them into one bundle and uploads it. The
//! finish job unpacks the bundle into a checkout of the base commit, and refuses it unless it is
//! exactly one branch under `fact/` that grows from the base. Only then does it look at what the
//! commits change, so the factory-path pause of slice 25 sees the real diff, and push the branch
//! with the factory's token.

use std::path::Path;
use std::process::Command;

use fact_run::guard::factory_paths;

/// The branches an agent may propose start with this.
pub const BRANCH_PREFIX: &str = "fact/";

/// The largest bundle the finish job reads, in bytes.
pub const MAX_BUNDLE: u64 = 100 * 1024 * 1024;

const INCOMING: &str = "refs/fact/incoming/";

/// Why a bundle was not packed, unpacked, or pushed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundleError {
    /// `git` could not be run, or it failed.
    Git(String),
    /// The bundle is bigger than [`MAX_BUNDLE`].
    TooLarge(u64),
    /// The bundle does not hold exactly one branch under `fact/`.
    Refs(String),
    /// The branch does not grow from the base commit.
    NotFromBase {
        /// The base commit.
        base: String,
        /// The tip of the branch.
        tip: String,
    },
    /// The name is not a branch name fact accepts.
    BadBranch(String),
}

impl std::fmt::Display for BundleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Git(why) => write!(f, "git failed: {why}"),
            Self::TooLarge(size) => {
                write!(
                    f,
                    "the bundle is {size} bytes, and the limit is {MAX_BUNDLE}"
                )
            }
            Self::Refs(why) => write!(f, "the bundle is not one branch under `fact/`: {why}"),
            Self::NotFromBase { base, tip } => {
                write!(f, "the branch at {tip} does not grow from the base {base}")
            }
            Self::BadBranch(name) => write!(f, "`{name}` is not a branch name fact accepts"),
        }
    }
}

impl std::error::Error for BundleError {}

/// What a bundle holds, after it passed the checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unbundled {
    /// The branch the agent proposed.
    pub branch: String,
    /// The commit the branch ends at.
    pub tip: String,
    /// Every path the commits change. A rename shows as a deletion and an addition, so both names
    /// are here.
    pub changed: Vec<String>,
    /// The paths among them that belong to the factory.
    pub factory: Vec<String>,
}

fn git(repo: &Path, args: &[&str]) -> Result<String, BundleError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|error| BundleError::Git(error.to_string()))?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(BundleError::Git(format!(
            "git {}: {}",
            args.first().copied().unwrap_or_default(),
            fact_diag::redact(err.trim())
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn valid_branch(name: &str) -> bool {
    name.starts_with(BRANCH_PREFIX)
        && name.len() > BRANCH_PREFIX.len()
        && !name.contains("..")
        && !name.ends_with('/')
        && !name.to_ascii_lowercase().ends_with(".lock")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-/".contains(c))
}

/// Packs the commits of `branch` that `base` does not have.
///
/// # Errors
///
/// A branch name fact does not accept, or a `git` failure.
pub fn create(repo: &Path, base: &str, branch: &str, out: &Path) -> Result<(), BundleError> {
    if !valid_branch(branch) {
        return Err(BundleError::BadBranch(branch.to_owned()));
    }
    let out = out.to_string_lossy();
    git(
        repo,
        &[
            "bundle",
            "create",
            &out,
            &format!("refs/heads/{branch}"),
            &format!("^{base}"),
        ],
    )?;
    Ok(())
}

/// Unpacks `bundle` into `repo`, a checkout that has `base`, under a ref of its own, and checks
/// it.
///
/// # Errors
///
/// A bundle that is too large, that holds more or less than one branch under `fact/`, that does not
/// grow from `base`, or a `git` failure.
pub fn unpack(
    repo: &Path,
    bundle: &Path,
    base: &str,
    directory: &str,
) -> Result<Unbundled, BundleError> {
    let size = std::fs::metadata(bundle)
        .map_err(|error| BundleError::Git(error.to_string()))?
        .len();
    if size > MAX_BUNDLE {
        return Err(BundleError::TooLarge(size));
    }
    let bundle_path = bundle.to_string_lossy();
    git(repo, &["bundle", "verify", &bundle_path])?;
    let listed = git(repo, &["bundle", "list-heads", &bundle_path])?;
    let heads: Vec<&str> = listed
        .lines()
        .filter_map(|line| line.split_once(' ').map(|(_, name)| name))
        .collect();
    let [head] = heads.as_slice() else {
        return Err(BundleError::Refs(format!("it holds {} refs", heads.len())));
    };
    let branch = head
        .strip_prefix("refs/heads/")
        .ok_or_else(|| BundleError::Refs(format!("`{head}` is not a branch")))?;
    if !valid_branch(branch) {
        return Err(BundleError::BadBranch(branch.to_owned()));
    }
    let local = format!("{INCOMING}{branch}");
    git(
        repo,
        &[
            "fetch",
            "--no-tags",
            &bundle_path,
            &format!("{head}:{local}"),
        ],
    )?;
    let tip = git(repo, &["rev-parse", "--verify", &local])?
        .trim()
        .to_owned();
    if git(repo, &["merge-base", "--is-ancestor", base, &tip]).is_err() {
        return Err(BundleError::NotFromBase {
            base: base.to_owned(),
            tip,
        });
    }
    let names = git(
        repo,
        &["diff", "--name-only", "--no-renames", "-z", base, &tip],
    )?;
    let mut changed: Vec<String> = names
        .split('\0')
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    changed.sort();
    changed.dedup();
    let factory = factory_paths(changed.iter().map(String::as_str), directory);
    Ok(Unbundled {
        branch: branch.to_owned(),
        tip,
        changed,
        factory,
    })
}

/// Pushes the unpacked branch to `remote`. Run it with the factory's credentials, in a job that
/// has them.
///
/// # Errors
///
/// A branch name fact does not accept, or a `git` failure.
pub fn push(repo: &Path, remote: &str, unbundled: &Unbundled) -> Result<(), BundleError> {
    if !valid_branch(&unbundled.branch) {
        return Err(BundleError::BadBranch(unbundled.branch.clone()));
    }
    let branch = &unbundled.branch;
    git(
        repo,
        &[
            "push",
            remote,
            &format!("{INCOMING}{branch}:refs/heads/{branch}"),
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
