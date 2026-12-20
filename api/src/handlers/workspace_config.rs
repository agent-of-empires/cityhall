//! The aoe config bundle CityHall stores and serves to workspaces (#9, #43,
//! #44).
//!
//! A workspace runs `aoe serve --cityhall`, which closes every route that could
//! configure it: settings, project CRUD, git clone. So configuration arrives as
//! one document the workspace fetches at boot. Four surfaces here:
//!
//! - **`/api/settings/workspace-config`** — the admin's copy of the document,
//!   kept in the default environment. Stored as opaque TOML: aoe defines the
//!   settings schema, so aoe owns the format, and CityHall never reimplements it.
//! - **`/api/me/git-credential`** — each user's own git credential, so commits
//!   and pushes from their workspace carry their identity rather than a shared
//!   robot's. Stored encrypted; the token is never read back out to a client.
//! - **`/api/me/git-ssh-key`**: the same user's SSH key, for the remotes a token
//!   cannot authenticate (#52), plus the host keys their workspace verifies
//!   against. Its own surface because the two are independent: removing one must
//!   not disturb the other.
//! - **`/api/workspace-bundle`** — what a workspace container fetches. The only
//!   place the two provenances meet: the admin's document plus that user's
//!   `[git]` section. This is why the stored bundle never has to hold a secret.

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Utc};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use serde::{Deserialize, Serialize};

use crate::auth::AuthUser;
use crate::crypto;
use crate::entities::{git_credential, git_ssh_key, user, workspace};
use crate::environments;
use crate::error::AppError;
use crate::git_ssh;
use crate::shared_access;

/// Bundle format version this CityHall knows how to shape-check and compose.
/// Matches aoe's `cityhall_bundle::SCHEMA_VERSION`.
const SCHEMA_VERSION: i64 = 1;

/// A bundle with nothing configured. Served when no admin document is stored
/// yet, so a workspace still gets its git identity rather than failing its boot
/// fetch outright.
///
/// Built from `SCHEMA_VERSION` rather than spelled out, so bumping the version
/// cannot leave this declaring the old one and serving a document aoe rejects.
fn empty_bundle() -> String {
    format!("schema_version = {SCHEMA_VERSION}\n")
}

// --- Admin: the stored document -------------------------------------------

#[derive(Serialize)]
pub struct WorkspaceConfigResponse {
    pub bundle: String,
    pub updated_at: Option<DateTime<Utc>>,
    pub summary: BundleSummary,
}

/// What the stored document actually contains, so the UI can show it without
/// the admin having to read TOML.
#[derive(Serialize, Default)]
pub struct BundleSummary {
    pub schema_version: Option<i64>,
    /// Number of overridden settings leaves.
    pub settings_count: usize,
    pub projects: Vec<String>,
}

#[derive(Deserialize)]
pub struct UpdateWorkspaceConfigRequest {
    pub bundle: String,
}

/// GET /api/settings/workspace-config
pub async fn get_config(
    State(state): State<crate::state::AppState>,
    caller: AuthUser,
) -> Result<Json<WorkspaceConfigResponse>, AppError> {
    caller.require("settings.read")?;
    let environment = environments::default(&state.db).await?;
    let summary = bundle_summary(&environment.bundle);
    Ok(Json(WorkspaceConfigResponse {
        bundle: environment.bundle,
        updated_at: environment.bundle_updated_at,
        summary,
    }))
}

/// PUT /api/settings/workspace-config
pub async fn update_config(
    State(state): State<crate::state::AppState>,
    caller: AuthUser,
    Json(body): Json<UpdateWorkspaceConfigRequest>,
) -> Result<Json<WorkspaceConfigResponse>, AppError> {
    caller.require("settings.write")?;

    let bundle = checked_bundle(&body.bundle)?;
    let saved = environments::save_default_bundle(&state.db, bundle).await?;

    Ok(Json(WorkspaceConfigResponse {
        summary: bundle_summary(&saved.bundle),
        bundle: saved.bundle,
        updated_at: saved.bundle_updated_at,
    }))
}

// --- Self-service: a user's git credential --------------------------------

#[derive(Serialize)]
pub struct GitCredentialResponse {
    pub host: String,
    pub username: String,
    /// Whether a token is stored. The token itself is never returned.
    pub token_set: bool,
    /// The host of the login the caller's environment shares, which is used while
    /// they have none of their own.
    pub shared_host: Option<String>,
    /// Whether `CITYHALL_SECRET_KEY` is configured; without it nothing can be
    /// stored, so the form says so instead of failing on save.
    pub secret_key_available: bool,
}

#[derive(Deserialize)]
pub struct UpdateGitCredentialRequest {
    pub host: String,
    pub username: String,
    /// Omitted (or empty) keeps the stored token; a value replaces it.
    pub token: Option<String>,
}

/// A submitted host and username, trimmed.
pub fn checked_git_login(host: &str, username: &str) -> Result<(String, String), AppError> {
    let host = host.trim().trim_end_matches('/');
    let username = username.trim();
    if host.is_empty() {
        return Err(AppError::BadRequest("host is required"));
    }
    if username.is_empty() {
        return Err(AppError::BadRequest("username is required"));
    }
    Ok((host.to_string(), username.to_string()))
}

/// GET /api/me/git-credential
pub async fn get_git_credential(
    State(state): State<crate::state::AppState>,
    caller: AuthUser,
) -> Result<Json<GitCredentialResponse>, AppError> {
    // Gated on workspace use rather than a new permission: a user with no
    // workspace has nowhere for a credential to be forwarded to.
    caller.require("workspaces.use")?;
    let row = git_credential::Entity::find_by_id(caller.user.id)
        .one(&state.db)
        .await?;
    let environment = environments::for_user(&state.db, &caller.user).await?;
    let shared_host = shared_access::git_login(&state.db, environment.id)
        .await?
        .map(|login| login.host);
    Ok(Json(GitCredentialResponse {
        host: row
            .as_ref()
            .map(|r| r.host.clone())
            .unwrap_or_else(|| "https://github.com".to_string()),
        username: row.as_ref().map(|r| r.username.clone()).unwrap_or_default(),
        token_set: row.is_some(),
        shared_host,
        secret_key_available: crypto::key_available(),
    }))
}

/// PUT /api/me/git-credential
pub async fn update_git_credential(
    State(state): State<crate::state::AppState>,
    caller: AuthUser,
    Json(body): Json<UpdateGitCredentialRequest>,
) -> Result<Json<GitCredentialResponse>, AppError> {
    caller.require("workspaces.use")?;

    let (host, username) = checked_git_login(&body.host, &body.username)?;

    let existing = git_credential::Entity::find_by_id(caller.user.id)
        .one(&state.db)
        .await?;
    let token = match body
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        Some(token) => crypto::encrypt(
            token,
            &crypto::Aad::GitCredential {
                user_id: caller.user.id,
            },
        )?,
        None => existing
            .as_ref()
            .map(|r| r.token_encrypted.clone())
            .ok_or(AppError::BadRequest("a token is required"))?,
    };

    // The `existing` lookup above stays: it is what lets a save omit the token and
    // keep the stored one. The write itself is a single upsert, so two concurrent
    // saves cannot both decide to insert.
    // Rotated before the write, not after: a holder of the old token must not be
    // able to read the new secret in the window between the two, and a failed
    // write after a rotation only costs a fresh token.
    crate::workspaces::rotate_bundle_token(&state.db, caller.user.id).await?;
    git_credential::Entity::insert(git_credential::ActiveModel {
        user_id: Set(caller.user.id),
        host: Set(host),
        username: Set(username),
        token_encrypted: Set(token),
        updated_at: Set(Utc::now()),
    })
    .on_conflict(
        OnConflict::column(git_credential::Column::UserId)
            .update_columns([
                git_credential::Column::Host,
                git_credential::Column::Username,
                git_credential::Column::TokenEncrypted,
                git_credential::Column::UpdatedAt,
            ])
            .to_owned(),
    )
    .exec(&state.db)
    .await?;

    get_git_credential(State(state), caller).await
}

/// DELETE /api/me/git-credential
pub async fn delete_git_credential(
    State(state): State<crate::state::AppState>,
    caller: AuthUser,
) -> Result<Json<GitCredentialResponse>, AppError> {
    caller.require("workspaces.use")?;
    // Rotated before the write, not after: a holder of the old token must not be
    // able to read the new secret in the window between the two, and a failed
    // write after a rotation only costs a fresh token.
    crate::workspaces::rotate_bundle_token(&state.db, caller.user.id).await?;
    git_credential::Entity::delete_by_id(caller.user.id)
        .exec(&state.db)
        .await?;
    get_git_credential(State(state), caller).await
}

// --- Self-service: a user's git SSH key ------------------------------------

#[derive(Serialize)]
pub struct GitSshKeyResponse {
    /// Whether a key is stored. The key itself is never returned.
    pub key_set: bool,
    /// Returned, unlike the key: a host's public key is public, and making a user
    /// re-paste it to change the key alone would be friction for nothing.
    pub known_hosts: String,
    /// Whether `CITYHALL_SECRET_KEY` is configured; without it nothing can be
    /// stored, so the form says so instead of failing on save.
    pub secret_key_available: bool,
}

#[derive(Deserialize)]
pub struct UpdateGitSshKeyRequest {
    /// Omitted (or empty) keeps the stored key; a value replaces it.
    pub key: Option<String>,
    pub known_hosts: String,
}

/// GET /api/me/git-ssh-key
pub async fn get_git_ssh_key(
    State(state): State<crate::state::AppState>,
    caller: AuthUser,
) -> Result<Json<GitSshKeyResponse>, AppError> {
    caller.require("workspaces.use")?;
    let row = git_ssh_key::Entity::find_by_id(caller.user.id)
        .one(&state.db)
        .await?;
    Ok(Json(GitSshKeyResponse {
        key_set: row.is_some(),
        known_hosts: row.map(|r| r.known_hosts).unwrap_or_default(),
        secret_key_available: crypto::key_available(),
    }))
}

/// PUT /api/me/git-ssh-key
pub async fn update_git_ssh_key(
    State(state): State<crate::state::AppState>,
    caller: AuthUser,
    Json(body): Json<UpdateGitSshKeyRequest>,
) -> Result<Json<GitSshKeyResponse>, AppError> {
    caller.require("workspaces.use")?;

    // Checked before the key, so a user fixing only their host keys is told what
    // is wrong with them rather than being asked for the key again.
    let known_hosts = git_ssh::validate_known_hosts(&body.known_hosts)?;

    let existing = git_ssh_key::Entity::find_by_id(caller.user.id)
        .one(&state.db)
        .await?;
    let key = match body.key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
        Some(key) => crypto::encrypt(
            &git_ssh::validate_key(key)?,
            &crypto::Aad::GitSshKey {
                user_id: caller.user.id,
            },
        )?,
        None => existing
            .as_ref()
            .map(|r| r.key_encrypted.clone())
            .ok_or(AppError::BadRequest("a private key is required"))?,
    };

    // Rotated before the write, not after: a holder of the old token must not be
    // able to read the new secret in the window between the two, and a failed
    // write after a rotation only costs a fresh token.
    crate::workspaces::rotate_bundle_token(&state.db, caller.user.id).await?;
    git_ssh_key::Entity::insert(git_ssh_key::ActiveModel {
        user_id: Set(caller.user.id),
        key_encrypted: Set(key),
        known_hosts: Set(known_hosts),
        updated_at: Set(Utc::now()),
    })
    .on_conflict(
        OnConflict::column(git_ssh_key::Column::UserId)
            .update_columns([
                git_ssh_key::Column::KeyEncrypted,
                git_ssh_key::Column::KnownHosts,
                git_ssh_key::Column::UpdatedAt,
            ])
            .to_owned(),
    )
    .exec(&state.db)
    .await?;

    get_git_ssh_key(State(state), caller).await
}

/// DELETE /api/me/git-ssh-key
pub async fn delete_git_ssh_key(
    State(state): State<crate::state::AppState>,
    caller: AuthUser,
) -> Result<Json<GitSshKeyResponse>, AppError> {
    caller.require("workspaces.use")?;
    // Rotated before the write, not after: a holder of the old token must not be
    // able to read the new secret in the window between the two, and a failed
    // write after a rotation only costs a fresh token.
    crate::workspaces::rotate_bundle_token(&state.db, caller.user.id).await?;
    git_ssh_key::Entity::delete_by_id(caller.user.id)
        .exec(&state.db)
        .await?;
    get_git_ssh_key(State(state), caller).await
}

// --- Workspaces: the composed document ------------------------------------

/// GET /api/workspace-bundle
///
/// Authenticated by the per-workspace bearer token, not the session cookie: the
/// caller is a workspace container, which has no browser session. The token maps
/// to exactly one user, so a workspace can only ever fetch its own document.
pub async fn serve_bundle(
    State(state): State<crate::state::AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let token = bearer_token(&headers).ok_or(AppError::Unauthorized)?;
    let ws = workspace::Entity::find()
        .filter(workspace::Column::BundleToken.eq(token))
        .one(&state.db)
        .await?
        .ok_or(AppError::Unauthorized)?;
    let owner = user::Entity::find_by_id(ws.user_id)
        .one(&state.db)
        .await?
        .ok_or(AppError::Unauthorized)?;

    let composed = compose(&state.db, &owner).await?;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "application/toml"),
            // The body carries the user's decrypted git token, so no proxy or
            // client cache may keep a copy of it on disk.
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        composed,
    )
        .into_response())
}

/// The `Authorization: Bearer <token>` value, if present.
fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let token = raw.strip_prefix("Bearer ")?.trim();
    (!token.is_empty()).then(|| token.to_string())
}

/// The document of `owner`'s environment with their `[git]` section spliced in.
async fn compose(db: &DatabaseConnection, owner: &user::Model) -> Result<String, AppError> {
    let environment = environments::for_user(db, owner).await?;
    let mut stored = environment.bundle;
    if stored.trim().is_empty() {
        stored = empty_bundle();
    }

    let mut table = parse_bundle(&stored)?;
    table.insert(
        "git".to_string(),
        git_table(db, owner, environment.id).await?,
    );
    toml::to_string_pretty(&table)
        .map_err(|_| AppError::Internal("failed to serialize the workspace bundle"))
}

/// A user's `[git]` table: always their commit identity, plus their credential
/// when they have stored one.
///
/// The identity goes in even without a credential, so commits made inside a
/// workspace are attributed correctly whether or not the user ever set a token.
///
/// The credential their environment shares stands in for a missing one. aoe takes
/// one credential, so a person's own replaces it even for another host.
pub async fn git_table(
    db: &DatabaseConnection,
    owner: &user::Model,
    environment_id: i32,
) -> Result<toml::Value, AppError> {
    let mut git = toml::Table::new();
    git.insert(
        "user_name".to_string(),
        toml::Value::String(owner.username.clone()),
    );
    if let Some(email) = owner.email.as_deref().filter(|e| !e.is_empty()) {
        git.insert(
            "user_email".to_string(),
            toml::Value::String(email.to_string()),
        );
    }

    let mut login = None;
    if let Some(cred) = git_credential::Entity::find_by_id(owner.id).one(db).await? {
        // A token that no longer decrypts (after a CITYHALL_SECRET_KEY rotation,
        // say) must not cost this user their whole bundle: without it the
        // workspace would boot with no settings and no projects either. Serve the
        // rest and drop the secret, loudly enough that an operator can tell the
        // user to re-enter it.
        match crypto::decrypt(
            &cred.token_encrypted,
            &crypto::Aad::GitCredential { user_id: owner.id },
        ) {
            Ok(token) => {
                login = Some(shared_access::GitLogin {
                    host: cred.host,
                    username: cred.username,
                    token: crypto::Secret::new(token),
                })
            }
            Err(e) => tracing::warn!(
                user_id = owner.id,
                "git credential could not be decrypted, serving the bundle without it: {e}"
            ),
        }
    }
    if login.is_none() {
        login = shared_access::git_login(db, environment_id).await?;
    }
    if let Some(login) = login {
        for (key, value) in [
            ("credential_host", login.host),
            ("credential_username", login.username),
            ("credential_token", login.token.expose().to_string()),
        ] {
            git.insert(key.to_string(), toml::Value::String(value));
        }
    }

    // The SSH half, for the remotes an HTTPS token cannot reach (#52). Both keys
    // go in together or neither does: aoe points `core.sshCommand` at the pair,
    // and a key with no host keys to check against is what
    // `StrictHostKeyChecking=yes` exists to refuse.
    if let Some(row) = git_ssh_key::Entity::find_by_id(owner.id).one(db).await? {
        match crypto::decrypt(
            &row.key_encrypted,
            &crypto::Aad::GitSshKey { user_id: owner.id },
        ) {
            Ok(key) => {
                git.insert("ssh_private_key".to_string(), toml::Value::String(key));
                git.insert(
                    "ssh_known_hosts".to_string(),
                    toml::Value::String(row.known_hosts),
                );
            }
            Err(e) => tracing::warn!(
                user_id = owner.id,
                "git SSH key could not be decrypted, serving the bundle without it: {e}"
            ),
        }
    }

    Ok(toml::Value::Table(git))
}

// --- Validation -----------------------------------------------------------

fn parse_bundle(raw: &str) -> Result<toml::Table, AppError> {
    raw.parse::<toml::Table>()
        .map_err(|e| AppError::BadRequestOwned(format!("not valid TOML: {e}")))
}

/// Shape-check a submitted bundle.
///
/// Deliberately does **not** validate setting keys: CityHall does not have aoe's
/// settings schema, and duplicating it here would drift out of step with every
/// aoe release. aoe rejects an unknown key when it applies the document, and
/// that failure surfaces as a workspace that would not start. What this checks is
/// the structure a workspace depends on, plus the one rule only CityHall knows:
/// `[git]` is CityHall's to compose per user, never the admin's to set, because
/// a document holding one user's token would be served to everybody.
fn validate_bundle(raw: &str) -> Result<toml::Table, AppError> {
    let table = parse_bundle(raw)?;

    match table
        .get("schema_version")
        .and_then(toml::Value::as_integer)
    {
        Some(SCHEMA_VERSION) => {}
        Some(other) => {
            return Err(AppError::BadRequestOwned(format!(
                "unsupported schema_version {other}; this CityHall understands {SCHEMA_VERSION}"
            )))
        }
        None => {
            return Err(AppError::BadRequest(
                "missing `schema_version = 1`; add it, or start from the blank template, or export a bundle with `aoe cityhall export`",
            ))
        }
    }

    if table.contains_key("git") {
        return Err(AppError::BadRequest(
            "a bundle must not contain a [git] section; CityHall adds each user's git identity and credential when it serves the bundle",
        ));
    }

    if let Some(settings) = table.get("settings") {
        if !settings.is_table() {
            return Err(AppError::BadRequest("[settings] must be a table"));
        }
    }

    // `projects()` treats any non-array as absent, so without this a
    // `projects = "oops"` would store cleanly and then fail aoe's parse at boot,
    // which is the failure this shape check exists to catch.
    if let Some(projects) = table.get("projects") {
        if !projects.is_array() {
            return Err(AppError::BadRequest("[[projects]] must be an array"));
        }
    }

    for (index, project) in projects(&table).iter().enumerate() {
        let Some(project) = project.as_table() else {
            return Err(AppError::BadRequest(
                "each [[projects]] entry must be a table",
            ));
        };
        for key in ["name", "remote"] {
            let ok = project
                .get(key)
                .and_then(toml::Value::as_str)
                .is_some_and(|v| !v.trim().is_empty());
            if !ok {
                return Err(AppError::BadRequestOwned(format!(
                    "project #{} is missing a non-empty `{key}`",
                    index + 1
                )));
            }
        }
    }

    Ok(table)
}

/// A submitted document as it is stored, or why it cannot be. Empty is
/// legitimate: it turns config provisioning off without having to tear down the
/// deployment's workspaces.
pub fn checked_bundle(raw: &str) -> Result<String, AppError> {
    let bundle = raw.trim();
    if !bundle.is_empty() {
        validate_bundle(bundle)?;
    }
    Ok(bundle.to_string())
}

/// Summarize a stored document, best-effort: it passed validation when it was
/// saved, and a load must never fail because the summary could not be computed.
pub fn bundle_summary(bundle: &str) -> BundleSummary {
    parse_bundle(bundle).map(summarize).unwrap_or_default()
}

/// The agent a stored document starts new sessions with, when it names one.
pub fn default_agent(bundle: &str) -> Option<String> {
    let table = parse_bundle(bundle).ok()?;
    let agent = table.get("settings")?.get("session")?.get("default_tool")?;
    agent.as_str().map(String::from)
}

fn projects(table: &toml::Table) -> Vec<toml::Value> {
    table
        .get("projects")
        .and_then(toml::Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn summarize(table: toml::Table) -> BundleSummary {
    let settings_count = table
        .get("settings")
        .and_then(toml::Value::as_table)
        .map(|sections| {
            sections
                .values()
                .filter_map(toml::Value::as_table)
                .map(|fields| fields.len())
                .sum()
        })
        .unwrap_or(0);
    BundleSummary {
        schema_version: table
            .get("schema_version")
            .and_then(toml::Value::as_integer),
        settings_count,
        projects: projects(&table)
            .iter()
            .filter_map(|p| p.get("name").and_then(toml::Value::as_str))
            .map(str::to_string)
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine;
    use sea_orm::ActiveModelTrait;

    const GOOD: &str = r#"
schema_version = 1

[settings.acp]
default_agent = "claude-code"

[[projects]]
name = "cityhall"
remote = "https://github.com/agent-of-empires/cityhall.git"
"#;

    #[test]
    fn accepts_an_exported_bundle_and_summarizes_it() {
        let summary = summarize(validate_bundle(GOOD).unwrap());
        assert_eq!(summary.schema_version, Some(1));
        assert_eq!(summary.settings_count, 1);
        assert_eq!(summary.projects, vec!["cityhall".to_string()]);
    }

    #[test]
    fn rejects_a_missing_or_future_schema_version() {
        assert!(validate_bundle("[settings.acp]\ndefault_agent = \"x\"\n").is_err());
        let err = validate_bundle("schema_version = 99\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("99"), "must name the version: {err}");
    }

    /// A stored `[git]` would put one user's token in every user's bundle.
    #[test]
    fn rejects_an_admin_supplied_git_section() {
        let raw = "schema_version = 1\n\n[git]\ncredential_token = \"leaked\"\n";
        let err = validate_bundle(raw).unwrap_err().to_string();
        assert!(err.contains("[git]"), "{err}");
    }

    #[test]
    fn rejects_a_project_without_a_remote() {
        let raw = "schema_version = 1\n\n[[projects]]\nname = \"cityhall\"\n";
        let err = validate_bundle(raw).unwrap_err().to_string();
        assert!(err.contains("remote"), "{err}");
        assert!(err.contains("#1"), "must say which entry: {err}");
    }

    /// `projects` of the wrong type used to be read as "no projects" and stored
    /// happily, then failed aoe's parse at boot, which is the failure this
    /// shape check exists to catch.
    #[test]
    fn rejects_a_projects_key_that_is_not_an_array() {
        for raw in [
            "schema_version = 1\nprojects = \"oops\"\n",
            "schema_version = 1\nprojects = 3\n",
        ] {
            let err = validate_bundle(raw).unwrap_err().to_string();
            assert!(err.contains("array"), "{raw}: {err}");
        }
    }

    /// The "start from scratch" template in the UI is `schema_version` plus
    /// commented-out examples, so an admin with no aoe install to export from can
    /// still save a valid document and add to it.
    #[test]
    fn a_bundle_that_only_declares_its_version_is_valid() {
        let raw = "schema_version = 1\n\n# [[projects]]\n# name = \"my-repo\"\n";
        let summary = summarize(validate_bundle(raw).unwrap());
        assert_eq!(summary.settings_count, 0);
        assert!(summary.projects.is_empty());
    }

    /// An unknown settings key is aoe's to reject, not CityHall's: duplicating
    /// aoe's schema here would drift with every aoe release.
    #[test]
    fn does_not_second_guess_aoe_settings_keys() {
        let raw = "schema_version = 1\n\n[settings.acp]\nsomething_new_in_aoe = 3\n";
        assert!(validate_bundle(raw).is_ok());
    }

    /// Splicing `[git]` in must produce a document aoe can still parse. TOML
    /// forbids a bare key after a table, and the git table is inserted last, so
    /// this is exactly where a naive serialize would emit something invalid.
    #[test]
    fn a_composed_bundle_round_trips() {
        let mut table = validate_bundle(GOOD).unwrap();
        let mut git = toml::Table::new();
        git.insert("user_name".into(), toml::Value::String("Someone".into()));
        git.insert(
            "credential_token".into(),
            toml::Value::String("secret".into()),
        );
        table.insert("git".to_string(), toml::Value::Table(git));

        let rendered = toml::to_string_pretty(&table).unwrap();
        let reparsed: toml::Table = rendered.parse().expect(&rendered);
        assert_eq!(reparsed["schema_version"].as_integer(), Some(1));
        assert_eq!(reparsed["git"]["user_name"].as_str(), Some("Someone"));
        assert_eq!(
            reparsed["projects"][0]["name"].as_str(),
            Some("cityhall"),
            "the project list must survive: {rendered}"
        );
        assert_eq!(
            reparsed["settings"]["acp"]["default_agent"].as_str(),
            Some("claude-code")
        );
    }

    #[test]
    fn bearer_token_is_read_from_the_authorization_header() {
        let mut headers = HeaderMap::new();
        assert_eq!(bearer_token(&headers), None);
        headers.insert(
            axum::http::header::AUTHORIZATION,
            "Bearer abc".parse().unwrap(),
        );
        assert_eq!(bearer_token(&headers), Some("abc".to_string()));
        // Another scheme is not a bearer token.
        headers.insert(
            axum::http::header::AUTHORIZATION,
            "Basic abc".parse().unwrap(),
        );
        assert_eq!(bearer_token(&headers), None);
    }

    /// The `[git]` table is where a user's secrets meet the document every
    /// workspace fetches, so this covers the SSH half end to end: both keys go in
    /// together for their owner, and a key copied into someone else's row is
    /// dropped rather than served to them (#52).
    #[test]
    fn an_ssh_key_reaches_its_owner_and_nobody_else() {
        // A std mutex guard held across an await would block the executor, so the
        // key env is set outside the async block, like `crate::secrets`' tests.
        // The guard puts the previous values back even if the body panics.
        let _guard = crypto::guard_key_env();
        std::env::set_var("CITYHALL_SECRET_KEY", B64.encode([7u8; 32]));
        std::env::remove_var("CITYHALL_SECRET_KEY_PREVIOUS");

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let mut opts = sea_orm::ConnectOptions::new("sqlite::memory:");
                opts.max_connections(1);
                let db = sea_orm::Database::connect(opts).await.unwrap();
                <crate::migration::Migrator as sea_orm_migration::MigratorTrait>::up(&db, None)
                    .await
                    .unwrap();

                let alice = make_user(&db, "alice").await;
                let bob = make_user(&db, "bob").await;

                let key = crypto::encrypt(
                    "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n",
                    &crypto::Aad::GitSshKey { user_id: alice.id },
                )
                .unwrap();
                for user_id in [alice.id, bob.id] {
                    git_ssh_key::ActiveModel {
                        user_id: Set(user_id),
                        // Bob's row holds Alice's ciphertext verbatim, which is
                        // exactly the move the binding exists to catch.
                        key_encrypted: Set(key.clone()),
                        known_hosts: Set("github.com ssh-ed25519 AAAA\n".to_string()),
                        updated_at: Set(Utc::now()),
                    }
                    .insert(&db)
                    .await
                    .unwrap();
                }

                let env = environments::default(&db).await.unwrap().id;
                let mine = git_table(&db, &alice, env).await.unwrap();
                assert!(mine.get("ssh_private_key").is_some());
                // Never one without the other: a key with no host keys to check
                // against is what StrictHostKeyChecking exists to refuse.
                assert!(mine.get("ssh_known_hosts").is_some());

                let theirs = git_table(&db, &bob, env).await.unwrap();
                assert!(
                    theirs.get("ssh_private_key").is_none(),
                    "a key from another user's row must not be served: {theirs:?}"
                );
                assert!(theirs.get("ssh_known_hosts").is_none());
                // And losing the key does not cost Bob the rest of his identity,
                // which is what would break his whole workspace.
                assert_eq!(theirs.get("user_name").and_then(|v| v.as_str()), Some("bob"));
            });
    }

    /// Every handler that changes the git credential or SSH key replaces the
    /// owner's bundle token, so a copy taken before the change stops working.
    #[test]
    fn changing_a_git_credential_or_ssh_key_rotates_the_bundle_token() {
        let _guard = crypto::guard_key_env();
        std::env::set_var("CITYHALL_SECRET_KEY", B64.encode([7u8; 32]));
        std::env::remove_var("CITYHALL_SECRET_KEY_PREVIOUS");

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let mut opts = sea_orm::ConnectOptions::new("sqlite::memory:");
                opts.max_connections(1);
                let db = sea_orm::Database::connect(opts).await.unwrap();
                <crate::migration::Migrator as sea_orm_migration::MigratorTrait>::up(&db, None)
                    .await
                    .unwrap();
                let state = crate::server::build_state(db.clone()).unwrap();
                let alice = make_user(&db, "alice").await;
                let caller = || crate::auth::AuthUser {
                    user: alice.clone(),
                    auth_method: crate::auth::SessionAuthMethod::Password,
                    perms: crate::rbac::Perms::from_role(Some(&crate::entities::role::Model {
                        id: 0,
                        name: "t".to_string(),
                        description: None,
                        permissions: crate::rbac::encode(&["workspaces.use".to_string()]),
                        is_system: false,
                        created_at: Utc::now(),
                    })),
                };
                let token = || async {
                    crate::workspaces::get_or_create(&db, alice.id)
                        .await
                        .unwrap()
                        .bundle_token
                        .unwrap()
                };
                let cred = || UpdateGitCredentialRequest {
                    host: "https://github.com".to_string(),
                    username: "alice".to_string(),
                    token: Some("tok".to_string()),
                };
                let ssh = || UpdateGitSshKeyRequest {
                    key: Some(
                        "-----BEGIN RSA PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----\n"
                            .to_string(),
                    ),
                    known_hosts: "github.com ssh-ed25519 AAAA\n".to_string(),
                };

                let mut last = token().await;
                assert_eq!(token().await, last, "stable with no change");

                let _ = update_git_credential(State(state.clone()), caller(), Json(cred()))
                    .await
                    .unwrap();
                let now = token().await;
                assert_ne!(now, last, "git credential save");
                last = now;

                let _ = update_git_ssh_key(State(state.clone()), caller(), Json(ssh()))
                    .await
                    .unwrap();
                let now = token().await;
                assert_ne!(now, last, "ssh key save");
                last = now;

                let _ = delete_git_credential(State(state.clone()), caller())
                    .await
                    .unwrap();
                let now = token().await;
                assert_ne!(now, last, "git credential delete");
                last = now;

                let _ = delete_git_ssh_key(State(state.clone()), caller())
                    .await
                    .unwrap();
                assert_ne!(token().await, last, "ssh key delete");
            });
    }

    /// Each person is served their own environment's document, and one without a
    /// choice gets the default's, still with their own git identity.
    #[tokio::test]
    async fn each_person_is_served_their_environments_document() {
        let mut opts = sea_orm::ConnectOptions::new("sqlite::memory:");
        opts.max_connections(1);
        let db = sea_orm::Database::connect(opts).await.unwrap();
        <crate::migration::Migrator as sea_orm_migration::MigratorTrait>::up(&db, None)
            .await
            .unwrap();
        let ann = make_user(&db, "ann").await;
        let ben = make_user(&db, "ben").await;

        // Nothing saved yet: the workspace still gets a document it accepts.
        let empty = parse_bundle(&compose(&db, &ann).await.unwrap()).unwrap();
        assert_eq!(empty["schema_version"].as_integer(), Some(SCHEMA_VERSION));

        environments::save_default_bundle(&db, GOOD.to_string())
            .await
            .unwrap();
        let other = GOOD.replace("\"cityhall\"", "\"website\"");
        environments::assign_new(&db, ben.id, &other, "").await;
        let ben = user::Entity::find_by_id(ben.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();

        for (owner, project) in [(&ann, "cityhall"), (&ben, "website")] {
            let served = parse_bundle(&compose(&db, owner).await.unwrap()).unwrap();
            assert_eq!(served["projects"][0]["name"].as_str(), Some(project));
            assert_eq!(
                served["git"]["user_name"].as_str(),
                Some(owner.username.as_str())
            );
        }
    }

    async fn make_user(db: &DatabaseConnection, username: &str) -> user::Model {
        let id = crate::service::create(
            db,
            username,
            None,
            &crate::auth::random_token(24),
            false,
            None,
        )
        .await
        .unwrap()
        .id;
        user::Entity::find_by_id(id).one(db).await.unwrap().unwrap()
    }
}
