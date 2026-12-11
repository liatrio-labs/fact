//! The pure plan: what is wanted, what exists, what the inventory says fact owns, and the
//! changes that follow (`docs/specs/0005-state-and-reconcile.md`, "Plan").
//!
//! Nothing here reads a network or a clock. Each adapter turns its system into [`Found`]
//! values and its files into [`Desired`] values, and [`compute`] decides.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::address::Address;

/// Who may change a thing that the inventory lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ownership {
    /// fact created it. fact may change and delete it.
    Owned,
    /// It existed, and a person agreed that fact may manage it. fact may change it, and deleting
    /// only removes the marker.
    Adopted,
    /// fact uses it and never changes it.
    Referenced,
}

/// One line of the inventory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventoryEntry {
    /// What it is.
    pub address: Address,
    /// Who may change it.
    pub ownership: Ownership,
    /// The system's id for it, when it has one.
    pub id: Option<String>,
    /// The digest of the desired fields at the last apply.
    pub digest: Option<String>,
}

/// Why a thing cannot be planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    /// What is wrong.
    pub reason: String,
    /// What to do about it.
    pub help: Vec<String>,
}

/// A thing the files want.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Desired {
    /// What it is.
    pub address: Address,
    /// The fields fact manages, normalized. A field that is not here is never compared.
    pub fields: BTreeMap<String, String>,
    /// Where the files ask for it, for example `coder: open-pr labels`.
    pub why: Vec<String>,
    /// Set when the thing cannot be created as it is.
    pub blocked: Option<Blocked>,
}

/// A thing that exists in the system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// What it is.
    pub address: Address,
    /// Its fields, normalized the same way as the desired ones.
    pub fields: BTreeMap<String, String>,
    /// True when it carries fact's ownership marker.
    pub marked: bool,
}

/// What a change does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Make a thing that does not exist.
    Create,
    /// Change an owned or adopted thing to match the files.
    Update,
    /// Remove an owned thing that the files no longer want.
    Delete,
    /// Take over a thing that exists but that fact did not create. Needs a person to agree.
    Adopt,
    /// Stop managing an adopted thing that the files no longer want. The thing stays.
    Release,
    /// Record a thing that carries fact's marker but is missing from the inventory.
    Reclaim,
    /// Cannot be planned until something else changes.
    Blocked,
    /// A person must do it, and fact checks that it was done.
    Manual,
}

/// Why a change is in the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The files changed, or the thing is new.
    Config,
    /// The thing changed, or was deleted, outside fact.
    Drift,
    /// The thing exists and fact did not create it.
    Unowned,
    /// The thing has fact's marker but the inventory has no entry.
    NotInInventory,
    /// The files no longer want it.
    Removed,
    /// Something stops it.
    Blocked,
}

/// One field that differs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FieldChange {
    /// The field.
    pub path: String,
    /// The value in the system, or `None` when there is none.
    pub before: Option<String>,
    /// The value the files want, or `None` when the change removes the thing.
    pub after: Option<String>,
}

/// One step of the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// What it is about.
    pub address: Address,
    /// What it does.
    pub action: Action,
    /// Why.
    pub reason: Reason,
    /// The fields that differ.
    pub fields: Vec<FieldChange>,
    /// Where the files ask for it.
    pub why: Vec<String>,
    /// Text for a person: what is wrong or what to do.
    pub help: Vec<String>,
}

impl Change {
    /// True for a change that restores something that moved outside fact.
    #[must_use]
    pub fn is_drift(&self) -> bool {
        self.reason == Reason::Drift
    }
}

/// The result of comparing the files with the system.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    /// What would change, in the order of the files and then of the inventory.
    pub changes: Vec<Change>,
    /// Wanted things that already match.
    pub unchanged: Vec<Address>,
    /// Things that exist, that fact did not create, and that no file wants.
    pub not_managed: Vec<Address>,
    /// The digest of each wanted thing's observed fields, so that a saved plan can be refused
    /// when the system moved.
    pub observed: BTreeMap<String, String>,
}

impl Plan {
    /// Keeps the changes and the other lists that a pattern names. An empty list keeps all.
    pub fn retain_targets(&mut self, patterns: &[String]) {
        if patterns.is_empty() {
            return;
        }
        let named = |address: &Address| patterns.iter().any(|pattern| address.matches(pattern));
        self.changes.retain(|change| named(&change.address));
        self.unchanged.retain(&named);
        self.not_managed.retain(&named);
        self.observed
            .retain(|address, _| Address::parse(address).is_some_and(|parsed| named(&parsed)));
    }

    /// Keeps only the changes that undo drift.
    pub fn retain_drift(&mut self) {
        self.changes.retain(Change::is_drift);
    }

    /// How many changes have this action.
    #[must_use]
    pub fn count(&self, action: Action) -> usize {
        self.changes
            .iter()
            .filter(|change| change.action == action)
            .count()
    }

    /// True when `apply` would do something or a person has to decide.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty()
    }
}

/// The digest of a set of fields: `sha256:` and 64 hex digits. The same fields always give the
/// same digest, whatever order they were built in.
#[must_use]
pub fn digest(fields: &BTreeMap<String, String>) -> String {
    let mut hasher = Sha256::new();
    for (key, value) in fields {
        hasher.update(key.len().to_string().as_bytes());
        hasher.update(b":");
        hasher.update(key.as_bytes());
        hasher.update(value.len().to_string().as_bytes());
        hasher.update(b":");
        hasher.update(value.as_bytes());
    }
    let bytes = hasher.finalize();
    let mut text = String::from("sha256:");
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Compares what the files want with what exists, using the inventory to tell what fact made.
#[must_use]
pub fn compute(desired: &[Desired], found: &[Found], inventory: &[InventoryEntry]) -> Plan {
    let existing: BTreeMap<String, &Found> = found
        .iter()
        .map(|item| (item.address.key(), item))
        .collect();
    let entries: BTreeMap<String, &InventoryEntry> = inventory
        .iter()
        .map(|entry| (entry.address.key(), entry))
        .collect();
    let mut plan = Plan::default();
    let mut wanted = Vec::new();

    for want in desired {
        let key = want.address.key();
        wanted.push(key.clone());
        let here = existing.get(&key).copied();
        let entry = entries.get(&key).copied();
        if let Some(here) = here {
            plan.observed
                .insert(want.address.to_string(), digest(&here.fields));
        }
        if let Some(blocked) = &want.blocked {
            plan.changes.push(Change {
                address: want.address.clone(),
                action: Action::Blocked,
                reason: Reason::Blocked,
                fields: Vec::new(),
                why: want.why.clone(),
                help: std::iter::once(blocked.reason.clone())
                    .chain(blocked.help.iter().cloned())
                    .collect(),
            });
            continue;
        }
        match (here, entry) {
            (None, Some(entry)) if entry.ownership == Ownership::Referenced => {
                plan.changes.push(missing_reference(want));
            }
            (None, Some(_)) => {
                plan.changes
                    .push(change(want, Action::Create, Reason::Drift));
            }
            (None, None) => plan
                .changes
                .push(change(want, Action::Create, Reason::Config)),
            (Some(_), Some(entry)) if entry.ownership == Ownership::Referenced => {
                plan.unchanged.push(want.address.clone());
            }
            (Some(here), Some(entry)) => {
                let fields = differences(want, here);
                if fields.is_empty() {
                    plan.unchanged.push(want.address.clone());
                } else {
                    let reason = if entry.digest.as_deref() == Some(digest(&want.fields).as_str()) {
                        Reason::Drift
                    } else {
                        Reason::Config
                    };
                    plan.changes.push(Change {
                        fields,
                        ..change(want, Action::Update, reason)
                    });
                }
            }
            (Some(here), None) if here.marked => plan.changes.push(Change {
                fields: differences(want, here),
                ..change(want, Action::Reclaim, Reason::NotInInventory)
            }),
            (Some(here), None) => plan.changes.push(Change {
                fields: differences(want, here),
                ..change(want, Action::Adopt, Reason::Unowned)
            }),
        }
    }

    for entry in inventory {
        let key = entry.address.key();
        if wanted.contains(&key) || !existing.contains_key(&key) {
            continue;
        }
        let action = match entry.ownership {
            Ownership::Owned => Action::Delete,
            Ownership::Adopted => Action::Release,
            Ownership::Referenced => continue,
        };
        plan.changes.push(Change {
            address: entry.address.clone(),
            action,
            reason: Reason::Removed,
            fields: Vec::new(),
            why: Vec::new(),
            help: Vec::new(),
        });
    }

    for item in found {
        let key = item.address.key();
        if !wanted.contains(&key) && !entries.contains_key(&key) {
            plan.not_managed.push(item.address.clone());
        }
    }
    plan
}

fn missing_reference(want: &Desired) -> Change {
    Change {
        address: want.address.clone(),
        action: Action::Blocked,
        reason: Reason::Blocked,
        fields: Vec::new(),
        why: want.why.clone(),
        help: vec![
            "it is used but not managed by fact, and it no longer exists".to_owned(),
            "create it, or stop referring to it in the factory files".to_owned(),
        ],
    }
}

fn change(want: &Desired, action: Action, reason: Reason) -> Change {
    let fields = if action == Action::Create {
        want.fields
            .iter()
            .map(|(path, value)| FieldChange {
                path: path.clone(),
                before: None,
                after: Some(value.clone()),
            })
            .collect()
    } else {
        Vec::new()
    };
    Change {
        address: want.address.clone(),
        action,
        reason,
        fields,
        why: want.why.clone(),
        help: Vec::new(),
    }
}

fn differences(want: &Desired, found: &Found) -> Vec<FieldChange> {
    want.fields
        .iter()
        .filter(|(path, value)| found.fields.get(*path) != Some(*value))
        .map(|(path, value)| FieldChange {
            path: path.clone(),
            before: found.fields.get(path).cloned(),
            after: Some(value.clone()),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(name: &str) -> Address {
        Address::new("github-issues", "label", name)
    }

    fn fields(color: &str, description: &str) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("color".to_owned(), color.to_owned()),
            ("description".to_owned(), description.to_owned()),
        ])
    }

    fn want(name: &str, color: &str) -> Desired {
        Desired {
            address: label(name),
            fields: fields(color, "d (managed by fact)"),
            why: vec!["test".to_owned()],
            blocked: None,
        }
    }

    fn have(name: &str, color: &str, marked: bool) -> Found {
        Found {
            address: label(name),
            fields: fields(color, "d (managed by fact)"),
            marked,
        }
    }

    fn entry(name: &str, ownership: Ownership) -> InventoryEntry {
        InventoryEntry {
            address: label(name),
            ownership,
            id: None,
            digest: None,
        }
    }

    fn actions(plan: &Plan) -> Vec<(String, Action, Reason)> {
        plan.changes
            .iter()
            .map(|change| {
                (
                    change.address.name().to_owned(),
                    change.action,
                    change.reason,
                )
            })
            .collect()
    }

    #[test]
    fn a_wanted_thing_that_does_not_exist_is_created() {
        let plan = compute(&[want("a", "111111")], &[], &[]);
        assert_eq!(
            actions(&plan),
            [("a".to_owned(), Action::Create, Reason::Config)]
        );
        let create = plan.changes.first().expect("a change");
        assert_eq!(create.fields.len(), 2);
        assert!(create.fields.iter().all(|field| field.before.is_none()));
    }

    #[test]
    fn an_equal_thing_that_mw_owns_is_unchanged() {
        let plan = compute(
            &[want("a", "111111")],
            &[have("a", "111111", true)],
            &[entry("a", Ownership::Owned)],
        );
        assert_eq!(plan.changes.len(), 0, "{:?}", plan.changes);
        assert_eq!(plan.unchanged.len(), 1);
        assert!(!plan.has_changes());
    }

    #[test]
    fn a_different_owned_thing_is_updated_for_config_when_the_digest_moved() {
        let mut old = entry("a", Ownership::Owned);
        old.digest = Some(digest(&fields("999999", "d (managed by fact)")));
        let plan = compute(&[want("a", "111111")], &[have("a", "222222", true)], &[old]);
        assert_eq!(
            actions(&plan),
            [("a".to_owned(), Action::Update, Reason::Config)]
        );
        let update = plan.changes.first().expect("a change");
        assert_eq!(update.fields.len(), 1);
        assert_eq!(
            update.fields.first().map(|f| f.path.as_str()),
            Some("color")
        );
    }

    #[test]
    fn a_different_owned_thing_is_drift_when_the_digest_is_the_desired_one() {
        let mut old = entry("a", Ownership::Owned);
        old.digest = Some(digest(&fields("111111", "d (managed by fact)")));
        let plan = compute(&[want("a", "111111")], &[have("a", "222222", true)], &[old]);
        assert_eq!(
            actions(&plan),
            [("a".to_owned(), Action::Update, Reason::Drift)]
        );
        assert!(plan.changes.first().is_some_and(Change::is_drift));
    }

    #[test]
    fn an_owned_thing_that_is_gone_is_recreated_as_drift() {
        let plan = compute(&[want("a", "111111")], &[], &[entry("a", Ownership::Owned)]);
        assert_eq!(
            actions(&plan),
            [("a".to_owned(), Action::Create, Reason::Drift)]
        );
    }

    #[test]
    fn a_thing_mw_did_not_make_is_adopted_never_changed() {
        let plan = compute(&[want("a", "111111")], &[have("a", "222222", false)], &[]);
        assert_eq!(
            actions(&plan),
            [("a".to_owned(), Action::Adopt, Reason::Unowned)]
        );
    }

    #[test]
    fn a_marker_without_an_inventory_entry_is_reclaimed() {
        let plan = compute(&[want("a", "111111")], &[have("a", "111111", true)], &[]);
        assert_eq!(
            actions(&plan),
            [("a".to_owned(), Action::Reclaim, Reason::NotInInventory)]
        );
    }

    #[test]
    fn a_referenced_thing_is_never_changed() {
        let plan = compute(
            &[want("a", "111111")],
            &[have("a", "222222", false)],
            &[entry("a", Ownership::Referenced)],
        );
        assert_eq!(plan.changes.len(), 0, "{:?}", plan.changes);
        assert_eq!(plan.unchanged.len(), 1);
    }

    #[test]
    fn a_referenced_thing_that_is_missing_is_blocked_not_created() {
        let plan = compute(
            &[want("a", "111111")],
            &[],
            &[entry("a", Ownership::Referenced)],
        );
        assert_eq!(
            actions(&plan),
            [("a".to_owned(), Action::Blocked, Reason::Blocked)]
        );
    }

    #[test]
    fn an_owned_thing_that_no_file_wants_is_deleted_and_an_adopted_one_is_released() {
        let plan = compute(
            &[],
            &[have("a", "1", true), have("b", "1", false)],
            &[entry("a", Ownership::Owned), entry("b", Ownership::Adopted)],
        );
        assert_eq!(
            actions(&plan),
            [
                ("a".to_owned(), Action::Delete, Reason::Removed),
                ("b".to_owned(), Action::Release, Reason::Removed),
            ]
        );
    }

    #[test]
    fn nothing_is_deleted_without_an_inventory_entry() {
        let plan = compute(&[], &[have("a", "1", true)], &[]);
        assert_eq!(plan.changes.len(), 0, "{:?}", plan.changes);
        assert_eq!(plan.not_managed.len(), 1);
    }

    #[test]
    fn an_inventory_entry_whose_thing_is_gone_needs_no_change() {
        let plan = compute(&[], &[], &[entry("a", Ownership::Owned)]);
        assert_eq!(plan.changes.len(), 0, "{:?}", plan.changes);
    }

    #[test]
    fn things_nobody_asked_for_are_counted_as_not_managed() {
        let plan = compute(
            &[want("a", "111111")],
            &[have("a", "111111", true), have("other", "1", false)],
            &[entry("a", Ownership::Owned)],
        );
        assert_eq!(plan.not_managed, [label("other")]);
    }

    #[test]
    fn label_names_match_without_regard_to_case() {
        let plan = compute(
            &[want("factory", "111111")],
            &[have("Factory", "111111", false)],
            &[],
        );
        assert_eq!(
            actions(&plan),
            [("factory".to_owned(), Action::Adopt, Reason::Unowned)]
        );
        assert_eq!(plan.not_managed.len(), 0, "{:?}", plan.not_managed);
    }

    #[test]
    fn a_blocked_thing_is_blocked_whatever_exists() {
        let mut blocked = want("a", "111111");
        blocked.blocked = Some(Blocked {
            reason: "too long".to_owned(),
            help: vec!["shorten it".to_owned()],
        });
        let plan = compute(&[blocked], &[have("a", "111111", true)], &[]);
        assert_eq!(
            actions(&plan),
            [("a".to_owned(), Action::Blocked, Reason::Blocked)]
        );
        assert_eq!(
            plan.changes.first().map(|change| change.help.clone()),
            Some(vec!["too long".to_owned(), "shorten it".to_owned()])
        );
    }

    #[test]
    fn targets_keep_only_the_named_addresses() {
        let mut plan = compute(
            &[want("fact:a", "111111"), want("other", "111111")],
            &[],
            &[],
        );
        plan.retain_targets(&["label.fact:*".to_owned()]);
        assert_eq!(plan.changes.len(), 1);
        plan.retain_targets(&[]);
        assert_eq!(plan.changes.len(), 1);
    }

    #[test]
    fn refresh_only_keeps_drift() {
        let mut old = entry("a", Ownership::Owned);
        old.digest = Some(digest(&fields("111111", "d (managed by fact)")));
        let mut plan = compute(
            &[want("a", "111111"), want("new", "111111")],
            &[have("a", "222222", true)],
            &[old],
        );
        plan.retain_drift();
        assert_eq!(
            actions(&plan),
            [("a".to_owned(), Action::Update, Reason::Drift)]
        );
    }

    #[test]
    fn the_digest_depends_on_the_values_and_not_the_build_order() {
        let mut one = BTreeMap::new();
        one.insert("a".to_owned(), "1".to_owned());
        one.insert("b".to_owned(), "2".to_owned());
        let mut two = BTreeMap::new();
        two.insert("b".to_owned(), "2".to_owned());
        two.insert("a".to_owned(), "1".to_owned());
        assert_eq!(digest(&one), digest(&two));
        two.insert("a".to_owned(), "3".to_owned());
        assert_ne!(digest(&one), digest(&two));
        assert!(digest(&one).starts_with("sha256:"));
        assert_eq!(digest(&one).len(), "sha256:".len() + 64);
    }

    #[test]
    fn the_digest_cannot_be_forged_by_moving_text_between_fields() {
        let mut one = BTreeMap::new();
        one.insert("a".to_owned(), "bc".to_owned());
        let mut two = BTreeMap::new();
        two.insert("ab".to_owned(), "c".to_owned());
        assert_ne!(digest(&one), digest(&two));
    }
}
