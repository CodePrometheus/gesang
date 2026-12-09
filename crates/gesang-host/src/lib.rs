//! Shared transport adapters for standalone and embedded application hosts.

mod auth;
mod commands;
mod control;
mod credentials;
mod engine;
mod goals;
mod host;
mod jobs;
mod openapi;
mod personal_model;
mod routes;
mod sandbox;
mod sse;
mod subscription;

pub use auth::{
    AuthError, AuthenticatedCaller, CallerAuthenticator, CallerScopes, PluginAuthenticator,
    ServiceAccessAuthenticator,
};
pub use commands::{
    CommandGateway, CommandGatewayPolicy, observe_command_scope, submit_command_scope,
};
pub use control::{ControlPlane, ControlPolicy, ExecutionAction};
pub use credentials::{ControlKey, ControlToken};
pub use engine::{
    ArtifactDownload, ArtifactRead, EngineAdapter, EngineConnectionPolicy, EngineConnector,
    EngineObservation, SubscriptionChange,
};
pub use goals::{ArtifactDownloadPolicy, GoalGateway, observe_goal_scope};
pub use host::{GesangHost, GesangHostBuilder, HostBuildError};
pub use jobs::{JobAuthority, JobControlKey, JobPolicy, TransactionalJobPolicy};
pub use openapi::document as openapi_document;
pub use personal_model::{PersonalCredentialChange, PersonalCredentialClaims};
pub use sandbox::SandboxGateway;
pub use sse::SseHub;
pub use subscription::SubscriptionChallenge;
