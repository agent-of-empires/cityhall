//! Quick Submit support: admin-only AoE session listing and trace export for
//! Odin's Quick Submit import. Authenticated with a short-lived Odin-signed
//! service JWT (audience `cityhall-quick-submit`), not the browser session.

use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use chrono::Utc;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use sea_orm::{DatabaseConnection, EntityTrait};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::auth::{admin_only, ensure_user_allowed, oidc_admin_role, roles_claim_allows_admin};
use crate::crypto::Secret;
use crate::entities::{user, workspace};
use crate::error::AppError;
use crate::orchestrator::{proxy_allowed_host, WorkspaceStatus};
use crate::rbac::Perms;
use crate::state::AppState;
use crate::workspaces::decrypt_daemon_token;

const AUDIENCE: &str = "cityhall-quick-submit";
const AOE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REPLAY_PAGES: usize = 5;
const MAX_BODY_BYTES: usize = 40 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct ServiceClaims {
    sub: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    roles: Option<Vec<String>>,
}

#[derive(Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub model: String,
    pub agent: String,
    pub status: String,
    pub created_at: Option<String>,
    pub last_accessed_at: Option<String>,
}

struct Caller {
    user: user::Model,
    perms: Perms,
}

/// `GET /api/quick-submit/sessions`: the caller's running-workspace AoE
/// sessions, summarized for Odin's import picker.
pub async fn list_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<SessionSummary>>, AppError> {
    let caller = authorize(&state, &headers).await?;
    require_quick_submit_access(&state.db, &caller).await?;
    let (addr, token) = running_workspace(&state, caller.user.id).await?;
    let body = aoe_get(&state, &addr, &token, "/api/sessions").await?;
    Ok(Json(summarize_sessions(&body)))
}

/// `GET /api/quick-submit/sessions/{id}/trace`: fetch one owned session's
/// durable ACP transcript rows and return the versioned trace envelope.
pub async fn session_trace(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
) -> Result<Json<Value>, AppError> {
    let caller = authorize(&state, &headers).await?;
    require_quick_submit_access(&state.db, &caller).await?;
    let (addr, token) = running_workspace(&state, caller.user.id).await?;
    let sessions = aoe_get(&state, &addr, &token, "/api/sessions").await?;
    let session = sessions
        .get("sessions")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["id"].as_str() == Some(session_id.as_str()))
        })
        .cloned()
        .ok_or(AppError::NotFound("session not found"))?;
    let rows = replay_rows(&state, &addr, &token, &session_id).await?;
    Ok(Json(trace_envelope(&session_id, &session, &rows)))
}

async fn authorize(state: &AppState, headers: &HeaderMap) -> Result<Caller, AppError> {
    let raw = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or(AppError::Unauthorized)?;
    let claims = verify_token(state, raw).await?;
    if admin_only()
        && !roles_claim_allows_admin(claims.roles.as_deref(), oidc_admin_role().as_deref())
    {
        return Err(AppError::Forbidden("admin only"));
    }
    let user = match crate::service::find_by_oidc_subject(&state.db, &claims.sub).await? {
        Some(user) => user,
        None => match claims.email.as_deref() {
            Some(email) => crate::service::find_by_email(&state.db, email)
                .await?
                .ok_or(AppError::Unauthorized)?,
            None => return Err(AppError::Unauthorized),
        },
    };
    let role = match user.role_id {
        Some(id) => crate::service::find_role_by_id(&state.db, id).await?,
        None => None,
    };
    let perms = Perms::from_role(role.as_ref());
    Ok(Caller { user, perms })
}

async fn require_quick_submit_access(
    db: &DatabaseConnection,
    caller: &Caller,
) -> Result<(), AppError> {
    ensure_user_allowed(db, &caller.user).await?;
    if !admin_only() && !caller.perms.can("workspaces.use") {
        return Err(AppError::Forbidden("insufficient permissions"));
    }
    Ok(())
}

async fn verify_token(state: &AppState, raw: &str) -> Result<ServiceClaims, AppError> {
    let (cfg, _) = crate::oidc::resolve(&state.db)
        .await?
        .ok_or(AppError::Internal("OIDC issuer is not configured"))?;
    let jwks_url = format!("{}/.well-known/jwks.json", cfg.issuer.trim_end_matches('/'));
    let response = state
        .proxy_client
        .get(jwks_url)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|_| AppError::Internal("could not fetch OIDC JWKS"))?;
    if !response.status().is_success() {
        return Err(AppError::Internal("could not fetch OIDC JWKS"));
    }
    let body = response
        .bytes()
        .await
        .map_err(|_| AppError::Internal("invalid OIDC JWKS"))?;
    let jwks: JwkSet =
        serde_json::from_slice(&body).map_err(|_| AppError::Internal("invalid OIDC JWKS"))?;
    verify_with_jwks(raw, &cfg.issuer, &jwks).map_err(|_| AppError::Unauthorized)
}

fn verify_with_jwks(raw: &str, issuer: &str, jwks: &JwkSet) -> Result<ServiceClaims, String> {
    let header = decode_header(raw).map_err(|e| e.to_string())?;
    let jwk = header
        .kid
        .as_deref()
        .and_then(|kid| jwks.find(kid))
        .or_else(|| jwks.keys.first())
        .ok_or_else(|| "no matching JWK".to_string())?;
    let key = DecodingKey::from_jwk(jwk).map_err(|e| e.to_string())?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_audience(&[AUDIENCE]);
    validation.set_issuer(&[issuer]);
    validation.validate_exp = true;
    decode::<ServiceClaims>(raw, &key, &validation)
        .map(|data| data.claims)
        .map_err(|e| e.to_string())
}

async fn running_workspace(state: &AppState, user_id: i32) -> Result<(String, Secret), AppError> {
    let addr = match state.orchestrator.status(user_id).await {
        Ok(WorkspaceStatus::Running { addr }) => addr,
        Ok(_) => return Err(AppError::Conflict("workspace is not running")),
        Err(_) => {
            return Err(AppError::WorkspaceUnavailable(
                "workspace is unavailable".into(),
            ))
        }
    };
    let row = workspace::Entity::find_by_id(user_id)
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound("workspace"))?;
    let token = Secret::new(decrypt_daemon_token(&row)?);
    Ok((addr, token))
}

async fn aoe_get(
    state: &AppState,
    addr: &str,
    token: &Secret,
    path: &str,
) -> Result<Value, AppError> {
    let response = state
        .proxy_client
        .get(format!("http://{addr}{path}"))
        .header("host", proxy_allowed_host())
        .bearer_auth(token.expose())
        .timeout(AOE_TIMEOUT)
        .send()
        .await
        .map_err(|_| AppError::WorkspaceUnavailable("workspace did not answer".into()))?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(AppError::Unauthorized);
    }
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(AppError::NotFound("session not found"));
    }
    if !response.status().is_success() {
        return Err(AppError::Conflict("session trace is unavailable"));
    }
    let body = read_capped_body(response, MAX_BODY_BYTES).await?;
    serde_json::from_slice(&body).map_err(|_| AppError::Internal("invalid workspace response"))
}

/// Read a workspace response in chunks so an oversized body is rejected before
/// it can be buffered past `max_bytes`.
async fn read_capped_body(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, AppError> {
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() + chunk.len() > max_bytes {
                    return Err(AppError::BadRequest("workspace response is too large"));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(body),
            Err(_) => {
                return Err(AppError::WorkspaceUnavailable(
                    "workspace response failed".into(),
                ))
            }
        }
    }
}

enum ReplayStep {
    Complete,
    Next(u64),
    Incomplete(&'static str),
}

fn replay_step(page: &Value, before: Option<u64>, page_index: usize) -> ReplayStep {
    let has_more = page
        .get("has_more")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !has_more {
        return ReplayStep::Complete;
    }
    let lowest = page.get("lowest_seq").and_then(Value::as_u64);
    let next = match lowest {
        Some(seq) if Some(seq) != before => seq,
        _ => return ReplayStep::Incomplete("session trace is incomplete: replay did not advance"),
    };
    if page_index + 1 == MAX_REPLAY_PAGES {
        return ReplayStep::Incomplete(
            "session trace is incomplete: replay exceeds the page limit",
        );
    }
    ReplayStep::Next(next)
}

async fn replay_rows(
    state: &AppState,
    addr: &str,
    token: &Secret,
    session_id: &str,
) -> Result<Vec<Value>, AppError> {
    let mut pages: Vec<Vec<Value>> = Vec::new();
    let mut before: Option<u64> = None;
    for page_index in 0..MAX_REPLAY_PAGES {
        let path = match before {
            Some(seq) => {
                format!("/api/sessions/{session_id}/acp/replay?view=rows&limit=2000&before={seq}")
            }
            None => format!("/api/sessions/{session_id}/acp/replay?view=rows&limit=2000"),
        };
        let page = aoe_get(state, addr, token, &path).await?;
        let rows = page
            .get("rows")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        pages.push(rows);
        match replay_step(&page, before, page_index) {
            ReplayStep::Complete => {
                pages.reverse();
                return Ok(pages.into_iter().flatten().collect());
            }
            ReplayStep::Next(seq) => before = Some(seq),
            ReplayStep::Incomplete(message) => return Err(AppError::Conflict(message)),
        }
    }
    unreachable!("replay step always finishes or errors on the final page")
}

fn summarize_sessions(body: &Value) -> Vec<SessionSummary> {
    body.get("sessions")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let id = row.get("id").and_then(Value::as_str)?;
                    Some(SessionSummary {
                        id: id.to_string(),
                        title: string_field(row, "title"),
                        model: session_model(row),
                        agent: session_agent(row),
                        status: string_field(row, "status"),
                        created_at: optional_string_field(row, "created_at"),
                        last_accessed_at: optional_string_field(row, "last_accessed_at"),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn trace_envelope(session_id: &str, session: &Value, rows: &[Value]) -> Value {
    json!({
        "schema_version": 1,
        "source": {
            "kind": "city_hall_aoe",
            "session_id": session_id,
            "captured_at": Utc::now().to_rfc3339(),
        },
        "model": session_model(session),
        "agent": session_agent(session),
        "turns": rows_to_turns(rows),
        "raw": {
            "session": session,
            "replay_rows": rows,
        },
    })
}

fn rows_to_turns(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let kind = row.get("kind").and_then(Value::as_str).unwrap_or("other");
            let role = match kind {
                "user_prompt" => "user",
                "message" | "thinking" => "assistant",
                "tool_start" => "tool_call",
                "tool_complete" | "tool_error" | "tool_stopped" => "tool_result",
                _ => "other",
            };
            let content = row.get("text").and_then(Value::as_str).unwrap_or("");
            let seq = row
                .get("prompt_seq")
                .and_then(Value::as_u64)
                .unwrap_or(index as u64);
            let mut turn = json!({
                "position": index + 1,
                "seq": seq,
                "role": role,
                "content": content,
                "provenance": "recorded",
                "recorded_at": row.get("at").cloned().unwrap_or(Value::Null),
                "tool_calls": [],
                "attachments": [],
            });
            if let Some(tool_call_id) = row.get("tool_call_id").and_then(Value::as_str) {
                turn["tool_call_id"] = json!(tool_call_id);
            }
            if let Some(tool) = row.get("tool") {
                turn["tool_calls"] = json!([tool]);
            }
            turn
        })
        .collect()
}

fn session_model(row: &Value) -> String {
    for key in ["model", "agent_model", "resolved_model", "default_model"] {
        if let Some(value) = row
            .get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            return value.to_string();
        }
    }
    "unknown".to_string()
}

fn session_agent(row: &Value) -> String {
    for key in ["agent_name", "acp_agent", "tool"] {
        if let Some(value) = row
            .get(key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            return value.to_string();
        }
    }
    "unknown".to_string()
}

fn string_field(row: &Value, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn optional_string_field(row: &Value, key: &str) -> Option<String> {
    row.get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::Router;
    use jsonwebtoken::{encode, EncodingKey, Header};

    async fn response_with_body(body: &'static [u8]) -> reqwest::Response {
        let app = Router::new().route("/", get(move || async move { body }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        reqwest::Client::new()
            .get(format!("http://{addr}/"))
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn capped_body_accepts_the_limit_and_rejects_anything_larger() {
        let exact = read_capped_body(response_with_body(b"1234").await, 4)
            .await
            .unwrap();
        assert_eq!(exact, b"1234");

        let oversized = read_capped_body(response_with_body(b"12345").await, 4).await;
        assert!(matches!(
            oversized,
            Err(AppError::BadRequest("workspace response is too large"))
        ));
    }

    #[test]
    fn decode_has_a_jwt_crypto_provider() {
        let claims = json!({
            "sub": "u",
            "aud": AUDIENCE,
            "iss": "https://issuer.example",
            "exp": Utc::now().timestamp() + 60,
        });
        let token = encode(
            &Header::new(Algorithm::HS256),
            &claims,
            &EncodingKey::from_secret(b"test-secret"),
        )
        .unwrap();
        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_audience(&[AUDIENCE]);
        validation.set_issuer(&["https://issuer.example"]);
        let decoded = decode::<ServiceClaims>(
            &token,
            &DecodingKey::from_secret(b"test-secret"),
            &validation,
        )
        .unwrap();
        assert_eq!(decoded.claims.sub, "u");
    }

    #[test]
    fn replay_rejects_incomplete_traces() {
        let complete = json!({"rows": [], "has_more": false});
        assert!(matches!(
            replay_step(&complete, None, 0),
            ReplayStep::Complete
        ));

        let more = json!({"rows": [], "has_more": true, "lowest_seq": 7});
        assert!(matches!(replay_step(&more, None, 0), ReplayStep::Next(7)));
        assert!(matches!(
            replay_step(&more, Some(7), 0),
            ReplayStep::Incomplete("session trace is incomplete: replay did not advance")
        ));

        let last_page = MAX_REPLAY_PAGES - 1;
        assert!(matches!(
            replay_step(&more, None, last_page),
            ReplayStep::Incomplete("session trace is incomplete: replay exceeds the page limit")
        ));
    }

    #[test]
    fn summarizes_session_model_and_agent_with_fallbacks() {
        let body = json!({"sessions": [{
            "id": "s1",
            "title": "Test",
            "status": "running",
            "model": "anthropic/claude-sonnet",
            "agent_name": "claude",
            "created_at": "2026-01-01T00:00:00Z"
        }, {
            "id": "s2",
            "title": "Fallback",
            "status": "stopped",
            "tool": "pi"
        }]});
        let sessions = summarize_sessions(&body);
        assert_eq!(sessions[0].model, "anthropic/claude-sonnet");
        assert_eq!(sessions[0].agent, "claude");
        assert_eq!(sessions[1].model, "unknown");
        assert_eq!(sessions[1].agent, "pi");
    }

    #[test]
    fn rows_map_to_ordered_turns_and_keep_raw_rows() {
        let rows = vec![
            json!({"kind": "user_prompt", "text": "prompt", "at": "t1", "prompt_seq": 4}),
            json!({"kind": "message", "text": "response", "at": "t2"}),
            json!({"kind": "tool_start", "text": "tool", "tool_call_id": "c1", "tool": {"name": "bash"}}),
        ];
        let turns = rows_to_turns(&rows);
        assert_eq!(turns[0]["role"], "user");
        assert_eq!(turns[1]["role"], "assistant");
        assert_eq!(turns[2]["role"], "tool_call");
        assert_eq!(turns[2]["tool_call_id"], "c1");
        let envelope = trace_envelope(
            "s1",
            &json!({"id": "s1", "model": "m", "agent_name": "a"}),
            &rows,
        );
        assert_eq!(envelope["schema_version"], 1);
        assert_eq!(envelope["model"], "m");
        assert_eq!(envelope["agent"], "a");
        assert_eq!(envelope["raw"]["replay_rows"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn service_claims_distinguish_player_roles_from_missing_claim() {
        let absent: ServiceClaims = serde_json::from_value(json!({"sub": "u"})).unwrap();
        assert!(absent.roles.is_none());
        let present: ServiceClaims =
            serde_json::from_value(json!({"sub": "u", "roles": ["member"]})).unwrap();
        assert_eq!(present.roles, Some(vec!["member".to_string()]));
    }

    #[test]
    fn service_roles_claim_uses_configured_admin_role() {
        let member = vec!["member".to_string()];
        assert!(!roles_claim_allows_admin(Some(&member), Some("admin")));
        assert!(!roles_claim_allows_admin(None, Some("admin")));
        assert!(!roles_claim_allows_admin(Some(&[]), Some("admin")));
        assert!(roles_claim_allows_admin(None, None));
    }
}
