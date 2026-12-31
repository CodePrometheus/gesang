//! Built-in minimal OAuth2 PKCE (`S256`-only) authorization and token issuer.

use std::collections::BTreeMap;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use gesang_api::{ApiProblem, OAuthTokenResponse};
use gesang_core::{
    AuthorizePkceRequest, DEFAULT_ACCESS_TOKEN_TTL, DEFAULT_AUTH_CODE_TTL,
    DEFAULT_REFRESH_TOKEN_TTL, Error as CoreError, ExchangeAuthCodeRequest, Store,
};
use jiff::SignedDuration;
use reqwest::Url;
use serde::Deserialize;

/// Shared state for the built-in OAuth2 PKCE endpoints.
#[derive(Clone, Debug)]
pub struct OAuthIssuer {
    store: Store,
    client_id: String,
    redirect_uri: String,
    access_ttl: SignedDuration,
    refresh_ttl: SignedDuration,
    sse_hub: Option<gesang_host::SseHub>,
    hub_sse: Option<gesang_host::HubSseHub>,
}

impl OAuthIssuer {
    /// Creates an issuer backed by `platform.sqlite`.
    #[must_use]
    pub fn new(store: Store, client_id: String, redirect_uri: String) -> Self {
        Self {
            store,
            client_id,
            redirect_uri,
            access_ttl: DEFAULT_ACCESS_TOKEN_TTL,
            refresh_ttl: DEFAULT_REFRESH_TOKEN_TTL,
            sse_hub: None,
            hub_sse: None,
        }
    }

    /// Attaches SSE hubs so refresh-token replay immediately terminates active device streams.
    #[must_use]
    pub fn with_sse_hubs(
        mut self,
        sse_hub: gesang_host::SseHub,
        hub_sse: gesang_host::HubSseHub,
    ) -> Self {
        self.sse_hub = Some(sse_hub);
        self.hub_sse = Some(hub_sse);
        self
    }

    /// Overrides token lifetimes (primarily for tests and custom deployments).
    #[must_use]
    pub fn with_ttls(mut self, access_ttl: SignedDuration, refresh_ttl: SignedDuration) -> Self {
        self.access_ttl = access_ttl;
        self.refresh_ttl = refresh_ttl;
        self
    }

    /// Builds the `/oauth/authorize` and `/oauth/token` Axum router.
    pub fn router(self) -> Router {
        Router::new()
            .route("/oauth/authorize", get(authorize_get).post(authorize_post))
            .route("/oauth/token", post(token_post))
            .with_state(self)
    }
}

#[derive(Debug, Deserialize)]
struct AuthorizeQuery {
    response_type: Option<String>,
    client_id: Option<String>,
    redirect_uri: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    state: Option<String>,
    scope: Option<String>,
    invite_code: Option<String>,
    device_name: Option<String>,
}

async fn authorize_get(
    State(issuer): State<OAuthIssuer>,
    Query(params): Query<AuthorizeQuery>,
) -> Response {
    if let Err(err) = validate_authorize_params(&issuer, &params) {
        return *err;
    }
    if params
        .invite_code
        .as_deref()
        .is_some_and(|code| !code.trim().is_empty())
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "invite_code must be submitted via POST form body",
        );
    }
    let html = render_authorize_form(&params);
    (
        StatusCode::OK,
        [
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY")),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(
                    "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'",
                ),
            ),
            (
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            ),
        ],
        Html(html),
    )
        .into_response()
}

async fn authorize_post(State(issuer): State<OAuthIssuer>, body: Bytes) -> Response {
    let form = parse_form(&body);
    let params = AuthorizeQuery {
        response_type: form.get("response_type").cloned(),
        client_id: form.get("client_id").cloned(),
        redirect_uri: form.get("redirect_uri").cloned(),
        code_challenge: form.get("code_challenge").cloned(),
        code_challenge_method: form.get("code_challenge_method").cloned(),
        state: form.get("state").cloned(),
        scope: form.get("scope").cloned(),
        invite_code: form.get("invite_code").cloned(),
        device_name: form.get("device_name").cloned(),
    };
    if let Err(err) = validate_authorize_params(&issuer, &params) {
        return *err;
    }
    let Some(invite_code) = params
        .invite_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "invite_code is required",
        );
    };
    complete_authorize(&issuer, &params, invite_code).await
}

fn validate_authorize_params(
    issuer: &OAuthIssuer,
    params: &AuthorizeQuery,
) -> Result<(), Box<Response>> {
    if params.response_type.as_deref() != Some("code") {
        return Err(Box::new(oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_response_type",
            "response_type must be code",
        )));
    }
    if params.client_id.as_deref() != Some(issuer.client_id.as_str()) {
        return Err(Box::new(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client",
            "unknown client_id",
        )));
    }
    if params.redirect_uri.as_deref() != Some(issuer.redirect_uri.as_str()) {
        return Err(Box::new(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "redirect_uri does not match registered client",
        )));
    }
    if params.code_challenge_method.as_deref() != Some("S256") {
        return Err(Box::new(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "code_challenge_method must be S256",
        )));
    }
    if params
        .code_challenge
        .as_deref()
        .is_none_or(|c| c.trim().is_empty())
    {
        return Err(Box::new(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "code_challenge is required",
        )));
    }
    Ok(())
}

async fn complete_authorize(
    issuer: &OAuthIssuer,
    params: &AuthorizeQuery,
    invite_code: &str,
) -> Response {
    let requested_scopes = split_scopes(params.scope.as_deref());
    let req = AuthorizePkceRequest {
        invite_code: invite_code.to_owned(),
        client_id: params.client_id.clone().unwrap_or_default(),
        redirect_uri: params.redirect_uri.clone().unwrap_or_default(),
        code_challenge: params.code_challenge.clone().unwrap_or_default(),
        code_challenge_method: "S256".into(),
        requested_scopes,
        device_name: params
            .device_name
            .clone()
            .unwrap_or_else(|| "client-device".into()),
        ttl: DEFAULT_AUTH_CODE_TTL,
    };
    let (code, _) = match issuer.store.authorize_with_invite(&req).await {
        Ok(result) => result,
        Err(CoreError::Forbidden) => {
            return oauth_error(
                StatusCode::UNAUTHORIZED,
                "access_denied",
                "invite code is invalid, expired, or already used",
            );
        }
        Err(CoreError::InvalidCommand(_)) => {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "invalid authorization request",
            );
        }
        Err(_) => {
            return oauth_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "temporarily_unavailable",
                "authorization service unavailable",
            );
        }
    };
    let Ok(mut redirect) = Url::parse(&issuer.redirect_uri) else {
        return oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "invalid configured redirect_uri",
        );
    };
    {
        let mut pairs = redirect.query_pairs_mut();
        pairs.append_pair("code", code.as_str());
        if let Some(state) = params.state.as_deref() {
            pairs.append_pair("state", state);
        }
    }
    Redirect::to(redirect.as_str()).into_response()
}

async fn token_post(State(issuer): State<OAuthIssuer>, body: Bytes) -> Response {
    let form = parse_form(&body);
    let grant_type = form.get("grant_type").map(String::as_str);
    match grant_type {
        Some("authorization_code") => {
            let Some(code) = form.get("code").filter(|s| !s.is_empty()) else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "code is required",
                );
            };
            let Some(client_id) = form.get("client_id").filter(|s| !s.is_empty()) else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "client_id is required",
                );
            };
            let Some(redirect_uri) = form.get("redirect_uri").filter(|s| !s.is_empty()) else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "redirect_uri is required",
                );
            };
            let Some(code_verifier) = form.get("code_verifier").filter(|s| !s.is_empty()) else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "code_verifier is required",
                );
            };
            let req = ExchangeAuthCodeRequest {
                code: code.clone(),
                client_id: client_id.clone(),
                redirect_uri: redirect_uri.clone(),
                code_verifier: code_verifier.clone(),
                access_ttl: issuer.access_ttl,
                refresh_ttl: issuer.refresh_ttl,
            };
            match issuer.store.exchange_auth_code(&req).await {
                Ok(tokens) => token_response(tokens),
                Err(CoreError::Forbidden) => oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    "authorization code or PKCE verifier is invalid",
                ),
                Err(CoreError::InvalidCommand(_)) => oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "invalid token request parameters",
                ),
                Err(_) => oauth_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "temporarily_unavailable",
                    "token service unavailable",
                ),
            }
        }
        Some("refresh_token") => {
            let Some(refresh_token) = form.get("refresh_token").filter(|s| !s.is_empty()) else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "refresh_token is required",
                );
            };
            let requested_scopes = split_scopes(form.get("scope").map(String::as_str));
            match issuer
                .store
                .rotate_device_refresh_token(
                    refresh_token,
                    &requested_scopes,
                    issuer.access_ttl,
                    issuer.refresh_ttl,
                )
                .await
            {
                Ok(tokens) => token_response(tokens),
                Err(CoreError::RefreshTokenReplayed(device_id)) => {
                    if let Some(sse) = &issuer.sse_hub {
                        sse.disconnect_device(device_id);
                    }
                    if let Some(hub_sse) = &issuer.hub_sse {
                        hub_sse.disconnect_device(device_id);
                    }
                    oauth_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        "refresh token replay detected; device session revoked",
                    )
                }
                Err(CoreError::Forbidden) => oauth_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_grant",
                    "refresh token is invalid, expired, or revoked",
                ),
                Err(_) => oauth_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "temporarily_unavailable",
                    "token service unavailable",
                ),
            }
        }
        _ => oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "grant_type must be authorization_code or refresh_token",
        ),
    }
}

fn token_response(tokens: gesang_core::IssuedDeviceTokens) -> Response {
    let body = OAuthTokenResponse {
        access_token: tokens.access_token.as_str().to_owned(),
        token_type: "Bearer".into(),
        expires_in: tokens.expires_in_secs,
        refresh_token: tokens.refresh_token.as_str().to_owned(),
        scope: tokens.scopes.join(" "),
        device_id: tokens.device_id,
    };
    let mut response = (StatusCode::OK, Json(body)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn oauth_error(status: StatusCode, code: &'static str, message: &'static str) -> Response {
    let mut response = (
        status,
        Json(ApiProblem {
            code: code.into(),
            message: message.into(),
        }),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn parse_form(body: &[u8]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (k, v) in url_form_pairs(body) {
        map.insert(k, v);
    }
    map
}

fn url_form_pairs(body: &[u8]) -> Vec<(String, String)> {
    let Ok(raw) = std::str::from_utf8(body) else {
        return Vec::new();
    };
    raw.split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            Some((percent_decode_plus(k)?, percent_decode_plus(v)?))
        })
        .collect()
}

fn percent_decode_plus(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = from_hex(bytes[i + 1])?;
                let lo = from_hex(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b'%' => return None,
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn from_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn split_scopes(raw: Option<&str>) -> Vec<String> {
    raw.into_iter()
        .flat_map(|s| s.split_whitespace())
        .map(ToOwned::to_owned)
        .collect()
}

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_authorize_form(params: &AuthorizeQuery) -> String {
    let hidden = |name: &str, value: Option<&str>| {
        let escaped = escape_html(value.unwrap_or(""));
        format!(r#"<input type="hidden" name="{name}" value="{escaped}">"#)
    };
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>Authorize Device</title></head><body><h1>Authorize Device</h1><form method="post" action="/oauth/authorize">{}{}{}{}{}{}{}<label>Invite code <input name="invite_code" required autocomplete="one-time-code"></label><label>Device name <input name="device_name" value="{}"></label><button type="submit">Authorize</button></form></body></html>"#,
        hidden("response_type", params.response_type.as_deref()),
        hidden("client_id", params.client_id.as_deref()),
        hidden("redirect_uri", params.redirect_uri.as_deref()),
        hidden("code_challenge", params.code_challenge.as_deref()),
        hidden(
            "code_challenge_method",
            params.code_challenge_method.as_deref()
        ),
        hidden("state", params.state.as_deref()),
        hidden("scope", params.scope.as_deref()),
        escape_html(params.device_name.as_deref().unwrap_or("client-device")),
    )
}
