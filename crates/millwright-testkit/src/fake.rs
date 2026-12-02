//! Fakes for each provider kind (`docs/specs/0004-providers.md`).
//!
//! The fakes hold no state yet. The slice that defines a kind's trait gives its fake the
//! behavior that the conformance suite checks (`docs/specs/0009-testing-and-evals.md`).

/// One of the four provider kinds an adapter implements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    /// Where tasks live and how their stage is shown.
    Coordination,
    /// Where code, branches, and pull requests live.
    Repository,
    /// What runs `mw` when something happens.
    Events,
    /// Who does the work in an agent stage.
    Agents,
}

impl ProviderKind {
    /// Every provider kind, once each.
    pub const ALL: [Self; 4] = [
        Self::Coordination,
        Self::Repository,
        Self::Events,
        Self::Agents,
    ];
}

/// A fake adapter. Each fake reports the kind it stands in for.
pub trait Fake {
    /// The provider kind this fake stands in for.
    fn kind(&self) -> ProviderKind;
}

/// A fake for the `coordination` kind.
#[derive(Debug, Default)]
pub struct FakeCoordination;

/// A fake for the `repository` kind.
#[derive(Debug, Default)]
pub struct FakeRepository;

/// A fake for the `events` kind.
#[derive(Debug, Default)]
pub struct FakeEvents;

/// A fake for the `agents` kind.
#[derive(Debug, Default)]
pub struct FakeAgents;

impl Fake for FakeCoordination {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Coordination
    }
}

impl Fake for FakeRepository {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Repository
    }
}

impl Fake for FakeEvents {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Events
    }
}

impl Fake for FakeAgents {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Agents
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_is_one_fake_for_each_kind() {
        let fakes: [&dyn Fake; 4] = [&FakeCoordination, &FakeRepository, &FakeEvents, &FakeAgents];
        let kinds: Vec<ProviderKind> = fakes.iter().map(|fake| fake.kind()).collect();
        assert_eq!(kinds, ProviderKind::ALL);
    }
}
