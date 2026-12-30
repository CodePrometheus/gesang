//! Low-friction bearer authentication for standalone and embedded hosts.

use std::{collections::BTreeSet, sync::Arc};

use async_trait::async_trait;
use axum::http::{HeaderMap, header};
use gesang_api::CapabilityScope;
use gesang_core::{ConfigurationAccess, Owner, PluginCatalog};
use gesang_plugins::{Authority, Graph, ResourceScope};
use gesang_services::{Authenticate, Caller, ServiceAccess};
use zeroize::Zeroizing;

use crate::routes::{ApiFailure, HostAccess};

/// Capability scopes authorized for an authenticated caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallerScopes {
    /// Permits all owner-level operations on agents owned by the caller.
    AllOwnerScopes,
    /// Permits read and observe operations only; rejects owner mutations.
    ReadOnly,
    /// Restricts the caller to an explicit set of capability-resource pairs.
    Scoped(BTreeSet<CapabilityScope>),
}

impl CallerScopes {
    /// Returns `true` when the caller holds the required capability scope.
    #[must_use]
    pub fn allows(&self, scope: &CapabilityScope) -> bool {
        match self {
            Self::AllOwnerScopes => true,
            Self::ReadOnly => false,
            Self::Scoped(scopes) => scopes.contains(scope),
        }
    }

    /// Returns `true` when the caller is permitted to perform owner-level write mutations.
    #[must_use]
    pub fn allows_owner_write(&self) -> bool {
        matches!(self, Self::AllOwnerScopes)
    }
}

/// Verified caller identity and authorized capability scopes.
#[derive(Clone, Debug)]
pub struct AuthenticatedCaller {
    /// Verified platform owner identity.
    pub owner: Owner,
    /// Optional device session identifier when authenticated via a device OAuth token.
    pub device_id: Option<uuid::Uuid>,
    /// Capability scopes authorized for this request.
    pub scopes: CallerScopes,
    /// Optional service-catalog caller used by transactional admission policies.
    pub service_caller: Option<Caller>,
}

impl AuthenticatedCaller {
    /// Creates an owner-scoped caller permitted to perform all owner operations.
    #[must_use]
    pub fn owner(owner: Owner) -> Self {
        Self {
            owner,
            device_id: None,
            scopes: CallerScopes::AllOwnerScopes,
            service_caller: None,
        }
    }

    /// Creates a read-only owner caller permitted to inspect state without mutating it.
    #[must_use]
    pub fn read_only(owner: Owner) -> Self {
        Self {
            owner,
            device_id: None,
            scopes: CallerScopes::ReadOnly,
            service_caller: None,
        }
    }

    /// Creates a caller restricted to an explicit set of capability scopes.
    #[must_use]
    pub fn scoped(owner: Owner, scopes: BTreeSet<CapabilityScope>) -> Self {
        Self {
            owner,
            device_id: None,
            scopes: CallerScopes::Scoped(scopes),
            service_caller: None,
        }
    }

    /// Attaches the authenticated OAuth device session identifier to this caller.
    #[must_use]
    pub fn with_device_id(mut self, device_id: uuid::Uuid) -> Self {
        self.device_id = Some(device_id);
        self
    }

    /// Converts a [`gesang_services::Caller`] into an [`AuthenticatedCaller`].
    ///
    /// # Errors
    /// Returns [`AuthError::Forbidden`] if the caller is not owner-scoped.
    pub fn from_service_caller(caller: Caller) -> Result<Self, AuthError> {
        let Some(ResourceScope::Owner { owner_id }) = caller.authority().owner_scope() else {
            return Err(AuthError::Forbidden);
        };
        let scopes = caller.authority().capabilities().clone();
        Ok(Self {
            owner: Owner { id: *owner_id },
            device_id: None,
            scopes: CallerScopes::Scoped(scopes),
            service_caller: Some(caller),
        })
    }
}

/// Authentication failure returned by a [`CallerAuthenticator`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AuthError {
    /// Missing, malformed, expired, or unknown bearer token.
    #[error("authentication is required")]
    Unauthorized,
    /// Valid credential that is not permitted to act as an owner.
    #[error("operation is not permitted")]
    Forbidden,
    /// Authentication backend is temporarily unavailable.
    #[error("authentication service is unavailable")]
    Unavailable,
}

impl From<AuthError> for ApiFailure {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::Unauthorized => Self::unauthorized(),
            AuthError::Forbidden => Self::forbidden(),
            AuthError::Unavailable => Self::unavailable(),
        }
    }
}

/// Verifies a raw bearer token for public HTTP and SSE endpoints.
#[async_trait]
pub trait CallerAuthenticator: std::fmt::Debug + Send + Sync {
    /// Authenticates the bearer token (without the `Bearer ` prefix).
    async fn authenticate(&self, bearer_token: &str) -> Result<AuthenticatedCaller, AuthError>;
}

/// Extracts and verifies either `Authorization: Bearer <token>` or the `HttpOnly` session cookie.
pub(crate) async fn authenticate_headers(
    authenticator: &dyn CallerAuthenticator,
    headers: &HeaderMap,
) -> Result<AuthenticatedCaller, ApiFailure> {
    if let Ok(token) = extract_bearer(headers) {
        return authenticator
            .authenticate(token)
            .await
            .map_err(ApiFailure::from);
    }
    if let Some(cookie_token) = crate::biometric_auth::extract_cookie_token(headers) {
        return authenticator
            .authenticate(&cookie_token)
            .await
            .map_err(ApiFailure::from);
    }
    Err(ApiFailure::unauthorized())
}

fn extract_bearer(headers: &HeaderMap) -> Result<&str, ApiFailure> {
    let mut credentials = headers.get_all(header::AUTHORIZATION).iter();
    let value = credentials.next().ok_or_else(ApiFailure::unauthorized)?;
    if credentials.next().is_some() {
        return Err(ApiFailure::unauthorized());
    }
    let (scheme, token) = value
        .to_str()
        .map_err(|_| ApiFailure::unauthorized())?
        .split_once(' ')
        .ok_or_else(ApiFailure::unauthorized)?;
    if !scheme.eq_ignore_ascii_case("Bearer") || token.is_empty() {
        return Err(ApiFailure::unauthorized());
    }
    Ok(token)
}

/// Adapts the plugin-catalog authenticator to [`CallerAuthenticator`].
#[derive(Clone, Debug)]
pub struct PluginAuthenticator {
    access: HostAccess,
}

impl PluginAuthenticator {
    /// Wraps an existing plugin-catalog authentication configuration.
    ///
    /// # Errors
    /// Returns an error if `host` is owner-scoped.
    pub fn new(
        catalog: PluginCatalog,
        graph: Graph,
        configuration: ConfigurationAccess,
        host: Authority,
    ) -> gesang_services::Result<Self> {
        Ok(Self {
            access: HostAccess::new(catalog, graph, configuration, host)?,
        })
    }
}

#[async_trait]
impl CallerAuthenticator for PluginAuthenticator {
    async fn authenticate(&self, bearer_token: &str) -> Result<AuthenticatedCaller, AuthError> {
        let mut headers = HeaderMap::new();
        let value = axum::http::HeaderValue::from_str(&format!("Bearer {bearer_token}"))
            .map_err(|_| AuthError::Unauthorized)?;
        headers.insert(header::AUTHORIZATION, value);
        let (_, caller) = self.access.owner(&headers).await.map_err(|_| {
            // HostAccess maps invalid tokens to Unauthorized and missing owner scope to Forbidden,
            // both collapsed safely at the trait boundary unless distinguished.
            AuthError::Unauthorized
        })?;
        AuthenticatedCaller::from_service_caller(caller)
    }
}

/// Direct [`ServiceAccess`] authenticator without plugin-catalog boilerplate.
#[derive(Clone, Debug)]
pub struct ServiceAccessAuthenticator {
    access: Arc<ServiceAccess>,
}

impl ServiceAccessAuthenticator {
    /// Creates an authenticator backed directly by [`ServiceAccess`].
    #[must_use]
    pub fn new(access: Arc<ServiceAccess>) -> Self {
        Self { access }
    }
}

#[async_trait]
impl CallerAuthenticator for ServiceAccessAuthenticator {
    async fn authenticate(&self, bearer_token: &str) -> Result<AuthenticatedCaller, AuthError> {
        let credential = Zeroizing::new(bearer_token.to_owned());
        let caller = Authenticate::authenticate(&*self.access, &credential)
            .await
            .map_err(|error| match error {
                gesang_services::Error::Unauthorized => AuthError::Unauthorized,
                gesang_services::Error::Forbidden => AuthError::Forbidden,
                _ => AuthError::Unavailable,
            })?;
        AuthenticatedCaller::from_service_caller(caller)
    }
}
