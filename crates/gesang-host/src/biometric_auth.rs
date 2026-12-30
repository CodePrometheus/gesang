//! Standalone Argon2id master password, HttpOnly session cookie, WebAuthn Passkeys,
//! Android hardware Keystore ECDSA P-256 biometrics, and high-risk step-up verification.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Path as AxumPath, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD},
};
use gesang_core::{
    DEFAULT_ACCESS_TOKEN_TTL, DEFAULT_CHALLENGE_TTL, DEFAULT_REFRESH_TOKEN_TTL,
    DEFAULT_STEP_UP_TTL, Error as CoreError, Owner, Store, hash_master_password,
};
use jiff::Timestamp;
use p256::{
    ecdsa::{Signature as P256Signature, VerifyingKey, signature::Verifier as _},
    pkcs8::DecodePublicKey as _,
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use webauthn_rs::prelude::{
    CreationChallengeResponse, DiscoverableAuthentication, Passkey, PasskeyAuthentication,
    PasskeyRegistration, PublicKeyCredential, RegisterPublicKeyCredential,
    RequestChallengeResponse, Webauthn, WebauthnBuilder,
};

use crate::{multi_host::MultiHostState, routes::ApiFailure};

/// Header carrying a single-use high-risk step-up verification receipt.
pub const STEP_UP_HEADER: &str = "x-gesang-step-up";

const SESSION_COOKIE_HTTPS: &str = "__Host-gesang_session";
const SESSION_COOKIE_DEV: &str = "gesang_session";
const STEP_UP_ACTIONS: &[&str] = &[
    "lineage_freeze",
    "memory_approve",
    "node_upgrade",
    "node_revoke",
    "security_settings",
];

pub(crate) fn router(state: MultiHostState) -> Router {
    Router::new()
        .route("/v1/auth/status", get(auth_status))
        .route("/v1/auth/password", post(login_with_password))
        .route("/v1/auth/logout", post(logout))
        .route("/v1/auth/change-password", post(change_password))
        .route("/v1/auth/passkeys", get(list_passkeys))
        .route("/v1/auth/passkeys/{id}", delete(delete_passkey))
        .route(
            "/v1/auth/passkeys/register/options",
            post(passkey_register_options),
        )
        .route(
            "/v1/auth/passkeys/register/verify",
            post(passkey_register_verify),
        )
        .route(
            "/v1/auth/passkeys/login/options",
            post(passkey_login_options),
        )
        .route("/v1/auth/passkeys/login/verify", post(passkey_login_verify))
        .route(
            "/v1/auth/passkeys/reauth/options",
            post(passkey_reauth_options),
        )
        .route(
            "/v1/auth/passkeys/reauth/verify",
            post(passkey_reauth_verify),
        )
        .route("/v1/auth/android-keys", get(list_android_keys))
        .route("/v1/auth/android-keys/register", post(register_android_key))
        .route("/v1/auth/android-keys/{id}", delete(delete_android_key))
        .route(
            "/v1/auth/android-keys/challenge",
            post(android_key_challenge),
        )
        .route("/v1/auth/android-keys/verify", post(android_key_verify))
        .with_state(state)
}

/// Builds a `Webauthn` relying-party verifier from `GESANG_PUBLIC_ORIGIN` or localhost default.
pub(crate) fn build_webauthn() -> Option<Arc<Webauthn>> {
    let origin_raw = std::env::var("GESANG_PUBLIC_ORIGIN")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://localhost:18787".to_owned());
    let origin = Url::parse(&origin_raw).ok()?;
    let rp_id = origin.host_str()?.to_owned();
    let webauthn = WebauthnBuilder::new(&rp_id, &origin)
        .ok()?
        .rp_name("Gesang")
        .build()
        .ok()?;
    Some(Arc::new(webauthn))
}

fn is_https_origin() -> bool {
    std::env::var("GESANG_PUBLIC_ORIGIN")
        .ok()
        .is_some_and(|s| s.trim().starts_with("https://"))
}

fn cookie_name() -> &'static str {
    if is_https_origin() {
        SESSION_COOKIE_HTTPS
    } else {
        SESSION_COOKIE_DEV
    }
}

/// Extracts a bearer token from either `Authorization: Bearer ...` or the HttpOnly session cookie.
pub(crate) fn extract_cookie_token(headers: &HeaderMap) -> Option<String> {
    let cookie_header = headers.get(header::COOKIE)?.to_str().ok()?;
    let target_https = format!("{SESSION_COOKIE_HTTPS}=");
    let target_dev = format!("{SESSION_COOKIE_DEV}=");
    for part in cookie_header.split(';') {
        let trimmed = part.trim();
        if let Some(val) = trimmed
            .strip_prefix(&target_https)
            .or_else(|| trimmed.strip_prefix(&target_dev))
            && !val.is_empty()
        {
            return Some(val.to_owned());
        }
    }
    None
}

/// Rejects cross-origin mutating requests authenticated purely via browser cookie.
pub(crate) fn check_csrf_for_cookie_request(headers: &HeaderMap) -> Result<(), ApiFailure> {
    if let Some(sec_fetch) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok())
        && sec_fetch == "cross-site"
    {
        return Err(ApiFailure::forbidden());
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let allowed = std::env::var("GESANG_PUBLIC_ORIGIN")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty());
        let origin_clean = origin.trim_end_matches('/');
        if let Some(expected) = allowed {
            if origin_clean != expected {
                return Err(ApiFailure::forbidden());
            }
        } else if !origin_clean.starts_with("http://127.0.0.1")
            && !origin_clean.starts_with("http://localhost")
            && !origin_clean.starts_with("https://")
        {
            return Err(ApiFailure::forbidden());
        }
    }
    Ok(())
}

fn build_session_cookie_header(token: &str) -> Option<HeaderValue> {
    let name = cookie_name();
    let secure = if is_https_origin() { "; Secure" } else { "" };
    let val = format!("{name}={token}; HttpOnly; SameSite=Lax; Path=/{secure}");
    HeaderValue::from_str(&val).ok()
}

fn build_clear_cookie_header() -> HeaderValue {
    let name = cookie_name();
    let secure = if is_https_origin() { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{name}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{secure}"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static("gesang_session=; Max-Age=0; Path=/"))
}

/// Enforces single-use step-up verification when the owner has >= 1 enrolled biometric key.
/// Returns HTTP `428 Precondition Required` with `{ code: "step_up_required", actionScope }`
/// when missing, or `403 Forbidden` when invalid/replayed/wrong scope.
pub(crate) async fn enforce_step_up(
    store: &Store,
    owner_id: Uuid,
    headers: &HeaderMap,
    action_scope: &str,
) -> Option<Response> {
    let (passkeys, android_keys) = store
        .biometric_credential_counts(owner_id)
        .await
        .unwrap_or((0, 0));
    if passkeys + android_keys == 0 {
        return None;
    }
    let receipt = headers
        .get(STEP_UP_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(receipt_id) = receipt else {
        return Some(
            (
                StatusCode::PRECONDITION_REQUIRED,
                Json(json!({
                    "code": "step_up_required",
                    "message": "Biometric verification required for this action.",
                    "actionScope": action_scope,
                })),
            )
                .into_response(),
        );
    };
    match store
        .consume_step_up_receipt(owner_id, receipt_id, action_scope)
        .await
    {
        Ok(true) => None,
        _ => Some(
            (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "code": "invalid_step_up",
                    "message": "Step-up verification receipt is invalid, expired, or already used.",
                })),
            )
                .into_response(),
        ),
    }
}

async fn authenticate_cookie_or_owner(
    state: &MultiHostState,
    headers: &HeaderMap,
    is_mutating: bool,
) -> Result<Owner, ApiFailure> {
    if let Ok(owner) = state.authenticate_owner(headers).await {
        return Ok(owner);
    }
    if let Some(cookie_token) = extract_cookie_token(headers) {
        if is_mutating {
            check_csrf_for_cookie_request(headers)?;
        }
        if let Ok(Some(session)) = state.store.authenticate_device_token(&cookie_token).await {
            return Ok(session.owner);
        }
    }
    Err(ApiFailure::unauthorized())
}

async fn issue_session_for_owner(
    store: &Store,
    owner: &Owner,
    device_name: &str,
) -> Result<String, ApiFailure> {
    let invite = store
        .issue_invite(
            owner,
            vec!["offline_access".to_owned()],
            jiff::SignedDuration::from_secs(60),
        )
        .await
        .map_err(ApiFailure::from)?;
    let verifier = format!("gesang-local-session-{}", Uuid::new_v4().simple());
    let challenge = gesang_core::compute_pkce_s256(&verifier);
    let (code, _) = store
        .authorize_with_invite(&gesang_core::AuthorizePkceRequest {
            invite_code: invite.code.to_string(),
            client_id: "gesang-web-session".to_owned(),
            redirect_uri: "http://localhost/callback".to_owned(),
            code_challenge: challenge,
            code_challenge_method: "S256".to_owned(),
            requested_scopes: vec!["offline_access".to_owned()],
            device_name: device_name.to_owned(),
            ttl: jiff::SignedDuration::from_secs(60),
        })
        .await
        .map_err(ApiFailure::from)?;
    let tokens = store
        .exchange_auth_code(&gesang_core::ExchangeAuthCodeRequest {
            code: code.to_string(),
            client_id: "gesang-web-session".to_owned(),
            redirect_uri: "http://localhost/callback".to_owned(),
            code_verifier: verifier,
            access_ttl: DEFAULT_ACCESS_TOKEN_TTL,
            refresh_ttl: DEFAULT_REFRESH_TOKEN_TTL,
        })
        .await
        .map_err(ApiFailure::from)?;
    Ok(tokens.access_token.to_string())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AuthStatusResponse {
    authenticated: bool,
    has_master_password: bool,
    passkey_count: usize,
    android_key_count: usize,
    step_up_required_actions: &'static [&'static str],
}

async fn auth_status(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Json<AuthStatusResponse> {
    let owner = authenticate_cookie_or_owner(&state, &headers, false)
        .await
        .ok();
    let authenticated = owner.is_some();
    let lookup_owner = match owner {
        Some(o) => Some(o),
        None => state.store.primary_owner().await.ok().flatten(),
    };
    let (has_master_password, passkey_count, android_key_count) = match lookup_owner {
        Some(o) => {
            let has_pw = state.store.has_master_password(o.id).await.unwrap_or(false);
            let (pk, ak) = state
                .store
                .biometric_credential_counts(o.id)
                .await
                .unwrap_or((0, 0));
            (has_pw, pk, ak)
        }
        None => (false, 0, 0),
    };
    Json(AuthStatusResponse {
        authenticated,
        has_master_password,
        passkey_count,
        android_key_count,
        step_up_required_actions: STEP_UP_ACTIONS,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PasswordLoginRequest {
    password: String,
    #[serde(default)]
    issue_bearer: bool,
    #[serde(default)]
    device_name: Option<String>,
}

async fn login_with_password(
    State(state): State<MultiHostState>,
    Json(req): Json<PasswordLoginRequest>,
) -> Response {
    let scope_key = "owner_password";
    if let Ok(Some(retry_secs)) = state.store.is_auth_rate_limited(scope_key).await {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "code": "rate_limited",
                "message": "Too many failed attempts. Please wait before trying again.",
                "retryAfterSecs": retry_secs,
            })),
        )
            .into_response();
    }
    let Some(owner) = state.store.primary_owner().await.ok().flatten() else {
        return ApiFailure::unauthorized().into_response();
    };
    let ok = state
        .store
        .verify_owner_password(owner.id, &req.password)
        .await
        .unwrap_or(false);
    if !ok {
        let _ = state.store.record_auth_failure(scope_key).await;
        return ApiFailure::unauthorized().into_response();
    }
    let _ = state.store.clear_auth_failures(scope_key).await;

    let label = req
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if req.issue_bearer {
            "native-device"
        } else {
            "web-browser"
        });
    let Ok(token) = issue_session_for_owner(&state.store, &owner, label).await else {
        return ApiFailure::unavailable().into_response();
    };
    if req.issue_bearer {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "accessToken": token,
                "ownerId": owner.id,
            })),
        )
            .into_response();
    }
    let mut resp = (
        StatusCode::OK,
        Json(json!({ "ok": true, "ownerId": owner.id })),
    )
        .into_response();
    if let Some(cookie) = build_session_cookie_header(&token) {
        resp.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    resp
}

async fn logout(State(state): State<MultiHostState>, headers: HeaderMap) -> Response {
    if let Some(cookie_token) = extract_cookie_token(&headers)
        && let Ok(Some(session)) = state.store.authenticate_device_token(&cookie_token).await
    {
        let _ = state
            .store
            .revoke_device(Some(&session.owner), session.device_id)
            .await;
    }
    let mut resp = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    resp.headers_mut()
        .insert(header::SET_COOKIE, build_clear_cookie_header());
    resp
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangePasswordRequest {
    #[serde(default)]
    current_password: Option<String>,
    new_password: String,
}

async fn change_password(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<ChangePasswordRequest>,
) -> Response {
    let owner = match authenticate_cookie_or_owner(&state, &headers, true).await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    let (pk, ak) = state
        .store
        .biometric_credential_counts(owner.id)
        .await
        .unwrap_or((0, 0));
    if pk + ak > 0 {
        if let Some(resp) =
            enforce_step_up(&state.store, owner.id, &headers, "security_settings").await
        {
            return resp;
        }
    } else if state
        .store
        .has_master_password(owner.id)
        .await
        .unwrap_or(false)
    {
        let cur = req.current_password.as_deref().unwrap_or_default();
        if !state
            .store
            .verify_owner_password(owner.id, cur)
            .await
            .unwrap_or(false)
        {
            return ApiFailure::unauthorized().into_response();
        }
    }
    let hash = match hash_master_password(&req.new_password) {
        Ok(h) => h,
        Err(_) => return ApiFailure::invalid().into_response(),
    };
    if state
        .store
        .set_master_password(owner.id, &hash)
        .await
        .is_err()
    {
        return ApiFailure::unavailable().into_response();
    }
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

// --- WebAuthn Passkeys ---

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PasskeySummary {
    credential_id: String,
    name: String,
    created_at: String,
    last_used_at: Option<String>,
}

async fn list_passkeys(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Json<Vec<PasskeySummary>>, ApiFailure> {
    let owner = authenticate_cookie_or_owner(&state, &headers, false).await?;
    let creds = state
        .store
        .list_webauthn_credentials(owner.id)
        .await
        .map_err(ApiFailure::from)?;
    Ok(Json(
        creds
            .into_iter()
            .map(|c| PasskeySummary {
                credential_id: c.credential_id,
                name: c.name,
                created_at: c.created_at.to_string(),
                last_used_at: c.last_used_at.map(|t| t.to_string()),
            })
            .collect(),
    ))
}

async fn delete_passkey(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let owner = match authenticate_cookie_or_owner(&state, &headers, true).await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    if let Some(resp) = enforce_step_up(&state.store, owner.id, &headers, "security_settings").await
    {
        return resp;
    }
    match state.store.delete_webauthn_credential(owner.id, &id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => ApiFailure::not_found().into_response(),
        Err(_) => ApiFailure::unavailable().into_response(),
    }
}

async fn passkey_register_options(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Response {
    let owner = match authenticate_cookie_or_owner(&state, &headers, true).await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    let Some(webauthn) = build_webauthn() else {
        return ApiFailure::unavailable().into_response();
    };
    let existing: Vec<_> = state
        .store
        .list_webauthn_credentials(owner.id)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|c| serde_json::from_str::<Passkey>(&c.passkey_json).ok())
        .map(|p| p.cred_id().clone())
        .collect();
    let exclude = if existing.is_empty() {
        None
    } else {
        Some(existing)
    };
    let (ccr, reg_state): (CreationChallengeResponse, PasskeyRegistration) =
        match webauthn.start_passkey_registration(owner.id, "owner", "Gesang Owner", exclude) {
            Ok(pair) => pair,
            Err(_) => return ApiFailure::unavailable().into_response(),
        };
    let Ok(state_json) = serde_json::to_string(&reg_state) else {
        return ApiFailure::unavailable().into_response();
    };
    let Ok(challenge_id) = state
        .store
        .create_auth_challenge(
            Some(owner.id),
            "webauthn_reg",
            None,
            &state_json,
            DEFAULT_CHALLENGE_TTL,
        )
        .await
    else {
        return ApiFailure::unavailable().into_response();
    };
    (
        StatusCode::OK,
        Json(json!({ "challengeId": challenge_id, "options": ccr })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PasskeyRegisterVerifyRequest {
    challenge_id: String,
    #[serde(default)]
    name: Option<String>,
    credential: RegisterPublicKeyCredential,
}

async fn passkey_register_verify(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<PasskeyRegisterVerifyRequest>,
) -> Response {
    let owner = match authenticate_cookie_or_owner(&state, &headers, true).await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    let Some(webauthn) = build_webauthn() else {
        return ApiFailure::unavailable().into_response();
    };
    let Ok(Some(stored)) = state
        .store
        .consume_auth_challenge(&req.challenge_id, "webauthn_reg")
        .await
    else {
        return ApiFailure::invalid().into_response();
    };
    if stored.owner_id != Some(owner.id) {
        return ApiFailure::forbidden().into_response();
    }
    let Ok(reg_state) = serde_json::from_str::<PasskeyRegistration>(&stored.state_json) else {
        return ApiFailure::invalid().into_response();
    };
    let Ok(passkey) = webauthn.finish_passkey_registration(&req.credential, &reg_state) else {
        return ApiFailure::invalid().into_response();
    };
    let cred_id_b64 = URL_SAFE_NO_PAD.encode(passkey.cred_id().as_slice());
    let Ok(passkey_json) = serde_json::to_string(&passkey) else {
        return ApiFailure::unavailable().into_response();
    };
    let name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Passkey");
    if state
        .store
        .save_webauthn_credential(owner.id, &cred_id_b64, name, &passkey_json, None, "[]")
        .await
        .is_err()
    {
        return ApiFailure::unavailable().into_response();
    }
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "credentialId": cred_id_b64, "name": name })),
    )
        .into_response()
}

async fn passkey_login_options(State(state): State<MultiHostState>) -> Response {
    let Some(webauthn) = build_webauthn() else {
        return ApiFailure::unavailable().into_response();
    };
    let (rcr, auth_state): (RequestChallengeResponse, DiscoverableAuthentication) =
        match webauthn.start_discoverable_authentication() {
            Ok(pair) => pair,
            Err(_) => return ApiFailure::unavailable().into_response(),
        };
    let Ok(state_json) = serde_json::to_string(&auth_state) else {
        return ApiFailure::unavailable().into_response();
    };
    let Ok(challenge_id) = state
        .store
        .create_auth_challenge(
            None,
            "webauthn_login",
            None,
            &state_json,
            DEFAULT_CHALLENGE_TTL,
        )
        .await
    else {
        return ApiFailure::unavailable().into_response();
    };
    (
        StatusCode::OK,
        Json(json!({ "challengeId": challenge_id, "options": rcr })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PasskeyVerifyRequest {
    challenge_id: String,
    credential: PublicKeyCredential,
}

async fn passkey_login_verify(
    State(state): State<MultiHostState>,
    Json(req): Json<PasskeyVerifyRequest>,
) -> Response {
    let Some(webauthn) = build_webauthn() else {
        return ApiFailure::unavailable().into_response();
    };
    let Ok(Some(stored)) = state
        .store
        .consume_auth_challenge(&req.challenge_id, "webauthn_login")
        .await
    else {
        return ApiFailure::invalid().into_response();
    };
    let cred_id_b64 = URL_SAFE_NO_PAD.encode(req.credential.raw_id.as_slice());
    let Some(cred_row) = state
        .store
        .get_webauthn_credential(&cred_id_b64)
        .await
        .ok()
        .flatten()
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(auth_state) = serde_json::from_str::<DiscoverableAuthentication>(&stored.state_json)
    else {
        return ApiFailure::invalid().into_response();
    };
    let Ok(mut passkey) = serde_json::from_str::<Passkey>(&cred_row.passkey_json) else {
        return ApiFailure::invalid().into_response();
    };
    #[allow(deprecated)]
    let Ok(auth_result) = webauthn.finish_discoverable_authentication(
        &req.credential,
        auth_state,
        &[passkey.clone().into()],
    ) else {
        return ApiFailure::unauthorized().into_response();
    };
    passkey.update_credential(&auth_result);
    if let Ok(updated_json) = serde_json::to_string(&passkey) {
        let _ = state
            .store
            .update_webauthn_credential_use(&cred_id_b64, &updated_json)
            .await;
    }
    let Some(owner) = state.store.primary_owner().await.ok().flatten() else {
        return ApiFailure::unauthorized().into_response();
    };
    if owner.id != cred_row.owner_id {
        return ApiFailure::forbidden().into_response();
    }
    let Ok(token) = issue_session_for_owner(&state.store, &owner, "web-passkey").await else {
        return ApiFailure::unavailable().into_response();
    };
    let mut resp = (
        StatusCode::OK,
        Json(json!({ "ok": true, "ownerId": owner.id })),
    )
        .into_response();
    if let Some(cookie) = build_session_cookie_header(&token) {
        resp.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    resp
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReauthOptionsRequest {
    action_scope: String,
}

async fn passkey_reauth_options(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<ReauthOptionsRequest>,
) -> Response {
    let owner = match authenticate_cookie_or_owner(&state, &headers, true).await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    let Some(webauthn) = build_webauthn() else {
        return ApiFailure::unavailable().into_response();
    };
    let passkeys: Vec<Passkey> = state
        .store
        .list_webauthn_credentials(owner.id)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|c| serde_json::from_str::<Passkey>(&c.passkey_json).ok())
        .collect();
    if passkeys.is_empty() {
        return ApiFailure::not_found().into_response();
    }
    let (rcr, auth_state): (RequestChallengeResponse, PasskeyAuthentication) =
        match webauthn.start_passkey_authentication(&passkeys) {
            Ok(pair) => pair,
            Err(_) => return ApiFailure::unavailable().into_response(),
        };
    let Ok(state_json) = serde_json::to_string(&auth_state) else {
        return ApiFailure::unavailable().into_response();
    };
    let Ok(challenge_id) = state
        .store
        .create_auth_challenge(
            Some(owner.id),
            "webauthn_reauth",
            Some(req.action_scope.trim()),
            &state_json,
            DEFAULT_CHALLENGE_TTL,
        )
        .await
    else {
        return ApiFailure::unavailable().into_response();
    };
    (
        StatusCode::OK,
        Json(json!({ "challengeId": challenge_id, "options": rcr })),
    )
        .into_response()
}

async fn passkey_reauth_verify(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<PasskeyVerifyRequest>,
) -> Response {
    let owner = match authenticate_cookie_or_owner(&state, &headers, true).await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    let Some(webauthn) = build_webauthn() else {
        return ApiFailure::unavailable().into_response();
    };
    let Ok(Some(stored)) = state
        .store
        .consume_auth_challenge(&req.challenge_id, "webauthn_reauth")
        .await
    else {
        return ApiFailure::invalid().into_response();
    };
    if stored.owner_id != Some(owner.id) {
        return ApiFailure::forbidden().into_response();
    }
    let Some(action_scope) = stored.action_scope.as_deref() else {
        return ApiFailure::invalid().into_response();
    };
    let Ok(auth_state) = serde_json::from_str::<PasskeyAuthentication>(&stored.state_json) else {
        return ApiFailure::invalid().into_response();
    };
    let Ok(auth_result) = webauthn.finish_passkey_authentication(&req.credential, &auth_state)
    else {
        return ApiFailure::unauthorized().into_response();
    };
    let cred_id_b64 = URL_SAFE_NO_PAD.encode(req.credential.raw_id.as_slice());
    if let Ok(Some(cred_row)) = state.store.get_webauthn_credential(&cred_id_b64).await
        && let Ok(mut passkey) = serde_json::from_str::<Passkey>(&cred_row.passkey_json)
    {
        passkey.update_credential(&auth_result);
        if let Ok(updated_json) = serde_json::to_string(&passkey) {
            let _ = state
                .store
                .update_webauthn_credential_use(&cred_id_b64, &updated_json)
                .await;
        }
    }
    let Ok((receipt_id, expires_at)) = state
        .store
        .issue_step_up_receipt(owner.id, action_scope, DEFAULT_STEP_UP_TTL)
        .await
    else {
        return ApiFailure::unavailable().into_response();
    };
    (
        StatusCode::OK,
        Json(json!({
            "stepUpReceipt": receipt_id,
            "actionScope": action_scope,
            "expiresAt": expires_at.to_string(),
        })),
    )
        .into_response()
}

// --- Android Hardware Keystore ECDSA P-256 ---

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterAndroidKeyRequest {
    device_name: String,
    public_key_spki_b64: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AndroidKeySummary {
    key_id: String,
    device_name: String,
    created_at: String,
    last_used_at: Option<String>,
}

async fn list_android_keys(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
) -> Result<Json<Vec<AndroidKeySummary>>, ApiFailure> {
    let owner = authenticate_cookie_or_owner(&state, &headers, false).await?;
    let keys = state
        .store
        .list_android_keys(owner.id)
        .await
        .map_err(ApiFailure::from)?;
    Ok(Json(
        keys.into_iter()
            .map(|k| AndroidKeySummary {
                key_id: k.key_id,
                device_name: k.device_name,
                created_at: k.created_at.to_string(),
                last_used_at: k.last_used_at.map(|t| t.to_string()),
            })
            .collect(),
    ))
}

async fn register_android_key(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    Json(req): Json<RegisterAndroidKeyRequest>,
) -> Response {
    let owner = match authenticate_cookie_or_owner(&state, &headers, true).await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    let Ok(spki_der) = BASE64.decode(req.public_key_spki_b64.trim()) else {
        return ApiFailure::invalid().into_response();
    };
    if VerifyingKey::from_public_key_der(&spki_der).is_err() {
        return ApiFailure::invalid().into_response();
    }
    match state
        .store
        .register_android_key(owner.id, &req.device_name, req.public_key_spki_b64.trim())
        .await
    {
        Ok(key) => (
            StatusCode::CREATED,
            Json(json!({ "keyId": key.key_id, "deviceName": key.device_name })),
        )
            .into_response(),
        Err(_) => ApiFailure::unavailable().into_response(),
    }
}

async fn delete_android_key(
    State(state): State<MultiHostState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let owner = match authenticate_cookie_or_owner(&state, &headers, true).await {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    if let Some(resp) = enforce_step_up(&state.store, owner.id, &headers, "security_settings").await
    {
        return resp;
    }
    match state.store.delete_android_key(owner.id, &id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => ApiFailure::not_found().into_response(),
        Err(_) => ApiFailure::unavailable().into_response(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AndroidChallengeRequest {
    key_id: String,
    purpose: String,
    #[serde(default)]
    action_scope: Option<String>,
}

async fn android_key_challenge(
    State(state): State<MultiHostState>,
    Json(req): Json<AndroidChallengeRequest>,
) -> Response {
    let db_purpose = match req.purpose.as_str() {
        "login" => "android_login",
        "reauth" => "android_reauth",
        _ => return ApiFailure::invalid().into_response(),
    };
    let Some(key) = state
        .store
        .get_android_key(&req.key_id)
        .await
        .ok()
        .flatten()
    else {
        return ApiFailure::not_found().into_response();
    };
    let mut challenge_bytes = [0u8; 32];
    if getrandom::fill(&mut challenge_bytes).is_err() {
        return ApiFailure::unavailable().into_response();
    }
    let challenge_b64 = BASE64.encode(challenge_bytes);
    let state_json = json!({ "keyId": key.key_id, "challengeB64": challenge_b64 }).to_string();
    let Ok(challenge_id) = state
        .store
        .create_auth_challenge(
            Some(key.owner_id),
            db_purpose,
            req.action_scope.as_deref(),
            &state_json,
            DEFAULT_CHALLENGE_TTL,
        )
        .await
    else {
        return ApiFailure::unavailable().into_response();
    };
    (
        StatusCode::OK,
        Json(json!({
            "challengeId": challenge_id,
            "challengeB64": challenge_b64,
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AndroidVerifyRequest {
    challenge_id: String,
    key_id: String,
    signature_der_b64: String,
    #[serde(default)]
    purpose: Option<String>,
}

async fn android_key_verify(
    State(state): State<MultiHostState>,
    Json(req): Json<AndroidVerifyRequest>,
) -> Response {
    let requested_purpose = req.purpose.as_deref().unwrap_or("login");
    let db_purpose = match requested_purpose {
        "login" => "android_login",
        "reauth" => "android_reauth",
        _ => return ApiFailure::invalid().into_response(),
    };
    let Ok(Some(stored)) = state
        .store
        .consume_auth_challenge(&req.challenge_id, db_purpose)
        .await
    else {
        return ApiFailure::invalid().into_response();
    };
    let Ok(state_val) = serde_json::from_str::<serde_json::Value>(&stored.state_json) else {
        return ApiFailure::invalid().into_response();
    };
    if state_val.get("keyId").and_then(|v| v.as_str()) != Some(req.key_id.as_str()) {
        return ApiFailure::forbidden().into_response();
    }
    let Some(challenge_b64) = state_val.get("challengeB64").and_then(|v| v.as_str()) else {
        return ApiFailure::invalid().into_response();
    };
    let Ok(challenge_bytes) = BASE64.decode(challenge_b64) else {
        return ApiFailure::invalid().into_response();
    };
    let Some(key) = state
        .store
        .get_android_key(&req.key_id)
        .await
        .ok()
        .flatten()
    else {
        return ApiFailure::not_found().into_response();
    };
    let Ok(spki_der) = BASE64.decode(key.public_key_spki_b64.trim()) else {
        return ApiFailure::invalid().into_response();
    };
    let Ok(verifying_key) = VerifyingKey::from_public_key_der(&spki_der) else {
        return ApiFailure::invalid().into_response();
    };
    let Ok(sig_der) = BASE64.decode(req.signature_der_b64.trim()) else {
        return ApiFailure::invalid().into_response();
    };
    let Ok(signature) = P256Signature::from_der(&sig_der) else {
        return ApiFailure::unauthorized().into_response();
    };
    let scope_str = stored.action_scope.as_deref().unwrap_or("");
    let mut message =
        Vec::with_capacity(challenge_bytes.len() + 2 + requested_purpose.len() + scope_str.len());
    message.extend_from_slice(&challenge_bytes);
    message.push(b'|');
    message.extend_from_slice(requested_purpose.as_bytes());
    message.push(b'|');
    message.extend_from_slice(scope_str.as_bytes());

    if verifying_key.verify(&message, &signature).is_err() {
        return ApiFailure::unauthorized().into_response();
    }
    let _ = state.store.touch_android_key(&key.key_id).await;

    if db_purpose == "android_reauth" {
        let Ok((receipt_id, expires_at)) = state
            .store
            .issue_step_up_receipt(key.owner_id, scope_str, DEFAULT_STEP_UP_TTL)
            .await
        else {
            return ApiFailure::unavailable().into_response();
        };
        return (
            StatusCode::OK,
            Json(json!({
                "stepUpReceipt": receipt_id,
                "actionScope": scope_str,
                "expiresAt": expires_at.to_string(),
            })),
        )
            .into_response();
    }

    let Some(owner) = state.store.primary_owner().await.ok().flatten() else {
        return ApiFailure::unauthorized().into_response();
    };
    let Ok(token) = issue_session_for_owner(&state.store, &owner, &key.device_name).await else {
        return ApiFailure::unavailable().into_response();
    };
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "accessToken": token, "ownerId": owner.id })),
    )
        .into_response()
}

/// Ensures `GESANG_INITIAL_PASSWORD_FILE` seeds an Argon2id password if none is set yet.
pub fn seed_initial_password_if_empty(
    store: &Store,
    owner_id: Uuid,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), CoreError>> + Send + '_>> {
    Box::pin(async move {
        let Ok(path) = std::env::var("GESANG_INITIAL_PASSWORD_FILE") else {
            return Ok(());
        };
        let path = path.trim();
        if path.is_empty() || store.has_master_password(owner_id).await? {
            return Ok(());
        }
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Ok(());
        };
        let pw = raw.trim();
        if pw.len() < 8 {
            return Ok(());
        }
        let hash = hash_master_password(pw)?;
        store.set_master_password(owner_id, &hash).await?;
        let _ = Timestamp::now();
        Ok(())
    })
}
