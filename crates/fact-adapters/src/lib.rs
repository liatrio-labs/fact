//! Provider adapters and GitHub HTTP/authentication client for fact.

pub mod actions;
pub mod auth;
pub mod broker;
pub mod bundle;
pub mod capability;
pub mod claude;
pub mod cursor;
pub mod diff;
pub mod doctor;
pub mod github;
pub mod http;
pub mod issue_template;
pub mod issues;
pub mod managed;
pub mod model;
pub mod outputs;
pub mod plan;
pub mod provider;
pub mod pull;
pub mod repository;
pub mod secret;
pub mod secrets;

pub use auth::{
    AuthError, BrowserOpener, DEFAULT_DEVICE_SCOPES, DEFAULT_GITHUB_CLIENT_ID,
    DEFAULT_GITHUB_WEB_URL, DeviceCodeChallenge, DeviceFlowLogin, EnvLookup,
    GITHUB_AUTHORIZE_APPS_URL, GITHUB_CLIENT_ID_ENV, GhCli, KEYRING_GITHUB_ACCOUNT,
    KEYRING_SERVICE, KeyringTokenStore, LogoutOutcome, ResolvedToken, SystemBrowser, SystemEnv,
    SystemGhCli, TokenSource, TokenStore, TokenStoreError, github_client_id, logout_github,
    poll_device_flow, resolve_github_token, start_device_flow,
};
pub use capability::{Capability, CapabilityError, CapabilityLevel, CapabilitySet, ProviderKind};
pub use github::{
    AuthIdentity, ClientStats, DEFAULT_GITHUB_API_URL, GitHubClient, GitHubError, RateLimit,
    RateLimitBucket, RateLimitOverview, RateLimitResources, RemoteFile, RepoRole, RepositoryInfo,
    RetryPolicy, TraceFn, parse_retry_after,
};
pub use http::{
    BoxFuture, Clock, ClockJitter, HttpRequest, HttpResponse, HttpTransport, Jitter, Method,
    ReqwestTransport, Sleeper, SystemClock, TokioSleeper, TransportError, ZeroJitter, block_on,
};
pub use issues::GitHubIssues;
pub use model::*;
pub use provider::{
    AgentProvider, EventProvider, ProjectToolProvider, Provider, Reconcile, RepositoryProvider,
};
pub use repository::GitHubRepository;
pub use secret::{SecretString, scrub_secrets};
