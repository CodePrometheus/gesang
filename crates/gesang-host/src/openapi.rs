//! Authoritative OpenAPI 3.1.0 specification generated from Rust contract schemas.

use std::collections::BTreeMap;

use gesang_api::{
    AgentEvent, ApiProblem, CommandReceipt, CommandSubmission, ConversationState, CorrectionKind,
    DevicePushRegistration, DeviceSummary, GoalArtifactsResponse, GoalCommand, GoalPage,
    GoalSnapshot, Grant, GrantSelection, HeldChange, LoopChange, LoopSettings, LoopSettingsPatch,
    LoopStanding, ModelChoices, ModelSettingsSnapshot, ModelSettingsUpdate, PublishedArtifact,
    PushRegistration, RsiCorrectionAnswerRequest, RsiDecisionRequest, RsiEvolveResult, RsiSummary,
    RsiUndoRequest, Schedule, ScheduleDefinition, ServerConfiguration, SessionSnapshot,
    TranscriptPage, WebhookIngestResponse, WebhookTrigger, WebhookTriggerDefinition,
};
use schemars::{JsonSchema, SchemaGenerator};
use serde_json::{Map, Value, json};

/// Builds the complete OpenAPI 3.1.0 JSON document from the compiled Rust contracts.
#[must_use]
pub fn document() -> Value {
    let mut generator = SchemaGenerator::default();
    let mut schemas = BTreeMap::new();

    register::<ServerConfiguration>(&mut generator, &mut schemas, "ServerConfiguration");
    register::<SessionSnapshot>(&mut generator, &mut schemas, "SessionSnapshot");
    register::<GrantSelection>(&mut generator, &mut schemas, "GrantSelection");
    register::<Grant>(&mut generator, &mut schemas, "Grant");
    register::<CommandSubmission<GoalCommand>>(&mut generator, &mut schemas, "CommandSubmission");
    register::<CommandReceipt>(&mut generator, &mut schemas, "CommandReceipt");
    register::<GoalPage>(&mut generator, &mut schemas, "GoalPage");
    register::<GoalSnapshot>(&mut generator, &mut schemas, "GoalSnapshot");
    register::<ConversationState>(&mut generator, &mut schemas, "ConversationState");
    register::<GoalArtifactsResponse<PublishedArtifact>>(
        &mut generator,
        &mut schemas,
        "GoalArtifactsResponse",
    );
    register::<AgentEvent>(&mut generator, &mut schemas, "AgentEvent");
    register::<ModelChoices>(&mut generator, &mut schemas, "ModelChoices");
    register::<ModelSettingsSnapshot>(&mut generator, &mut schemas, "ModelSettingsSnapshot");
    register::<ModelSettingsUpdate>(&mut generator, &mut schemas, "ModelSettingsUpdate");
    register::<LoopStanding>(&mut generator, &mut schemas, "LoopStanding");
    register::<Vec<LoopChange>>(&mut generator, &mut schemas, "LoopChangeList");
    register::<Vec<HeldChange>>(&mut generator, &mut schemas, "HeldChangeList");
    register::<Vec<CorrectionKind>>(&mut generator, &mut schemas, "CorrectionKindList");
    register::<RsiUndoRequest>(&mut generator, &mut schemas, "RsiUndoRequest");
    register::<RsiDecisionRequest>(&mut generator, &mut schemas, "RsiDecisionRequest");
    register::<RsiCorrectionAnswerRequest>(
        &mut generator,
        &mut schemas,
        "RsiCorrectionAnswerRequest",
    );
    register::<LoopSettingsPatch>(&mut generator, &mut schemas, "LoopSettingsPatch");
    register::<LoopSettings>(&mut generator, &mut schemas, "LoopSettings");
    register::<RsiSummary>(&mut generator, &mut schemas, "RsiSummary");
    register::<RsiEvolveResult>(&mut generator, &mut schemas, "RsiEvolveResult");
    register::<TranscriptPage>(&mut generator, &mut schemas, "TranscriptPage");
    register::<Vec<DeviceSummary>>(&mut generator, &mut schemas, "DeviceSummaryList");
    register::<PushRegistration>(&mut generator, &mut schemas, "PushRegistration");
    register::<DevicePushRegistration>(&mut generator, &mut schemas, "DevicePushRegistration");
    register::<Schedule>(&mut generator, &mut schemas, "Schedule");
    register::<Vec<Schedule>>(&mut generator, &mut schemas, "ScheduleList");
    register::<ScheduleDefinition>(&mut generator, &mut schemas, "ScheduleDefinition");
    register::<WebhookTrigger>(&mut generator, &mut schemas, "WebhookTrigger");
    register::<Vec<WebhookTrigger>>(&mut generator, &mut schemas, "WebhookTriggerList");
    register::<WebhookTriggerDefinition>(&mut generator, &mut schemas, "WebhookTriggerDefinition");
    register::<WebhookIngestResponse>(&mut generator, &mut schemas, "WebhookIngestResponse");
    register::<ApiProblem>(&mut generator, &mut schemas, "ApiProblem");

    for (name, def) in generator.definitions() {
        let mut value = def.clone();
        rewrite_refs(&mut value);
        schemas.entry(name.clone()).or_insert(value);
    }

    let mut doc = json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Gesang Platform API",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "Public HTTP and Server-Sent Events gateway for personal cloud agents."
        },
        "paths": {
            "/.well-known/gesang-configuration": {
                "get": {
                    "operationId": "getServerConfiguration",
                    "summary": "Public native authorization and server discovery metadata",
                    "responses": {
                        "200": json_response("Server configuration", "ServerConfiguration"),
                        "404": problem_response("Discovery metadata is not configured")
                    }
                }
            },
            "/v1/openapi.json": {
                "get": {
                    "operationId": "getOpenApiDocument",
                    "summary": "Authoritative OpenAPI 3.1 specification",
                    "responses": {
                        "200": {
                            "description": "OpenAPI 3.1 JSON document",
                            "content": { "application/json": { "schema": { "type": "object" } } }
                        }
                    }
                }
            },
            "/v1/self": {
                "get": {
                    "operationId": "getSession",
                    "summary": "Authenticated owner agent and current task grant",
                    "security": [{ "bearerAuth": [] }],
                    "responses": merge_responses(
                        "200",
                        json_response("Current owner session snapshot", "SessionSnapshot")
                    )
                }
            },
            "/v1/agents/{agent_id}/grant": {
                "put": {
                    "operationId": "selectGrant",
                    "summary": "Atomically replace and select the agent's task permission grant",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id")],
                    "requestBody": json_request("GrantSelection"),
                    "responses": merge_responses(
                        "200",
                        json_response("Active grant", "Grant")
                    )
                }
            },
            "/v1/agents/{agent_id}/grant/{grant_id}": {
                "delete": {
                    "operationId": "revokeGrant",
                    "summary": "Idempotently revoke a task grant",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id"), uuid_path("grant_id")],
                    "responses": merge_responses("204", json!({ "description": "Grant revoked" }))
                }
            },
            "/v1/agents/{agent_id}/commands": {
                "post": {
                    "operationId": "submitCommand",
                    "summary": "Submit an idempotent command to the durable outbox",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id")],
                    "requestBody": json_request("CommandSubmission"),
                    "responses": {
                        "200": json_response("Previously settled receipt", "CommandReceipt"),
                        "202": json_response("Command accepted for durable delivery", "CommandReceipt"),
                        "400": problem_response("Invalid command request"),
                        "401": problem_response("Authentication required"),
                        "403": problem_response("Permission denied"),
                        "409": problem_response("Conflicting request identifier payload"),
                        "503": problem_response("Service unavailable")
                    }
                }
            },
            "/v1/requests/{request_id}": {
                "get": {
                    "operationId": "getCommandReceipt",
                    "summary": "Query the original command delivery receipt",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("request_id")],
                    "responses": merge_responses(
                        "200",
                        json_response("Command delivery receipt", "CommandReceipt")
                    )
                }
            },
            "/v1/agents/{agent_id}/goals": {
                "get": {
                    "operationId": "listGoals",
                    "summary": "List one page of execution-owned goals",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [
                        uuid_path("agent_id"),
                        { "name": "limit", "in": "query", "required": true, "schema": { "type": "integer", "minimum": 1 } },
                        { "name": "cursor", "in": "query", "required": false, "schema": { "type": "string" } }
                    ],
                    "responses": merge_responses("200", json_response("Goal page", "GoalPage"))
                }
            },
            "/v1/agents/{agent_id}/goals/{goal_id}": {
                "get": {
                    "operationId": "getGoal",
                    "summary": "Read an execution-owned goal snapshot",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id"), string_path("goal_id")],
                    "responses": merge_responses("200", json_response("Goal snapshot", "GoalSnapshot"))
                }
            },
            "/v1/agents/{agent_id}/goals/{goal_id}/conversation": {
                "get": {
                    "operationId": "getGoalConversation",
                    "summary": "Read the bounded conversation window for a goal",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id"), string_path("goal_id")],
                    "responses": merge_responses(
                        "200",
                        json_response("Conversation state", "ConversationState")
                    )
                }
            },
            "/v1/agents/{agent_id}/goals/{goal_id}/artifacts": {
                "get": {
                    "operationId": "listGoalArtifacts",
                    "summary": "List published artifacts for a goal",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id"), string_path("goal_id")],
                    "responses": merge_responses(
                        "200",
                        json_response("Published artifacts", "GoalArtifactsResponse")
                    )
                }
            },
            "/v1/agents/{agent_id}/goals/{goal_id}/artifacts/{artifact_id}": {
                "get": {
                    "operationId": "downloadGoalArtifact",
                    "summary": "Download verified artifact bytes with SHA-256 content digest",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [
                        uuid_path("agent_id"),
                        string_path("goal_id"),
                        uuid_path("artifact_id")
                    ],
                    "responses": {
                        "200": {
                            "description": "Verified artifact bytes",
                            "content": { "application/octet-stream": { "schema": { "type": "string", "format": "binary" } } }
                        },
                        "401": problem_response("Authentication required"),
                        "403": problem_response("Permission denied"),
                        "404": problem_response("Artifact not found"),
                        "413": problem_response("Artifact exceeds host limit"),
                        "503": problem_response("Service unavailable")
                    }
                }
            },
            "/v1/agents/{agent_id}/events": {
                "get": {
                    "operationId": "streamAgentEvents",
                    "summary": "Server-Sent Events stream with Last-Event-ID cursor replay",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [
                        uuid_path("agent_id"),
                        { "name": "Last-Event-ID", "in": "header", "required": false, "schema": { "type": "string" } },
                        { "name": "goalId", "in": "query", "required": false, "schema": { "type": "string" } },
                        { "name": "conversationId", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 0 } }
                    ],
                    "responses": {
                        "200": {
                            "description": "SSE event stream",
                            "content": {
                                "text/event-stream": {
                                    "schema": { "$ref": "#/components/schemas/AgentEvent" }
                                }
                            }
                        },
                        "400": problem_response("Invalid event cursor or query"),
                        "401": problem_response("Authentication required"),
                        "403": problem_response("Permission denied"),
                        "503": problem_response("Service unavailable")
                    }
                }
            },
            "/v1/agents/{agent_id}/models": {
                "get": {
                    "operationId": "listModels",
                    "summary": "List available models and default selection",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id")],
                    "responses": merge_responses("200", json_response("Model catalog", "ModelChoices"))
                }
            },
            "/v1/agents/{agent_id}/model-settings": {
                "get": {
                    "operationId": "getModelSettings",
                    "summary": "Read personal model settings and configured providers",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id")],
                    "responses": merge_responses(
                        "200",
                        json_response("Model settings snapshot", "ModelSettingsSnapshot")
                    )
                },
                "put": {
                    "operationId": "updateModelSettings",
                    "summary": "Stage and apply a personal model credential update",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id")],
                    "requestBody": json_request("ModelSettingsUpdate"),
                    "responses": merge_responses("204", json!({ "description": "Model setting updated" }))
                }
            },
            "/v1/agents/{agent_id}/rsi/standing": {
                "get": {
                    "operationId": "getRsiStanding",
                    "summary": "Read recursive self-improvement standing summary",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id")],
                    "responses": merge_responses("200", json_response("RSI standing", "LoopStanding"))
                }
            },
            "/v1/agents/{agent_id}/rsi/changes": {
                "get": {
                    "operationId": "listRsiChanges",
                    "summary": "List evaluated improvement changes",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id")],
                    "responses": merge_responses("200", json_response("RSI changes", "LoopChangeList"))
                }
            },
            "/v1/agents/{agent_id}/rsi/held": {
                "get": {
                    "operationId": "listRsiHeld",
                    "summary": "List held improvement candidates awaiting owner decision",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id")],
                    "responses": merge_responses("200", json_response("Held candidates", "HeldChangeList"))
                }
            },
            "/v1/agents/{agent_id}/rsi/corrections": {
                "get": {
                    "operationId": "listRsiCorrections",
                    "summary": "List recurring corrections awaiting owner policy",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id")],
                    "responses": merge_responses(
                        "200",
                        json_response("Recurring corrections", "CorrectionKindList")
                    )
                }
            },
            "/v1/agents/{agent_id}/rsi/undo": {
                "post": {
                    "operationId": "undoRsiChange",
                    "summary": "Archive a previously adopted improvement change",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id")],
                    "requestBody": json_request("RsiUndoRequest"),
                    "responses": merge_responses("204", json!({ "description": "Change archived" }))
                }
            },
            "/v1/agents/{agent_id}/rsi/held/{id}/decide": {
                "post": {
                    "operationId": "decideRsiHeld",
                    "summary": "Approve or reject evaluation of a held candidate",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id"), string_path("id")],
                    "requestBody": json_request("RsiDecisionRequest"),
                    "responses": merge_responses("204", json!({ "description": "Decision recorded" }))
                }
            },
            "/v1/agents/{agent_id}/rsi/corrections/{key}/answer": {
                "post": {
                    "operationId": "answerRsiCorrection",
                    "summary": "Set owner learning policy for a recurring correction kind",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id"), string_path("key")],
                    "requestBody": json_request("RsiCorrectionAnswerRequest"),
                    "responses": merge_responses("204", json!({ "description": "Policy recorded" }))
                }
            },
            "/v1/agents/{agent_id}/rsi/settings": {
                "get": {
                    "operationId": "getRsiSettings",
                    "summary": "Read recursive improvement settings",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id")],
                    "responses": merge_responses("200", json_response("RSI settings", "LoopSettings"))
                },
                "put": {
                    "operationId": "updateRsiSettings",
                    "summary": "Apply explicit recursive improvement settings",
                    "security": [{ "bearerAuth": [] }],
                    "parameters": [uuid_path("agent_id")],
                    "requestBody": json_request("LoopSettingsPatch"),
                    "responses": merge_responses("200", json_response("Updated RSI settings", "LoopSettings"))
                }
            }
        },
        "components": {
            "securitySchemes": {
                "bearerAuth": {
                    "type": "http",
                    "scheme": "bearer"
                }
            },
            "schemas": schemas
        }
    });
    add_trigger_paths(&mut doc);
    add_v1_extension_paths(&mut doc);
    doc
}

fn add_v1_extension_paths(doc: &mut Value) {
    let Some(paths) = doc.get_mut("paths").and_then(Value::as_object_mut) else {
        return;
    };
    paths.insert(
        "/v1/agents/{agent_id}/improvement-grant".into(),
        json!({
            "put": {
                "operationId": "selectImprovementGrant",
                "summary": "Atomically replace and select the agent's independent RSI improvement grant",
                "security": [{ "bearerAuth": [] }],
                "parameters": [uuid_path("agent_id")],
                "requestBody": json_request("GrantSelection"),
                "responses": merge_responses("200", json_response("Active improvement grant", "Grant"))
            }
        }),
    );
    paths.insert(
        "/v1/agents/{agent_id}/improvement-grant/{grant_id}".into(),
        json!({
            "delete": {
                "operationId": "revokeImprovementGrant",
                "summary": "Idempotently revoke an RSI improvement grant without affecting task grants",
                "security": [{ "bearerAuth": [] }],
                "parameters": [uuid_path("agent_id"), uuid_path("grant_id")],
                "responses": merge_responses("204", json!({ "description": "Improvement grant revoked" }))
            }
        }),
    );
    paths.insert(
        "/v1/agents/{agent_id}/rsi/summary".into(),
        json!({
            "get": {
                "operationId": "getRsiSummary",
                "summary": "Read combined cloud RSI standing, settings, changes, corrections, and held items",
                "security": [{ "bearerAuth": [] }],
                "parameters": [uuid_path("agent_id")],
                "responses": merge_responses("200", json_response("RSI summary", "RsiSummary"))
            }
        }),
    );
    paths.insert(
        "/v1/agents/{agent_id}/rsi/evolve".into(),
        json!({
            "post": {
                "operationId": "triggerRsiEvolve",
                "summary": "Trigger one cloud RSI evolution round under Improvement authority",
                "security": [{ "bearerAuth": [] }],
                "parameters": [uuid_path("agent_id")],
                "responses": merge_responses("202", json_response("Evolution trigger result", "RsiEvolveResult"))
            }
        }),
    );
    paths.insert(
        "/v1/agents/{agent_id}/conversations/{conversation_id}/entries".into(),
        json!({
            "get": {
                "operationId": "listConversationEntries",
                "summary": "List durable transcript entries with opaque cursor pagination",
                "security": [{ "bearerAuth": [] }],
                "parameters": [
                    uuid_path("agent_id"),
                    { "name": "conversation_id", "in": "path", "required": true, "schema": { "type": "integer", "minimum": 1 } },
                    { "name": "limit", "in": "query", "required": true, "schema": { "type": "integer", "minimum": 1 } },
                    { "name": "cursor", "in": "query", "required": false, "schema": { "type": "string" } },
                    { "name": "atOrBefore", "in": "query", "required": false, "schema": { "type": "integer", "minimum": 0 } }
                ],
                "responses": merge_responses("200", json_response("Transcript page", "TranscriptPage"))
            }
        }),
    );
    paths.insert(
        "/v1/devices".into(),
        json!({
            "get": {
                "operationId": "listDevices",
                "summary": "List authorized devices for the authenticated owner",
                "security": [{ "bearerAuth": [] }],
                "responses": merge_responses("200", json_response("Device list", "DeviceSummaryList"))
            }
        }),
    );
    paths.insert(
        "/v1/devices/{device_id}".into(),
        json!({
            "delete": {
                "operationId": "revokeDevice",
                "summary": "Immediately revoke a single device session and its push registration",
                "security": [{ "bearerAuth": [] }],
                "parameters": [uuid_path("device_id")],
                "responses": merge_responses("204", json!({ "description": "Device revoked" }))
            }
        }),
    );
    paths.insert(
        "/v1/devices/{device_id}/push".into(),
        json!({
            "put": {
                "operationId": "registerDevicePush",
                "summary": "Register a UnifiedPush or FCM destination for the authenticated device",
                "security": [{ "bearerAuth": [] }],
                "parameters": [uuid_path("device_id")],
                "requestBody": json_request("PushRegistration"),
                "responses": merge_responses("200", json_response("Registered push status", "DevicePushRegistration"))
            },
            "delete": {
                "operationId": "revokeDevicePush",
                "summary": "Revoke a device push destination",
                "security": [{ "bearerAuth": [] }],
                "parameters": [uuid_path("device_id")],
                "responses": merge_responses("204", json!({ "description": "Push destination revoked" }))
            }
        }),
    );
}

fn add_trigger_paths(doc: &mut Value) {
    let Some(paths) = doc.get_mut("paths").and_then(Value::as_object_mut) else {
        return;
    };
    paths.insert(
        "/v1/agents/{agent_id}/schedules".into(),
        json!({
            "get": {
                "operationId": "listSchedules",
                "summary": "List durable 7x24 schedules for an agent",
                "security": [{ "bearerAuth": [] }],
                "parameters": [uuid_path("agent_id")],
                "responses": merge_responses("200", json_response("Schedule list", "ScheduleList"))
            },
            "post": {
                "operationId": "createSchedule",
                "summary": "Create a durable 7x24 cron or interval schedule",
                "security": [{ "bearerAuth": [] }],
                "parameters": [uuid_path("agent_id")],
                "requestBody": json_request("ScheduleDefinition"),
                "responses": merge_responses("201", json_response("Created schedule", "Schedule"))
            }
        }),
    );
    paths.insert(
        "/v1/agents/{agent_id}/schedules/{schedule_id}".into(),
        json!({
            "delete": {
                "operationId": "deleteSchedule",
                "summary": "Delete a durable 7x24 schedule",
                "security": [{ "bearerAuth": [] }],
                "parameters": [uuid_path("agent_id"), uuid_path("schedule_id")],
                "responses": merge_responses("204", json!({ "description": "Schedule deleted" }))
            }
        }),
    );
    paths.insert(
        "/v1/agents/{agent_id}/webhooks".into(),
        json!({
            "get": {
                "operationId": "listWebhooks",
                "summary": "List HMAC-SHA256 webhook triggers for an agent",
                "security": [{ "bearerAuth": [] }],
                "parameters": [uuid_path("agent_id")],
                "responses": merge_responses("200", json_response("Webhook trigger list", "WebhookTriggerList"))
            },
            "post": {
                "operationId": "createWebhook",
                "summary": "Create an HMAC-SHA256 webhook trigger with pre-filtering",
                "security": [{ "bearerAuth": [] }],
                "parameters": [uuid_path("agent_id")],
                "requestBody": json_request("WebhookTriggerDefinition"),
                "responses": merge_responses("201", json_response("Created webhook trigger", "WebhookTrigger"))
            }
        }),
    );
    paths.insert(
        "/v1/agents/{agent_id}/webhooks/{webhook_id}".into(),
        json!({
            "delete": {
                "operationId": "deleteWebhook",
                "summary": "Delete a webhook trigger",
                "security": [{ "bearerAuth": [] }],
                "parameters": [uuid_path("agent_id"), uuid_path("webhook_id")],
                "responses": merge_responses("204", json!({ "description": "Webhook trigger deleted" }))
            }
        }),
    );
    paths.insert(
        "/v1/webhooks/{webhook_id}".into(),
        json!({
            "post": {
                "operationId": "ingestWebhook",
                "summary": "Ingest an external webhook delivery with HMAC-SHA256 verification and pre-filtering",
                "parameters": [
                    uuid_path("webhook_id"),
                    { "name": "X-Gesang-Delivery", "in": "header", "required": true, "schema": { "type": "string" } },
                    { "name": "X-Gesang-Signature-256", "in": "header", "required": true, "schema": { "type": "string" } }
                ],
                "requestBody": {
                    "required": true,
                    "content": { "application/json": { "schema": { "type": "object" } } }
                },
                "responses": {
                    "202": json_response("Webhook ingestion outcome", "WebhookIngestResponse"),
                    "400": problem_response("Invalid delivery header or payload"),
                    "403": problem_response("Invalid HMAC-SHA256 signature"),
                    "404": problem_response("Webhook trigger not found"),
                    "503": problem_response("Service unavailable")
                }
            }
        }),
    );
}

fn register<T: JsonSchema>(
    generator: &mut SchemaGenerator,
    schemas: &mut BTreeMap<String, Value>,
    name: &str,
) {
    let root = generator.subschema_for::<T>();
    let mut value = serde_json::to_value(root).unwrap_or(Value::Null);
    if let Some(obj) = value.as_object_mut() {
        obj.remove("$schema");
    }
    rewrite_refs(&mut value);
    schemas.insert(name.to_owned(), value);
}

fn rewrite_refs(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(reference)) = map.get_mut("$ref")
                && let Some(target) = reference.strip_prefix("#/$defs/")
            {
                *reference = format!("#/components/schemas/{target}");
            }
            for child in map.values_mut() {
                rewrite_refs(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                rewrite_refs(item);
            }
        }
        _ => {}
    }
}

fn uuid_path(name: &str) -> Value {
    json!({
        "name": name,
        "in": "path",
        "required": true,
        "schema": { "type": "string", "format": "uuid" }
    })
}

fn string_path(name: &str) -> Value {
    json!({
        "name": name,
        "in": "path",
        "required": true,
        "schema": { "type": "string" }
    })
}

fn json_request(schema_name: &str) -> Value {
    json!({
        "required": true,
        "content": {
            "application/json": {
                "schema": { "$ref": format!("#/components/schemas/{schema_name}") }
            }
        }
    })
}

fn json_response(description: &str, schema_name: &str) -> Value {
    json!({
        "description": description,
        "content": {
            "application/json": {
                "schema": { "$ref": format!("#/components/schemas/{schema_name}") }
            }
        }
    })
}

fn problem_response(description: &str) -> Value {
    json!({
        "description": description,
        "content": {
            "application/json": {
                "schema": { "$ref": "#/components/schemas/ApiProblem" }
            }
        }
    })
}

fn merge_responses(ok_status: &str, ok_body: Value) -> Value {
    let mut map = Map::new();
    map.insert(ok_status.to_owned(), ok_body);
    map.insert("400".to_owned(), problem_response("Invalid request"));
    map.insert(
        "401".to_owned(),
        problem_response("Authentication required"),
    );
    map.insert("403".to_owned(), problem_response("Permission denied"));
    map.insert("404".to_owned(), problem_response("Resource not found"));
    map.insert("503".to_owned(), problem_response("Service unavailable"));
    Value::Object(map)
}
