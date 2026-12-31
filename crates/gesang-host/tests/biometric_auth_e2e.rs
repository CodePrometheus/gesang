//! Integration tests for Argon2id master password, rate limiting, CSRF, Android ECDSA P-256
//! challenge-response verification, and high-risk `428 step_up_required` enforcement.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use gesang_core::{
    Activity, Admission, Error as CoreError, FencingCapability, InstanceIntent,
    InstanceObservation, InstancePlan, InstanceProvider, InstancePurpose, IsolationLevel, Kernel,
    Owner, PayloadKey, PreparationProgress, PreviousWriter, RequiredCapabilities, Runtime,
    RuntimeCapabilities, RuntimeClaim, RuntimePolicy, Store, VerifiedIdentity,
    hash_master_password,
};
use gesang_host::{
    AuthError, AuthenticatedCaller, CallerAuthenticator, EngineAdapter, EngineConnectionPolicy,
    EngineConnector, EngineEndpoint, GesangHost, STEP_UP_HEADER,
};
use jiff::{SignedDuration, Timestamp};
use p256::{
    ecdsa::{Signature, SigningKey, signature::Signer as _},
    pkcs8::EncodePublicKey as _,
};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

#[derive(Debug)]
struct StaticAuth {
    owner: Owner,
}

#[async_trait]
impl CallerAuthenticator for StaticAuth {
    async fn authenticate(&self, bearer_token: &str) -> Result<AuthenticatedCaller, AuthError> {
        if bearer_token == "owner-bio-test" {
            Ok(AuthenticatedCaller::owner(self.owner.clone()))
        } else {
            Err(AuthError::Unauthorized)
        }
    }
}

#[derive(Debug)]
struct UnusedConnector;

#[async_trait]
impl EngineConnector for UnusedConnector {
    async fn connect(&self, _runtime: &Runtime) -> gesang_core::Result<EngineEndpoint> {
        Err(CoreError::RuntimeNotReady)
    }
}

#[derive(Debug)]
struct UnusedProvider;

#[async_trait]
impl InstanceProvider for UnusedProvider {
    fn capabilities(&self) -> RuntimeCapabilities {
        RuntimeCapabilities {
            isolation: IsolationLevel::ProcessNamespace,
            survives_controller_restart: false,
            fencing: BTreeSet::from([FencingCapability::ProcessTermination]),
            supports_scale_to_zero: false,
        }
    }
    async fn plan(&self, _claim: &RuntimeClaim) -> gesang_core::Result<InstancePlan> {
        Ok(InstancePlan {
            purpose: InstancePurpose::Execution,
            provider: "unused".into(),
            schema_version: 1,
            definition: json!({}),
        })
    }
    async fn allocate(&self, intent: &InstanceIntent) -> gesang_core::Result<Admission> {
        Ok(Admission {
            runtime_id: intent.id,
            locator: "http://127.0.0.1:0".into(),
            engine_owner: "unused".into(),
            previous_writer: PreviousWriter::Absent,
        })
    }
    async fn activate(&self, _intent: &InstanceIntent) -> gesang_core::Result<PreparationProgress> {
        Ok(PreparationProgress::ExecutionAvailable)
    }
    async fn observe(&self, _runtime: &Runtime) -> gesang_core::Result<InstanceObservation> {
        Ok(InstanceObservation::Live(Activity::Unknown))
    }
    async fn retain_until(&self, _runtime: &Runtime, _until: Timestamp) -> gesang_core::Result<()> {
        Ok(())
    }
    async fn stop(&self, _runtime: &Runtime) -> gesang_core::Result<()> {
        Ok(())
    }
}

async fn setup_app() -> (Router, Store, Owner) {
    let dir = std::env::temp_dir().join(format!("gesang-bio-test-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open_sqlite(&dir.join("platform.sqlite"), PayloadKey::new([5u8; 32]))
        .await
        .unwrap();
    let owner = store
        .bind_owner(&VerifiedIdentity {
            issuer: "https://gesang.test".into(),
            subject: "bio-owner".into(),
        })
        .await
        .unwrap();
    let engine = Arc::new(
        EngineAdapter::new(
            store.clone(),
            Arc::new(UnusedConnector),
            EngineConnectionPolicy {
                operation_timeout: Duration::from_secs(5),
                idle_timeout: Duration::from_secs(30),
            },
        )
        .unwrap(),
    );
    let kernel = Arc::new(
        Kernel::new(
            store.clone(),
            Arc::new(UnusedProvider),
            engine.clone(),
            RuntimePolicy {
                lease: SignedDuration::from_secs(60),
                delivery_lease: SignedDuration::from_secs(10),
                retry_delay: SignedDuration::from_secs(1),
                recovery_interval: SignedDuration::from_secs(5),
                required_capabilities: RequiredCapabilities::default(),
            },
        )
        .unwrap(),
    );
    let host = GesangHost::builder(
        kernel,
        engine,
        Arc::new(StaticAuth {
            owner: owner.clone(),
        }),
    )
    .build()
    .unwrap();
    (host.router(), store, owner)
}

async fn json_body(resp: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn argon2id_password_login_rate_limit_cookie_and_android_p256_step_up_flow() {
    let (app, store, owner) = setup_app().await;

    // 1. Provision Argon2id master password.
    let hash = hash_master_password("correct-horse-battery").unwrap();
    store.set_master_password(owner.id, &hash).await.unwrap();

    // 2. 5 consecutive wrong passwords trigger exponential rate-limit lockout (429).
    for _ in 0..5 {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/auth/password")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"password":"wrong-password"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
    let locked = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/password")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"password":"correct-horse-battery"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);

    // Clear rate limit to verify success path + HttpOnly cookie.
    store.clear_auth_failures("owner_password").await.unwrap();
    let ok_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/password")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"password":"correct-horse-battery"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_login.status(), StatusCode::OK);
    let set_cookie = ok_login
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap();
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Lax"));
    let cookie_pair = set_cookie.split(';').next().unwrap().to_owned();

    // Pure cookie session (NO Authorization header!) works on GET /v1/nodes and same-origin POST.
    let cookie_nodes = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/v1/nodes")
                .header(header::COOKIE, &cookie_pair)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cookie_nodes.status(), StatusCode::OK);

    let cookie_enroll_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/nodes/enrollments")
                .header(header::COOKIE, &cookie_pair)
                .header(header::CONTENT_TYPE, "application/json")
                .header("sec-fetch-site", "same-origin")
                .body(Body::from(r#"{"name":"cookie-node","tags":[]}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cookie_enroll_ok.status(), StatusCode::CREATED);

    // Cross-site mutating request authenticated via cookie MUST be rejected with 403 CSRF.
    let cookie_csrf_blocked = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/nodes/enrollments")
                .header(header::COOKIE, &cookie_pair)
                .header(header::CONTENT_TYPE, "application/json")
                .header("sec-fetch-site", "cross-site")
                .body(Body::from(r#"{"name":"evil-node","tags":[]}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cookie_csrf_blocked.status(), StatusCode::FORBIDDEN);

    // Cross-site POST /v1/ideas authenticated via cookie MUST be blocked by global CSRF middleware.
    let ideas_csrf_blocked = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/ideas")
                .header(header::COOKIE, &cookie_pair)
                .header(header::CONTENT_TYPE, "application/json")
                .header("sec-fetch-site", "cross-site")
                .body(Body::from(r#"{"rawText":"csrf probe idea"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ideas_csrf_blocked.status(), StatusCode::FORBIDDEN);

    // 3. Register an Android ECDSA P-256 hardware key (SPKI DER).
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).unwrap();
    let signing_key = SigningKey::from_bytes(&seed.into()).unwrap();
    let spki_der = signing_key.verifying_key().to_public_key_der().unwrap();
    let spki_b64 = BASE64.encode(spki_der.as_bytes());

    let reg_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/android-keys/register")
                .header(header::AUTHORIZATION, "Bearer owner-bio-test")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "deviceName": "Test Phone",
                        "publicKeySpkiB64": spki_b64,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reg_resp.status(), StatusCode::CREATED);
    let key_id = json_body(reg_resp).await["keyId"]
        .as_str()
        .unwrap()
        .to_owned();

    // 4. High-risk DELETE /v1/auth/android-keys/{id} without step-up returns 428.
    let missing_step_up = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/v1/auth/android-keys/{key_id}"))
                .header(header::AUTHORIZATION, "Bearer owner-bio-test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_step_up.status(), StatusCode::PRECONDITION_REQUIRED);
    let missing_json = json_body(missing_step_up).await;
    assert_eq!(missing_json["code"], "step_up_required");
    assert_eq!(missing_json["actionScope"], "security_settings");

    // 5. Perform Android ECDSA P-256 reauth challenge-response bound to `security_settings`.
    let ch_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/android-keys/challenge")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "keyId": key_id,
                        "purpose": "reauth",
                        "actionScope": "security_settings",
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ch_resp.status(), StatusCode::OK);
    let ch_json = json_body(ch_resp).await;
    let challenge_id = ch_json["challengeId"].as_str().unwrap().to_owned();
    let challenge_bytes = BASE64
        .decode(ch_json["challengeB64"].as_str().unwrap())
        .unwrap();

    let mut message = Vec::new();
    message.extend_from_slice(&challenge_bytes);
    message.extend_from_slice(b"|reauth|security_settings");
    let sig: Signature = signing_key.sign(&message);
    let sig_b64 = BASE64.encode(sig.to_der().as_bytes());

    let verify_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/android-keys/verify")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "challengeId": challenge_id,
                        "keyId": key_id,
                        "purpose": "reauth",
                        "signatureDerB64": sig_b64,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(verify_resp.status(), StatusCode::OK);
    let receipt = json_body(verify_resp).await["stepUpReceipt"]
        .as_str()
        .unwrap()
        .to_owned();

    // 6. Wrong action scope fails with 403!
    let wrong_scope = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/v1/nodes/{}", Uuid::new_v4()))
                .header(header::AUTHORIZATION, "Bearer owner-bio-test")
                .header(STEP_UP_HEADER, &receipt)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wrong_scope.status(), StatusCode::FORBIDDEN);

    // 7. Correct scope succeeds (204) and consumes the receipt atomically!
    let delete_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/v1/auth/android-keys/{key_id}"))
                .header(header::AUTHORIZATION, "Bearer owner-bio-test")
                .header(STEP_UP_HEADER, &receipt)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(delete_ok.status(), StatusCode::NO_CONTENT);

    // 8. Replay of consumed receipt fails (even if re-registering another key)!
    let _ = store
        .register_android_key(owner.id, "Phone 2", &spki_b64)
        .await
        .unwrap();
    let replay = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri(format!("/v1/auth/android-keys/{key_id}"))
                .header(header::AUTHORIZATION, "Bearer owner-bio-test")
                .header(STEP_UP_HEADER, &receipt)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::FORBIDDEN);
}
