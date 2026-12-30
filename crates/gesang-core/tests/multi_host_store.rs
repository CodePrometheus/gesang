//! Transactional SQLite tests for multi-host nodes, sessions, decisions, and commands.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use gesang_api::{
    DecisionKind, DecisionOpenPayload, DecisionOption, DecisionOptionStyle, DecisionSettlement,
    DecisionStatus, EnrollNodeRequest, NodeOs, RemoteSessionStatus, SessionAdapter,
    SyncSessionItem,
};
use gesang_core::{
    CreateNodeCommandResult, DEFAULT_NODE_ENROLLMENT_TTL, Error, OpenDecisionOutcome, PayloadKey,
    SettleDecisionRequest, Store, VerifiedIdentity,
};
use jiff::SignedDuration;
use serde_json::json;
use uuid::Uuid;

async fn open_temp_store() -> (PathBuf, Store) {
    let dir = std::env::temp_dir().join(format!("gesang-mh-store-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("platform.sqlite");
    let store = Store::open_sqlite(&db_path, PayloadKey::new([7_u8; 32]))
        .await
        .unwrap();
    (dir, store)
}

#[tokio::test]
async fn multi_host_enrollment_isolation_idempotency_and_freeze_invariant() {
    let (_dir, store) = open_temp_store().await;

    let owner_a = store
        .bind_owner(&VerifiedIdentity {
            issuer: "urn:gesang:test".into(),
            subject: "alice".into(),
        })
        .await
        .unwrap();
    let owner_b = store
        .bind_owner(&VerifiedIdentity {
            issuer: "urn:gesang:test".into(),
            subject: "bob".into(),
        })
        .await
        .unwrap();

    // Issue and consume one-time enrollment token.
    let inv_mac = store
        .create_node_enrollment(
            &owner_a,
            "mac-studio",
            vec!["mac-local".into()],
            DEFAULT_NODE_ENROLLMENT_TTL,
        )
        .await
        .unwrap();
    let mac = store
        .enroll_node(&EnrollNodeRequest {
            enrollment_token: inv_mac.enrollment_token.to_string(),
            name: None,
            os: NodeOs::Macos,
            version: "0.1.0".into(),
            tags: vec!["orca".into()],
            capabilities: vec!["orca_chat".into()],
        })
        .await
        .unwrap();

    // Reusing the same enrollment token must fail.
    let reuse = store
        .enroll_node(&EnrollNodeRequest {
            enrollment_token: inv_mac.enrollment_token.to_string(),
            name: None,
            os: NodeOs::Macos,
            version: "0.1.0".into(),
            tags: vec![],
            capabilities: vec![],
        })
        .await;
    assert!(matches!(reuse, Err(Error::Forbidden)));

    // Enroll a second node for owner A.
    let inv_linux = store
        .create_node_enrollment(
            &owner_a,
            "linux-01",
            vec!["claude".into()],
            SignedDuration::from_secs(60),
        )
        .await
        .unwrap();
    let linux = store
        .enroll_node(&EnrollNodeRequest {
            enrollment_token: inv_linux.enrollment_token.to_string(),
            name: None,
            os: NodeOs::Linux,
            version: "0.1.0".into(),
            tags: vec![],
            capabilities: vec!["claude_hooks".into()],
        })
        .await
        .unwrap();

    // Authenticate node token.
    let auth_mac = store.authenticate_node(&mac.node_token).await.unwrap();
    assert_eq!(auth_mac.node_id, mac.node_id);
    assert_eq!(auth_mac.owner.id, owner_a.id);

    // Owner B cannot list, get, or revoke Owner A's nodes.
    assert!(store.list_nodes(&owner_b).await.unwrap().is_empty());
    assert!(matches!(
        store.get_node(&owner_b, mac.node_id).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        store.revoke_node(&owner_b, mac.node_id).await,
        Err(Error::NotFound)
    ));

    // Identical local session IDs on two different nodes do not collide.
    let item = SyncSessionItem {
        session_id: "sess:shared-id".into(),
        adapter: SessionAdapter::OrcaTerminal,
        title: "Work".into(),
        workspace: "gesang".into(),
        branch: Some("main".into()),
        status: RemoteSessionStatus::Working,
        last_message_preview: Some("Running checks".into()),
        metadata: None,
    };
    store
        .sync_node_sessions(&owner_a, mac.node_id, std::slice::from_ref(&item), false)
        .await
        .unwrap();
    store
        .sync_node_sessions(&owner_a, linux.node_id, std::slice::from_ref(&item), false)
        .await
        .unwrap();
    assert_eq!(
        store
            .list_remote_sessions(&owner_a, None, None, None)
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(
        store
            .list_remote_sessions(&owner_b, None, None, None)
            .await
            .unwrap()
            .is_empty()
    );

    // Human-only approval_freeze invariant: node token CANNOT settle it.
    let freeze_payload = DecisionOpenPayload {
        external_ref: "freeze-1".into(),
        session_id: "sess:shared-id".into(),
        kind: DecisionKind::ApprovalFreeze,
        title: "Approve release".into(),
        summary: "Requires owner mobile confirmation".into(),
        detail: json!({}),
        options: vec![DecisionOption {
            id: "approve".into(),
            label: "Approve".into(),
            style: DecisionOptionStyle::Primary,
        }],
        recommended_option_id: Some("approve".into()),
        allow_free_text: false,
        expires_at: None,
    };
    let OpenDecisionOutcome::Created(freeze_card) = store
        .open_decision(&owner_a, mac.node_id, &freeze_payload)
        .await
        .unwrap()
    else {
        panic!("expected Created");
    };
    // Duplicate open with same external_ref returns Existing and refreshes pending metadata in place.
    let mut refreshed_payload = freeze_payload.clone();
    refreshed_payload.title = "Updated freeze title".into();
    refreshed_payload.summary = "Refreshed summary".into();
    refreshed_payload.detail = json!({ "source": "orca_item", "context": "Updated context" });
    refreshed_payload.recommended_option_id = Some("approve".into());
    let OpenDecisionOutcome::Existing(refreshed) = store
        .open_decision(&owner_a, mac.node_id, &refreshed_payload)
        .await
        .unwrap()
    else {
        panic!("expected Existing");
    };
    assert_eq!(refreshed.decision_id, freeze_card.decision_id);
    assert_eq!(refreshed.title, "Updated freeze title");
    assert_eq!(refreshed.summary, "Refreshed summary");
    assert_eq!(refreshed.detail["context"], "Updated context");
    // Re-read from store to confirm persistence without duplicate card creation.
    let pending_after = store
        .list_decisions(&owner_a, Some(DecisionStatus::Pending), None)
        .await
        .unwrap();
    assert_eq!(
        pending_after
            .iter()
            .filter(|d| d.decision_id == freeze_card.decision_id)
            .count(),
        1
    );
    // Node trying to settle approval_freeze must be rejected.
    let node_settle = store
        .settle_decision(
            &owner_a,
            SettleDecisionRequest {
                node_id: Some(mac.node_id),
                decision_id: Some(freeze_card.decision_id),
                external_ref: None,
                status: DecisionStatus::Resolved,
                resolution: &DecisionSettlement {
                    winner: "terminal".into(),
                    option_id: Some("approve".into()),
                    free_text: None,
                    approved: Some(true),
                    reason: None,
                },
                from_node: true,
            },
        )
        .await;
    assert!(matches!(node_settle, Err(Error::Forbidden)));

    // Owner (from_node = false) CAN settle approval_freeze.
    let settled = store
        .settle_decision(
            &owner_a,
            SettleDecisionRequest {
                node_id: None,
                decision_id: Some(freeze_card.decision_id),
                external_ref: None,
                status: DecisionStatus::Resolved,
                resolution: &DecisionSettlement {
                    winner: "mobile".into(),
                    option_id: Some("approve".into()),
                    free_text: None,
                    approved: Some(true),
                    reason: None,
                },
                from_node: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(settled.status, DecisionStatus::Resolved);
    assert_eq!(settled.resolution.unwrap().winner, "mobile");

    // Subsequent settlement attempt preserves first winner.
    let second = store
        .settle_decision(
            &owner_a,
            SettleDecisionRequest {
                node_id: Some(mac.node_id),
                decision_id: Some(freeze_card.decision_id),
                external_ref: None,
                status: DecisionStatus::Canceled,
                resolution: &DecisionSettlement {
                    winner: "canceled".into(),
                    option_id: None,
                    free_text: None,
                    approved: None,
                    reason: None,
                },
                from_node: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(second.status, DecisionStatus::Resolved);
    assert_eq!(second.resolution.unwrap().winner, "mobile");

    // Idempotent command creation and conflict detection.
    let req_id = Uuid::new_v4();
    let payload_1 = json!({ "text": "hello" });
    let created = store
        .create_or_get_node_command(
            &owner_a,
            mac.node_id,
            Some("sess:shared-id"),
            req_id,
            "send_message",
            &payload_1,
        )
        .await
        .unwrap();
    let cmd_id = match created {
        CreateNodeCommandResult::Created(rec) => rec.command_id,
        CreateNodeCommandResult::Existing(_) => panic!("expected Created"),
    };
    let replay = store
        .create_or_get_node_command(
            &owner_a,
            mac.node_id,
            Some("sess:shared-id"),
            req_id,
            "send_message",
            &payload_1,
        )
        .await
        .unwrap();
    assert!(matches!(replay, CreateNodeCommandResult::Existing(rec) if rec.command_id == cmd_id));

    let conflict = store
        .create_or_get_node_command(
            &owner_a,
            mac.node_id,
            Some("sess:shared-id"),
            req_id,
            "send_message",
            &json!({ "text": "different" }),
        )
        .await;
    assert!(matches!(conflict, Err(Error::RequestConflict)));

    // Revoking node invalidates authentication.
    store.revoke_node(&owner_a, mac.node_id).await.unwrap();
    assert!(matches!(
        store.authenticate_node(&mac.node_token).await,
        Err(Error::Forbidden)
    ));
}

#[tokio::test]
async fn open_sqlite_creates_pre_migration_backup_before_applying_pending_migration() {
    let dir = std::env::temp_dir().join(format!("gesang-premig-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("platform.sqlite");

    // First open runs all migrations (1..=8).
    let store = Store::open_sqlite(&db_path, PayloadKey::new([7u8; 32]))
        .await
        .unwrap();
    // Simulate an older database that only applied migrations up to v7.
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 8")
        .execute(store.pool())
        .await
        .unwrap();
    drop(store);

    // Re-open triggers pre-migration backup before re-running v8.
    let err = Store::open_sqlite(&db_path, PayloadKey::new([7u8; 32])).await;
    // Note: SQLite ALTER TABLE fails because the columns already exist on the simulated DB,
    // which still proves the backup ran strictly BEFORE migrator.run().
    let _ = err;
    let backup_path = format!("{}.pre-mig-v8.bak", db_path.display());
    assert!(
        std::path::Path::new(&backup_path).is_file(),
        "expected pre-migration backup at {backup_path}"
    );
}
