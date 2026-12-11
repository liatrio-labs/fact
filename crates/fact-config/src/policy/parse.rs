//! Reads a policy file. Every problem points at the file, the line, and the column. A policy
//! with any error is not returned, so no reader sees a half-valid policy.

use std::ops::Range;

use fact_diag::{CodeInfo, Diagnostic, codes};
use semver::VersionReq;
use serde_saphyr::Spanned;

use super::date::Date;
use super::model::{AppliesTo, Field, Kind, Operand, Policy, Rule, Scope, Stance, Test, Waiver};
use super::repo::{RepoGlob, RepoName};
use crate::factory::is_valid_name;
use crate::frontmatter::{self, SplitError};
use crate::grammar::{self, Amount, GrammarError};
use crate::keys::closest;
use crate::layers::{SourceFile, file_lines, plain_source, source_of};
use crate::node::{Entry, Node};
use crate::parse::{self, ParseError, position};
use crate::shape::{key_range, value_range};
use crate::source::Source;

/// The policy format major version that this fact reads.
pub const SUPPORTED_VERSION: u64 = 1;

const TOP_KEYS: &[&str] = &[
    "version",
    "name",
    "fact-version",
    "applies-to",
    "rules",
    "waivers",
];
const RULE_KEYS: &[&str] = &[
    "id",
    "field",
    "in",
    "not-in",
    "equals",
    "at-most",
    "at-least",
    "required",
    "mode",
    "enforce-from",
];
const OPERATORS: &[&str] = &["equals", "in", "not-in", "at-most", "at-least", "required"];
const WAIVER_KEYS: &[&str] = &["rule", "repo", "agent", "reason", "expires"];
const APPLIES_KEYS: &[&str] = &["repos", "exclude", "custom-properties"];

/// Reads a policy file. `owner` is the owner of the repository that holds the policy. A policy
/// with no `applies-to.repos` covers every repository of that owner, or every repository when
/// the owner is not known.
pub fn parse(file: &SourceFile, owner: Option<&str>) -> Result<Policy, Vec<Diagnostic>> {
    let split = match frontmatter::split(&file.text) {
        Ok(split) => split,
        Err(error) => return Err(vec![fence_finding(&plain_source(file), &error)]),
    };
    let source = source_of(file, &split);
    let entries = match parse::parse_entries(source.frontmatter_text()) {
        Ok(entries) => entries,
        Err(error) => return Err(vec![parse_finding(&source, &error)]),
    };
    let mut reader = Reader {
        source: &source,
        findings: Vec::new(),
    };
    let policy = reader.policy(&entries, owner);
    match policy {
        Some(policy) if reader.findings.is_empty() => Ok(policy),
        _ => Err(reader.findings),
    }
}

fn fence_finding(plain: &Source, error: &SplitError) -> Diagnostic {
    let (summary, range) = match error {
        SplitError::MissingOpening { first_line } => (
            "the policy file does not start with frontmatter",
            first_line.clone(),
        ),
        SplitError::Unclosed { opening } => (
            "the frontmatter of the policy file is not closed",
            opening.clone(),
        ),
    };
    plain
        .finding(&codes::MW0501, summary, range)
        .help("start the file with a line that is exactly `---`, then the rules, then another line that is exactly `---`")
}

fn parse_finding(source: &Source, error: &ParseError) -> Diagnostic {
    let range_at = |at: &Option<crate::parse::Position>| {
        at.map_or_else(|| source.opening.clone(), |at| source.value_range(at))
    };
    match error {
        ParseError::Duplicate { key, at } => source
            .finding(
                &codes::MW0501,
                format!("`{key}` is set twice in the policy file"),
                at.map_or_else(|| source.opening.clone(), |at| source.key_range(at)),
            )
            .help(format!("remove one of the two `{key}` entries")),
        ParseError::TooLarge { at } => source
            .finding(
                &codes::MW0501,
                "the policy frontmatter is too large or too deeply nested",
                range_at(at),
            )
            .help("keep the rules small; explain them in the body"),
        ParseError::Syntax { message, at } => source
            .finding(
                &codes::MW0501,
                "the policy frontmatter is not valid YAML",
                range_at(at),
            )
            .note(file_lines(source, message))
            .help("fix the syntax where the parser stopped"),
        ParseError::NotAMapping { at } => source
            .finding(
                &codes::MW0501,
                "the policy frontmatter must be `key: value` settings",
                range_at(at),
            )
            .help("write each setting as `key: value` on its own line"),
    }
}

struct Reader<'a> {
    source: &'a Source,
    findings: Vec<Diagnostic>,
}

impl Reader<'_> {
    fn policy(&mut self, entries: &[Entry], owner: Option<&str>) -> Option<Policy> {
        self.unknown_keys(entries, TOP_KEYS, "policy");
        self.version(entries);
        let name = self.name(entries);
        let fact_version = find(entries, "fact-version").and_then(|entry| self.fact_version(entry));
        let applies_to = self.applies_to(find(entries, "applies-to"), owner);
        let rules = find(entries, "rules").map_or_else(Vec::new, |entry| self.rules(entry));
        let waivers =
            find(entries, "waivers").map_or_else(Vec::new, |entry| self.waivers(entry, &rules));
        Some(Policy {
            source: self.source.clone(),
            name: name?,
            fact_version,
            applies_to,
            rules,
            waivers,
        })
    }

    fn report(
        &mut self,
        code: &'static CodeInfo,
        summary: String,
        range: Range<usize>,
        help: String,
    ) {
        self.findings
            .push(self.source.finding(code, summary, range).help(help));
    }

    fn invalid(&mut self, summary: String, range: Range<usize>, help: impl Into<String>) {
        self.report(&codes::MW0501, summary, range, help.into());
    }

    fn wrong_type(&mut self, key: &str, entry: &Entry, expected: &str) {
        self.invalid(
            format!("`{key}` must be {expected}"),
            value_range(self.source, entry),
            format!("write `{key}` as {expected}"),
        );
    }

    fn unknown_keys(&mut self, entries: &[Entry], known: &[&str], what: &str) {
        for entry in entries {
            let key = entry.key.value.as_str();
            if known.contains(&key) {
                continue;
            }
            let help = closest(key, known).map_or_else(
                || format!("remove `{key}`; the keys are {}", join(known)),
                |suggestion| format!("did you mean `{suggestion}`?"),
            );
            self.invalid(
                format!("unknown {what} key `{key}`"),
                key_range(self.source, entry),
                help,
            );
        }
    }

    fn text<'e>(&mut self, entry: &'e Entry) -> Option<&'e str> {
        if let Node::Text(text) = &entry.value.value {
            Some(text)
        } else {
            self.wrong_type(&entry.key.value, entry, "text");
            None
        }
    }

    fn version(&mut self, entries: &[Entry]) {
        let Some(entry) = find(entries, "version") else {
            self.invalid(
                "the policy has no `version`".to_owned(),
                self.source.opening.clone(),
                format!("add `version: {SUPPORTED_VERSION}`"),
            );
            return;
        };
        match &entry.value.value {
            Node::Other(serde_json::Value::Number(number)) => {
                if number.as_u64() != Some(SUPPORTED_VERSION) {
                    self.invalid(
                        format!("policy format version `{number}` is not known to this fact, which reads version {SUPPORTED_VERSION}"),
                        value_range(self.source, entry),
                        "upgrade fact (`fact self update`), or ask the policy owner which fact to use",
                    );
                }
            }
            _ => self.wrong_type("version", entry, "an integer"),
        }
    }

    fn name(&mut self, entries: &[Entry]) -> Option<String> {
        let Some(entry) = find(entries, "name") else {
            self.invalid(
                "the policy has no `name`".to_owned(),
                self.source.opening.clone(),
                "add `name: <lowercase-name>`; every finding shows it",
            );
            return None;
        };
        let name = self.text(entry)?;
        if is_valid_name(name) {
            Some(name.to_owned())
        } else {
            self.invalid(
                format!("`name` is `{name}`, which is not a valid policy name"),
                value_range(self.source, entry),
                "use lowercase letters, digits, and `-`, start with a letter, and keep it to 32 characters",
            );
            None
        }
    }

    fn fact_version(&mut self, entry: &Entry) -> Option<(VersionReq, Range<usize>)> {
        let text = self.text(entry)?;
        let range = value_range(self.source, entry);
        match VersionReq::parse(text) {
            Ok(requirement) => Some((requirement, range)),
            Err(error) => {
                self.invalid(
                    format!("`fact-version` is `{text}`, which is not a version requirement"),
                    range,
                    format!(
                        "{error}; write it like a Cargo requirement, for example `>=0.1.0, <0.3.0`"
                    ),
                );
                None
            }
        }
    }

    fn applies_to(&mut self, entry: Option<&Entry>, owner: Option<&str>) -> AppliesTo {
        let default_repos = vec![owner.map_or_else(RepoGlob::everything, RepoGlob::owner_wide)];
        let mut applies = AppliesTo {
            repos: default_repos,
            exclude: Vec::new(),
            custom_properties: Vec::new(),
        };
        let Some(entry) = entry else {
            return applies;
        };
        let Node::Map(inner) = &entry.value.value else {
            self.wrong_type(
                "applies-to",
                entry,
                "a map of `repos`, `exclude`, and `custom-properties`",
            );
            return applies;
        };
        self.unknown_keys(inner, APPLIES_KEYS, "`applies-to`");
        if let Some(repos) = find(inner, "repos") {
            let globs = self.globs(repos);
            if matches!(&repos.value.value, Node::List(items) if items.is_empty()) {
                self.invalid(
                    "`applies-to.repos` is empty, so the policy would cover nothing".to_owned(),
                    value_range(self.source, repos),
                    "list at least one `owner/name` pattern, or remove `repos` to cover every repository of the owner",
                );
            } else if !globs.is_empty() {
                applies.repos = globs;
            }
        }
        if let Some(exclude) = find(inner, "exclude") {
            applies.exclude = self.globs(exclude);
        }
        if let Some(properties) = find(inner, "custom-properties") {
            applies.custom_properties = self.custom_properties(properties);
        }
        applies
    }

    fn globs(&mut self, entry: &Entry) -> Vec<RepoGlob> {
        let key = entry.key.value.as_str();
        let mut globs = Vec::new();
        let patterns = self
            .text_list(entry, "a list of `owner/name` patterns")
            .unwrap_or_default();
        for (text, range) in patterns {
            match RepoGlob::parse(&text) {
                Some(glob) => globs.push(glob),
                None => self.invalid(
                    format!("`{text}` in `{key}` is not an `owner/name` pattern"),
                    range,
                    "write `owner/name`, with `*` or `?` inside a part, for example `acme/sandbox-*`",
                ),
            }
        }
        globs
    }

    fn custom_properties(&mut self, entry: &Entry) -> Vec<(String, Vec<String>)> {
        let Node::Map(inner) = &entry.value.value else {
            self.wrong_type(
                "custom-properties",
                entry,
                "a map from property name to values",
            );
            return Vec::new();
        };
        let mut properties = Vec::new();
        for property in inner {
            let values = match &property.value.value {
                Node::Text(text) => vec![text.clone()],
                _ => self
                    .text_list(property, "text, or a list of text")
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(text, _)| text)
                    .collect(),
            };
            properties.push((property.key.value.clone(), values));
        }
        properties
    }

    /// The text items of a list, with their ranges. Other items are reported.
    fn text_list(&mut self, entry: &Entry, expected: &str) -> Option<Vec<(String, Range<usize>)>> {
        let Node::List(items) = &entry.value.value else {
            self.wrong_type(&entry.key.value, entry, expected);
            return None;
        };
        let mut texts = Vec::new();
        for item in items {
            let range = self.item_range(item);
            if let Node::Text(text) = &item.value {
                texts.push((text.clone(), range));
            } else {
                self.invalid(
                    format!("an item of `{}` is not text", entry.key.value),
                    range,
                    format!("write each item of `{}` as text", entry.key.value),
                );
            }
        }
        Some(texts)
    }

    fn item_range(&self, item: &Spanned<Node>) -> Range<usize> {
        self.source.value_range(position(&item.referenced))
    }

    fn rules(&mut self, entry: &Entry) -> Vec<Rule> {
        let Node::List(items) = &entry.value.value else {
            self.wrong_type("rules", entry, "a list of rules");
            return Vec::new();
        };
        let mut rules: Vec<Rule> = Vec::new();
        for item in items {
            if let Some(rule) = self.rule(item, &rules) {
                rules.push(rule);
            }
        }
        rules
    }

    fn rule(&mut self, item: &Spanned<Node>, earlier: &[Rule]) -> Option<Rule> {
        let at = self.item_range(item);
        let Node::Map(entries) = &item.value else {
            self.invalid(
                "a rule must be a map with `id`, `field`, and one operator".to_owned(),
                at,
                "write `- id: ...` followed by `field:` and one operator",
            );
            return None;
        };
        self.unknown_keys(entries, RULE_KEYS, "rule");
        let id = self.rule_id(entries, earlier, &at);
        let field = self.field(entries, &at);
        let test = field.and_then(|field| self.operator(entries, field, &at));
        let stance = self.stance(entries);
        Some(Rule {
            id: id?,
            field: field?,
            test: test?,
            stance: stance?,
        })
    }

    fn rule_id(
        &mut self,
        entries: &[Entry],
        earlier: &[Rule],
        at: &Range<usize>,
    ) -> Option<String> {
        let Some(entry) = find(entries, "id") else {
            self.invalid(
                "a rule has no `id`".to_owned(),
                at.clone(),
                "add `id: <lowercase-id>`",
            );
            return None;
        };
        let id = self.text(entry)?;
        let range = value_range(self.source, entry);
        if !is_valid_name(id) {
            self.invalid(
                format!("rule id `{id}` is not valid"),
                range,
                "use lowercase letters, digits, and `-`, start with a letter, and keep it to 32 characters",
            );
            None
        } else if earlier.iter().any(|rule| rule.id == id) {
            self.invalid(
                format!("rule id `{id}` is used twice"),
                range,
                "give each rule its own id; waivers name rules by id",
            );
            None
        } else {
            Some(id.to_owned())
        }
    }

    fn field(&mut self, entries: &[Entry], at: &Range<usize>) -> Option<Field> {
        let Some(entry) = find(entries, "field") else {
            self.invalid(
                "a rule has no `field`".to_owned(),
                at.clone(),
                format!("add `field:`, one of {}", field_names()),
            );
            return None;
        };
        let name = self.text(entry)?;
        let found = Field::from_name(name);
        if found.is_none() {
            let names: Vec<&str> = Field::ALL.iter().map(|field| field.name()).collect();
            let help = closest(name, &names).map_or_else(
                || format!("the fields are {}", field_names()),
                |suggestion| {
                    format!(
                        "did you mean `{suggestion}`? the fields are {}",
                        field_names()
                    )
                },
            );
            self.report(
                &codes::MW0503,
                format!("`{name}` is not a policy field"),
                value_range(self.source, entry),
                help,
            );
        }
        found
    }

    fn operator(&mut self, entries: &[Entry], field: Field, at: &Range<usize>) -> Option<Test> {
        let present: Vec<&Entry> = entries
            .iter()
            .filter(|entry| OPERATORS.contains(&entry.key.value.as_str()))
            .collect();
        match present.as_slice() {
            [] => {
                self.invalid(
                    "a rule has no operator".to_owned(),
                    at.clone(),
                    format!("add one of {}", join(&operators(field.kind()))),
                );
                None
            }
            [one] => self.test(one, field),
            [_, second, ..] => {
                self.invalid(
                    "a rule has more than one operator".to_owned(),
                    key_range(self.source, second),
                    "keep one operator per rule; write a second rule for the other test",
                );
                None
            }
        }
    }

    fn test(&mut self, entry: &Entry, field: Field) -> Option<Test> {
        let operator = entry.key.value.as_str();
        let kind = field.kind();
        if !operators(kind).contains(&operator) {
            self.invalid(
                format!(
                    "`{operator}` does not fit `{}`, which holds {}",
                    field.name(),
                    describe(kind)
                ),
                key_range(self.source, entry),
                format!("use one of {}", join(&operators(kind))),
            );
            return None;
        }
        match operator {
            "required" => {
                if matches!(
                    entry.value.value,
                    Node::Other(serde_json::Value::Bool(true))
                ) {
                    return Some(Test::Required);
                }
                self.invalid(
                    "`required` must be `true`".to_owned(),
                    value_range(self.source, entry),
                    "write `required: true`, or remove the rule",
                );
                None
            }
            "in" | "not-in" => {
                let list: Vec<String> = self
                    .text_list(entry, "a list of text")?
                    .into_iter()
                    .map(|(text, _)| text)
                    .collect();
                if list.is_empty() {
                    self.invalid(
                        format!("`{operator}` needs at least one value"),
                        value_range(self.source, entry),
                        format!("list the values, for example `{operator}: [a, b]`"),
                    );
                    None
                } else if operator == "in" {
                    Some(Test::In(list))
                } else {
                    Some(Test::NotIn(list))
                }
            }
            "at-most" => self.amount(entry).map(Test::AtMost),
            "at-least" => self.amount(entry).map(Test::AtLeast),
            _ => self.operand(entry, kind).map(Test::Equals),
        }
    }

    fn operand(&mut self, entry: &Entry, kind: Kind) -> Option<Operand> {
        match kind {
            Kind::Text => self.text(entry).map(|text| Operand::Text(text.to_owned())),
            Kind::Amount => self.amount(entry).map(Operand::Amount),
            Kind::Bool => {
                if let Node::Other(serde_json::Value::Bool(value)) = &entry.value.value {
                    return Some(Operand::Bool(*value));
                }
                self.wrong_type("equals", entry, "`true` or `false`");
                None
            }
        }
    }

    fn amount(&mut self, entry: &Entry) -> Option<Amount> {
        let key = entry.key.value.as_str();
        let text = self.text(entry)?;
        match grammar::parse_amount(text) {
            Ok(amount) => Some(amount),
            Err(error) => {
                let help = match error {
                    GrammarError::Overflow => "use a smaller amount".to_owned(),
                    GrammarError::Malformed { .. } => {
                        "write a number of dollars and `usd`, for example `10usd` or `0.50usd`"
                            .to_owned()
                    }
                };
                self.invalid(
                    format!("`{key}` must be an amount like `10usd`"),
                    value_range(self.source, entry),
                    help,
                );
                None
            }
        }
    }

    fn stance(&mut self, entries: &[Entry]) -> Option<Stance> {
        let warn = match find(entries, "mode") {
            None => false,
            Some(entry) => match self.text(entry)? {
                "enforce" => false,
                "warn" => true,
                other => {
                    self.invalid(
                        format!("`mode` is `{other}`, which is not a mode"),
                        value_range(self.source, entry),
                        "use `enforce` or `warn`",
                    );
                    return None;
                }
            },
        };
        match find(entries, "enforce-from") {
            Some(entry) => self.date(entry).map(Stance::EnforceFrom),
            None if warn => Some(Stance::Warn),
            None => Some(Stance::Enforce),
        }
    }

    fn date(&mut self, entry: &Entry) -> Option<Date> {
        let key = entry.key.value.as_str();
        let text = self.text(entry)?;
        let date = Date::parse(text);
        if date.is_none() {
            self.invalid(
                format!("`{key}` is `{text}`, which is not a date"),
                value_range(self.source, entry),
                "write a real date as `YYYY-MM-DD`, for example `2027-03-01`",
            );
        }
        date
    }

    fn waivers(&mut self, entry: &Entry, rules: &[Rule]) -> Vec<Waiver> {
        let Node::List(items) = &entry.value.value else {
            self.wrong_type("waivers", entry, "a list of waivers");
            return Vec::new();
        };
        items
            .iter()
            .filter_map(|item| self.waiver(item, rules))
            .collect()
    }

    fn waiver(&mut self, item: &Spanned<Node>, rules: &[Rule]) -> Option<Waiver> {
        let at = self.item_range(item);
        let Node::Map(entries) = &item.value else {
            self.invalid(
                "a waiver must be a map with `rule`, `repo`, `reason`, and `expires`".to_owned(),
                at,
                "write `- rule: ...` followed by the other keys",
            );
            return None;
        };
        self.unknown_keys(entries, WAIVER_KEYS, "waiver");
        let reason = self.reason(entries, &at);
        let rule = self.waived_rule(entries, rules, &at);
        let repo = self.waiver_repo(entries, &at);
        let agent = self.waiver_agent(
            entries,
            rule.and_then(|id| rules.iter().find(|rule| rule.id == id)),
        );
        let expires = self.expiry(entries, &at);
        let (expires, expires_at) = expires?;
        Some(Waiver {
            rule: rule?.to_owned(),
            repo: repo?,
            agent: agent.ok()?,
            reason: reason?,
            expires,
            at: expires_at,
        })
    }

    fn reason(&mut self, entries: &[Entry], at: &Range<usize>) -> Option<String> {
        let (range, reason) = match find(entries, "reason") {
            None => (at.clone(), None),
            Some(entry) => match &entry.value.value {
                Node::Text(text) => (value_range(self.source, entry), Some(text.as_str())),
                Node::Other(serde_json::Value::Null) => (key_range(self.source, entry), None),
                _ => {
                    self.wrong_type("reason", entry, "text");
                    return None;
                }
            },
        };
        if let Some(text) = reason.map(str::trim).filter(|text| !text.is_empty()) {
            return Some(text.to_owned());
        }
        self.report(
            &codes::MW0505,
            "a waiver has no reason".to_owned(),
            range,
            "add `reason:` with why the exception is needed and who agreed".to_owned(),
        );
        None
    }

    fn waived_rule<'r>(
        &mut self,
        entries: &[Entry],
        rules: &'r [Rule],
        at: &Range<usize>,
    ) -> Option<&'r str> {
        let Some(entry) = find(entries, "rule") else {
            self.invalid(
                "a waiver has no `rule`".to_owned(),
                at.clone(),
                "add `rule:` with the id of the rule to waive",
            );
            return None;
        };
        let id = self.text(entry)?;
        if let Some(rule) = rules.iter().find(|rule| rule.id == id) {
            return Some(&rule.id);
        }
        let ids: Vec<&str> = rules.iter().map(|rule| rule.id.as_str()).collect();
        let help = closest(id, &ids).map_or_else(
            || format!("the rule ids are {}", join(&ids)),
            |suggestion| format!("did you mean `{suggestion}`?"),
        );
        self.invalid(
            format!("the waiver names `{id}`, but the policy has no rule with that id"),
            value_range(self.source, entry),
            help,
        );
        None
    }

    fn waiver_repo(&mut self, entries: &[Entry], at: &Range<usize>) -> Option<RepoName> {
        let Some(entry) = find(entries, "repo") else {
            self.invalid(
                "a waiver has no `repo`".to_owned(),
                at.clone(),
                "add `repo: owner/name`",
            );
            return None;
        };
        let text = self.text(entry)?;
        let repo = RepoName::parse(text);
        if repo.is_none() {
            self.invalid(
                format!("`repo` is `{text}`, which is not one repository"),
                value_range(self.source, entry),
                "write `owner/name` with no `*`; a waiver covers one repository, so it cannot grow to cover new ones",
            );
        }
        repo
    }

    /// `Ok(None)` is a waiver for the whole repository. `Err` means a finding was reported.
    fn waiver_agent(
        &mut self,
        entries: &[Entry],
        rule: Option<&Rule>,
    ) -> Result<Option<String>, ()> {
        let Some(entry) = find(entries, "agent") else {
            return Ok(None);
        };
        let agent = self.text(entry).ok_or(())?;
        if rule.is_some_and(|rule| rule.field.scope() == Scope::Factory) {
            self.invalid(
                format!("`agent: {agent}` cannot narrow a rule on a factory setting"),
                key_range(self.source, entry),
                "remove `agent`; a factory setting is not in one agent file",
            );
            return Err(());
        }
        Ok(Some(agent.to_owned()))
    }

    fn expiry(&mut self, entries: &[Entry], at: &Range<usize>) -> Option<(Date, Range<usize>)> {
        let Some(entry) = find(entries, "expires") else {
            self.invalid(
                "a waiver has no `expires`".to_owned(),
                at.clone(),
                "add `expires: YYYY-MM-DD`",
            );
            return None;
        };
        let date = self.date(entry)?;
        Some((date, value_range(self.source, entry)))
    }
}

fn find<'e>(entries: &'e [Entry], key: &str) -> Option<&'e Entry> {
    entries.iter().find(|entry| entry.key.value == key)
}

fn operators(kind: Kind) -> Vec<&'static str> {
    match kind {
        Kind::Text => vec!["equals", "in", "not-in", "required"],
        Kind::Amount => vec!["equals", "at-most", "at-least", "required"],
        Kind::Bool => vec!["equals", "required"],
    }
}

fn describe(kind: Kind) -> &'static str {
    match kind {
        Kind::Text => "text",
        Kind::Amount => "an amount",
        Kind::Bool => "true or false",
    }
}

fn field_names() -> String {
    join(
        &Field::ALL
            .iter()
            .map(|field| field.name())
            .collect::<Vec<_>>(),
    )
}

fn join(names: &[&str]) -> String {
    names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ")
}
