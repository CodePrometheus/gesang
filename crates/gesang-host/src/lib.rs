//! Shared transport adapters for standalone and embedded application hosts.

mod auth;
mod autonomy;
mod biometric_auth;
mod commands;
mod control;
mod credentials;
mod engine;
mod goals;
mod host;
mod jobs;
mod lineage;
mod memory;
mod multi_host;
mod openapi;
mod personal_model;
mod push;
mod releases;
mod routes;
mod rsi_memory;
mod runtime;
mod sandbox;
mod sse;
mod subscription;

pub use auth::{
    AuthError, AuthenticatedCaller, CallerAuthenticator, CallerScopes, PluginAuthenticator,
    ServiceAccessAuthenticator,
};
pub use biometric_auth::{STEP_UP_HEADER, seed_initial_password_if_empty};
pub use commands::{
    CommandGateway, CommandGatewayPolicy, observe_command_scope, submit_command_scope,
};
pub use control::{ControlPlane, ControlPolicy, ExecutionAction};
pub use credentials::{ControlKey, ControlToken};
pub use engine::{
    ArtifactDownload, ArtifactRead, EngineAdapter, EngineConnectionPolicy, EngineConnector,
    EngineEndpoint, EngineEventStream,
};
pub use goals::{ArtifactDownloadPolicy, GoalGateway, observe_goal_scope};
pub use host::{GesangHost, GesangHostBuilder, HostBuildError};
pub use jobs::{JobAuthority, JobControlKey, TransactionalJobPolicy};
pub use multi_host::{HubSseHub, NodeConnectionRegistry};
pub use openapi::document as openapi_document;
pub use personal_model::{PersonalCredentialChange, PersonalCredentialClaims};
pub use push::{
    FcmPushSender, PushDispatcher, PushError, PushSender, UnifiedPushPolicy, UnifiedPushSender,
    validate_unified_push_endpoint,
};
pub use rsi_memory::run_scheduled_rsi_distillation;
pub use sandbox::SandboxGateway;
pub use sse::SseHub;
pub use subscription::SubscriptionChallenge;
