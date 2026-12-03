//! Test kit for millwright. Used only by tests.
//!
//! It provides fixture directories, an injected clock and ID source so that tests do not
//! depend on time or randomness, and fakes for each provider kind (`docs/specs/0004-providers.md`).

mod app;
pub mod clock;
pub mod conformance;
pub mod cursor;
pub mod fake;
pub mod fixture;
pub mod github;
pub mod http;
pub mod ids;
mod issues;
pub mod managed;
mod secrets;

pub use clock::{Clock, FixedClock, SyncClock};
pub use fake::{FakeAgents, FakeCoordination, FakeEvents, FakeRepository};
pub use fixture::{Fixture, FixtureError, cases, run_cases};
pub use http::{
    CASSETTE_VERSION, Cassette, CassetteError, Exchange, RecordTransport, RecordedRequest,
    RecordedResponse, ReplayTransport,
};
pub use ids::{IdSource, SequentialIds};
