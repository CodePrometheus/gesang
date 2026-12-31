//! Embeddable application kernel for durable personal execution hosts.

mod anchor;
mod catalog;
mod configuration;
mod coordination;
mod crypto;
mod custody;
pub mod delta;
mod error;
mod host;
mod kernel;
mod lifecycle;
mod pins;
mod resources;
mod schedule;
mod store;
mod triggers;

pub use anchor::{Anchor, AnchorHead, PendingAnchor};
pub use catalog::{CatalogError, CatalogResult, InstalledPlugin, PluginCatalog, ServiceSelection};
pub use configuration::{
    AdoptionBoundary, Configuration, ConfigurationAccess, ConfigurationCenter, ConfigurationChange,
    ConfigurationKey, ConfigurationRevision, ConfigurationScope, SecretInput, SecretReference,
};
pub use coordination::CoordinationStore;
pub use crypto::PayloadKey;
pub use custody::{
    Custody, CustodyAction, CustodyEnrollment, CustodyKey, CustodyReceipt, CustodyStatus,
    Initialization, InitializationKeyLease, InitializationRequest, InitializationState,
    RuntimeRetirement, ServiceKey, ServiceKeyLease, ServiceKeyVerifier,
};
pub use error::{Error, Result};
pub use host::*;
pub use kernel::{IdleReclaimPolicy, Kernel, RecoveryLane, RuntimePolicy};
pub use lifecycle::{
    CompletedMigration, InstanceIntent, InstancePhase, InstancePlan, InstancePurpose,
    InstanceRecord, PreparationProgress,
};
pub use resources::ResourceBinding;
pub use schedule::{CronExpression, ScheduleSpec};
pub use store::{
    AuthenticatedNode, AuthorizePkceRequest, CoordinationTransaction, CreateNodeCommandResult,
    DEFAULT_ACCESS_TOKEN_TTL, DEFAULT_AUTH_CODE_TTL, DEFAULT_CHALLENGE_TTL, DEFAULT_INVITE_TTL,
    DEFAULT_NODE_ENROLLMENT_TTL, DEFAULT_REFRESH_TOKEN_TTL, DEFAULT_STEP_UP_TTL, DeviceSession,
    EnrolledNode, ExchangeAuthCodeRequest, GrantRequirement, IssuedDeviceTokens, IssuedInvite,
    IssuedNodeEnrollment, MAX_NODE_ENROLLMENT_TTL, NodeCommandRecord, OpenDecisionOutcome,
    PendingCommand, RATE_LIMIT_THRESHOLD, RegisteredPushTarget, ScheduleFire, SectionPatchOutcome,
    SessionSyncResult, SessionSyncTransition, SettleDecisionRequest, SettledDecisionForRsi, Store,
    StoredAndroidKey, StoredAuthChallenge, StoredWebauthnCredential, WakeClaim, compute_pkce_s256,
    hash_master_password, lineage_sections, verify_master_password_phc,
};
pub use triggers::{
    JsonFieldRule, JsonMatchCondition, Schedule, ScheduleDefinition, WebhookFilter, WebhookOutcome,
    WebhookTrigger, WebhookTriggerDefinition, schedule_fire_request_id, sign_hmac_sha256,
    verify_hmac_sha256,
};
