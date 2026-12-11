//! Risk acceptances (`security.accept` in `_factory.md`) and `MW-S016`.
//!
//! An acceptance names a rule, optionally one agent, a reason, and the last day it holds. While
//! it holds, the findings that it covers are dropped from the report and listed as accepted
//! risks. An acceptance that is expired, or that has no reason or no expiry, holds nothing, so
//! the finding it covered is reported again, next to `MW-S016`.

use fact_diag::{CodeInfo, Diagnostic, codes, lookup, suggest};
use serde_saphyr::Spanned;

use super::world::{Raised, World};
use crate::keys::closest;
use crate::node::{Entry, Node};
use crate::parse::position;
use crate::policy::Date;
use crate::policy::facts::Place;
use crate::shape::{key_range, value_range};

const KEYS: &[&str] = &["rule", "agent", "reason", "expires"];

/// A risk that the team accepted, and that is still in force.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    /// The rule, for example `MW-S001`.
    pub rule: &'static str,
    /// The agent that the acceptance covers, or `None` for every agent.
    pub agent: Option<String>,
    /// Why the team accepted it.
    pub reason: String,
    /// The last day that it holds.
    pub expires: Date,
    /// How many findings it covered in this run.
    pub covered: usize,
}

struct Acceptance {
    rule: &'static CodeInfo,
    agent: Option<String>,
    reason: Option<String>,
    expires: Option<Date>,
    covered: usize,
}

/// What `security.accept` says.
pub(super) struct Acceptances {
    list: Vec<Acceptance>,
    /// The findings about the acceptances themselves.
    pub findings: Vec<Diagnostic>,
}

impl Acceptances {
    /// Whether an acceptance in force covers the finding.
    pub(super) fn covers(&mut self, finding: &Raised, today: Option<Date>) -> bool {
        for acceptance in &mut self.list {
            let agent_matches = match (&acceptance.agent, &finding.agent) {
                (None, _) => true,
                (Some(wanted), Some(found)) => wanted == found,
                (Some(_), None) => false,
            };
            if std::ptr::eq(acceptance.rule, finding.rule)
                && agent_matches
                && in_force(acceptance, today)
            {
                acceptance.covered += 1;
                return true;
            }
        }
        false
    }

    /// The acceptances in force, with how many findings each covered.
    pub(super) fn in_force(&self, today: Option<Date>) -> Vec<Accepted> {
        self.list
            .iter()
            .filter(|acceptance| in_force(acceptance, today))
            .filter_map(|acceptance| {
                Some(Accepted {
                    rule: acceptance.rule.id,
                    agent: acceptance.agent.clone(),
                    reason: acceptance.reason.clone()?,
                    expires: acceptance.expires?,
                    covered: acceptance.covered,
                })
            })
            .collect()
    }
}

fn in_force(acceptance: &Acceptance, today: Option<Date>) -> bool {
    acceptance.reason.is_some()
        && acceptance
            .expires
            .is_some_and(|expires| today.is_none_or(|today| today <= expires))
}

/// Reads `security.accept`.
pub(super) fn read(world: &World<'_>, today: Option<Date>) -> Acceptances {
    let mut reader = Reader {
        world,
        today,
        result: Acceptances {
            list: Vec::new(),
            findings: Vec::new(),
        },
    };
    if let Some(entry) = world.factory_entry(&["security", "accept"]) {
        reader.accept(entry);
    }
    reader.result
}

/// The agents an acceptance covers. `Unknown` is a name that is not an agent: it is reported and
/// the acceptance is dropped.
enum Scope {
    Every,
    One(String),
    Unknown,
}

struct Reader<'w, 'a> {
    world: &'w World<'a>,
    today: Option<Date>,
    result: Acceptances,
}

impl Reader<'_, '_> {
    fn report(&mut self, code: &'static CodeInfo, summary: String, at: &Place, help: String) {
        let diagnostic = self.world.finding(code, summary, at).help(help);
        self.result.findings.push(diagnostic);
    }

    fn invalid(&mut self, summary: String, at: &Place, help: String) {
        self.report(&codes::MW0424, summary, at, help);
    }

    fn accept(&mut self, entry: &Entry) {
        let Some(place) = self.world.factory_value(entry) else {
            return;
        };
        let Node::List(items) = &entry.value.value else {
            self.invalid(
                "`security.accept` must be a list of acceptances".to_owned(),
                &place,
                "write each acceptance as `- rule: MW-S001`, with `reason` and `expires`"
                    .to_owned(),
            );
            return;
        };
        for item in items {
            self.item(item);
        }
    }

    fn item(&mut self, item: &Spanned<Node>) {
        let Some(factory) = self.world.factory else {
            return;
        };
        let at = Place {
            path: factory.source.path.clone(),
            range: factory.source.value_range(position(&item.referenced)),
        };
        let Node::Map(entries) = &item.value else {
            self.invalid(
                "an acceptance must be a map with `rule`, `reason`, and `expires`".to_owned(),
                &at,
                "write `- rule: MW-S001` followed by `reason:` and `expires:`".to_owned(),
            );
            return;
        };
        self.unknown_keys(entries);
        let Some(rule) = self.rule(entries, &at) else {
            return;
        };
        let agent = match self.agent(entries) {
            Scope::Every => None,
            Scope::One(name) => Some(name),
            Scope::Unknown => return,
        };
        let reason = self.reason(entries, &at, rule);
        let expires = self.expires(entries, &at, rule);
        self.result.list.push(Acceptance {
            rule,
            agent,
            reason,
            expires,
            covered: 0,
        });
    }

    fn unknown_keys(&mut self, entries: &[Entry]) {
        let Some(factory) = self.world.factory else {
            return;
        };
        for entry in entries {
            let key = entry.key.value.as_str();
            if KEYS.contains(&key) {
                continue;
            }
            let at = Place {
                path: factory.source.path.clone(),
                range: key_range(&factory.source, entry),
            };
            let help = closest(key, KEYS).map_or_else(
                || format!("remove `{key}`; the keys are `rule`, `agent`, `reason`, and `expires`"),
                |suggestion| format!("did you mean `{suggestion}`?"),
            );
            self.report(
                &codes::MW0410,
                format!("unknown key `{key}` in an acceptance"),
                &at,
                help,
            );
        }
    }

    fn rule(&mut self, entries: &[Entry], at: &Place) -> Option<&'static CodeInfo> {
        let Some(entry) = entries.iter().find(|entry| entry.key.value == "rule") else {
            self.invalid(
                "an acceptance has no `rule`".to_owned(),
                at,
                "add `rule: MW-S001`, the rule that you accept".to_owned(),
            );
            return None;
        };
        let place = self.world.factory_value(entry)?;
        let Node::Text(id) = &entry.value.value else {
            self.invalid(
                "`rule` must be text, such as `MW-S001`".to_owned(),
                &place,
                "write the rule id".to_owned(),
            );
            return None;
        };
        match lookup(id) {
            Some(info) if info.id.starts_with("MW-S") && info.id != codes::FACT_S016.id => {
                Some(info)
            }
            Some(info) if info.id == codes::FACT_S016.id => {
                self.invalid(
                    "`MW-S016` cannot be accepted".to_owned(),
                    &place,
                    "fix the acceptance that it reports: give it a reason and a future expiry date"
                        .to_owned(),
                );
                None
            }
            _ => {
                let help = suggest(id)
                    .filter(|info| info.id.starts_with("MW-S"))
                    .map_or_else(
                        || {
                            "write a rule id such as `MW-S001`; `fact explain` lists the rules"
                                .to_owned()
                        },
                        |info| format!("did you mean `{}`?", info.id),
                    );
                self.invalid(format!("`{id}` is not a security rule"), &place, help);
                None
            }
        }
    }

    fn agent(&mut self, entries: &[Entry]) -> Scope {
        let Some(entry) = entries.iter().find(|entry| entry.key.value == "agent") else {
            return Scope::Every;
        };
        let Some(place) = self.world.factory_value(entry) else {
            return Scope::Unknown;
        };
        let Node::Text(name) = &entry.value.value else {
            self.invalid(
                "`agent` must be an agent id".to_owned(),
                &place,
                "write the file name of the agent without `.md`".to_owned(),
            );
            return Scope::Unknown;
        };
        let ids: Vec<&str> = self
            .world
            .agents
            .iter()
            .map(|agent| agent.id.as_str())
            .collect();
        if ids.contains(&name.as_str()) {
            return Scope::One(name.clone());
        }
        let help = closest(name, &ids).map_or_else(
            || format!("the agents are {}", ids.join(", ")),
            |suggestion| format!("did you mean `{suggestion}`?"),
        );
        self.report(
            &codes::MW0204,
            format!("agent `{name}` does not exist, so the acceptance covers nothing"),
            &place,
            help,
        );
        Scope::Unknown
    }

    fn reason(&mut self, entries: &[Entry], at: &Place, rule: &CodeInfo) -> Option<String> {
        let entry = entries.iter().find(|entry| entry.key.value == "reason");
        let (place, text) = match entry {
            None => (at.clone(), None),
            Some(entry) => {
                let place = self.world.factory_value(entry)?;
                match &entry.value.value {
                    Node::Text(text) => (place, Some(text.trim())),
                    Node::Other(serde_json::Value::Null) => (self.world.factory_key(entry)?, None),
                    _ => {
                        self.invalid(
                            "`reason` must be text".to_owned(),
                            &place,
                            "write why the team accepts the risk".to_owned(),
                        );
                        return None;
                    }
                }
            }
        };
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            return Some(text.to_owned());
        }
        self.report(
            &codes::FACT_S016,
            format!("the acceptance of `{}` has no reason", rule.id),
            &place,
            "add `reason:` with why the risk is accepted and who agreed".to_owned(),
        );
        None
    }

    fn expires(&mut self, entries: &[Entry], at: &Place, rule: &CodeInfo) -> Option<Date> {
        let Some(entry) = entries.iter().find(|entry| entry.key.value == "expires") else {
            self.report(
                &codes::FACT_S016,
                format!("the acceptance of `{}` has no expiry date", rule.id),
                at,
                "add `expires: YYYY-MM-DD`; an acceptance that never ends is not reviewed"
                    .to_owned(),
            );
            return None;
        };
        let place = self.world.factory_value(entry)?;
        let factory = self.world.factory?;
        let Node::Text(text) = &entry.value.value else {
            self.invalid(
                "`expires` must be a date, written `YYYY-MM-DD`".to_owned(),
                &place,
                "write a real date, for example `2027-03-31`".to_owned(),
            );
            return None;
        };
        let Some(date) = Date::parse(text) else {
            self.invalid(
                format!("`expires` is `{text}`, which is not a date"),
                &place,
                "write a real date as `YYYY-MM-DD`, for example `2027-03-31`".to_owned(),
            );
            return None;
        };
        if self.today.is_some_and(|today| today > date) {
            let place = Place {
                path: factory.source.path.clone(),
                range: value_range(&factory.source, entry),
            };
            self.report(
                &codes::FACT_S016,
                format!("the acceptance of `{}` expired on {date}", rule.id),
                &place,
                "fix the risk, or renew the acceptance with a new date after a review".to_owned(),
            );
        }
        Some(date)
    }
}
