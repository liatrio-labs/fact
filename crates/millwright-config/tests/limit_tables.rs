//! The limit support that `mw validate` reports (`MW0415`) must agree with the capability tables
//! that the adapters declare, so that every declared limit is either enforced or reported.
#![allow(clippy::expect_used)]

use std::sync::Arc;

use millwright_adapters::capability::{Capability, CapabilityLevel, CapabilitySet};
use millwright_adapters::claude::ClaudeCodeAction;
use millwright_adapters::cursor::{self, CursorAgents, CursorClient};
use millwright_adapters::{GitHubClient, Provider, SecretString};
use millwright_config::capability::{Support, limit_support};
use millwright_testkit::cursor::FakeCursor;
use millwright_testkit::github::FakeGitHub;

const LIMITS: [(&str, Capability); 3] = [
    ("timeout", Capability::LimitsTimeout),
    ("max-turns", Capability::LimitsMaxTurns),
    ("budget", Capability::LimitsBudget),
];

fn claude() -> CapabilitySet {
    let client = GitHubClient::with_transport(
        SecretString::new("tok"),
        Arc::new(FakeGitHub::new("acme", "web")),
    );
    ClaudeCodeAction::new(client, "acme", "web", None)
        .capabilities()
        .clone()
}

fn cursor_api() -> CapabilitySet {
    let client =
        CursorClient::with_transport(SecretString::new("key"), Arc::new(FakeCursor::new("key")));
    CursorAgents::new(client, "https://github.com/acme/web")
        .capabilities()
        .clone()
}

fn support_of(level: CapabilityLevel) -> Support {
    match level {
        CapabilityLevel::Native => Support::Native,
        CapabilityLevel::Emulated => Support::Emulated,
        CapabilityLevel::Manual | CapabilityLevel::Unsupported => Support::Unsupported,
    }
}

#[test]
fn the_validator_reports_exactly_what_the_adapter_tables_cannot_enforce() {
    let tables = [
        ("claude-code-action", claude()),
        ("cursor", cursor_api()),
        ("cursor", cursor::automation::capabilities()),
    ];
    for (provider, table) in &tables {
        for (limit, capability) in LIMITS {
            assert_eq!(
                limit_support(provider, limit),
                Some(support_of(table.level(capability))),
                "{provider} `limits.{limit}` is declared {} by the adapter",
                table.level(capability),
            );
        }
    }
}
