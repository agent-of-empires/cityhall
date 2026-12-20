//! Editing an environment's shared agent keys and git login. A stored secret is
//! never read back out, like every other one. Delivery is in
//! `crate::shared_access`.

use axum::extract::{Path, State};
use axum::Json;
use chrono::{DateTime, Utc};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use serde::{Deserialize, Serialize};

use super::environments::find;
use super::workspace_config::checked_git_login;
use crate::agent_credentials::{self, CATALOG};
use crate::auth::AuthUser;
use crate::crypto::{self, Aad};
use crate::entities::{environment_agent_key, environment_git_login};
use crate::error::AppError;
use crate::shared_access::key_aad;
use crate::workspaces::rotate_bundle_tokens_of;

#[derive(Serialize)]
pub struct SharedAccessResponse {
    /// Whether `CITYHALL_SECRET_KEY` is configured; nothing can be stored
    /// without it.
    pub secret_key_available: bool,
    /// The whole catalog, like a person's own credentials.
    pub agent_keys: Vec<SharedAgentKey>,
    pub git_login: Option<SharedGitLogin>,
}

#[derive(Serialize)]
pub struct SharedAgentKey {
    pub env_var: &'static str,
    pub label: &'static str,
    pub stored: Option<Stored>,
}

#[derive(Serialize)]
pub struct SharedGitLogin {
    pub host: String,
    pub username: String,
    pub stored: Stored,
}

/// What is known about a stored secret without showing it.
#[derive(Serialize)]
pub struct Stored {
    /// False when the value no longer decrypts.
    pub usable: bool,
    pub set_by: String,
    pub updated_at: DateTime<Utc>,
    /// Whether somebody who could read it has left since it was saved.
    pub person_left: bool,
}

#[derive(Deserialize)]
pub struct PutAgentKeyRequest {
    pub value: String,
}

/// All three are required, also for a change: keeping the stored token for
/// another host would send it there.
#[derive(Deserialize)]
pub struct PutGitLoginRequest {
    pub host: String,
    pub username: String,
    pub token: String,
}

async fn build_response(
    db: &DatabaseConnection,
    environment_id: i32,
) -> Result<Json<SharedAccessResponse>, AppError> {
    let environment = find(db, environment_id).await?;
    let stored = |value: &str, aad: &Aad, set_by: &str, updated_at: DateTime<Utc>| Stored {
        usable: agent_credentials::usable(value, aad),
        set_by: set_by.to_string(),
        updated_at,
        person_left: environment
            .person_left_at
            .is_some_and(|left| left > updated_at),
    };
    let rows = environment_agent_key::Entity::find()
        .filter(environment_agent_key::Column::EnvironmentId.eq(environment_id))
        .all(db)
        .await?;
    let agent_keys = CATALOG
        .iter()
        .map(|kind| SharedAgentKey {
            env_var: kind.env_var,
            label: kind.label,
            stored: rows.iter().find(|r| r.env_var == kind.env_var).map(|r| {
                stored(
                    &r.value_encrypted,
                    &key_aad(environment_id, &r.env_var),
                    &r.set_by,
                    r.updated_at,
                )
            }),
        })
        .collect();
    let git_login = environment_git_login::Entity::find_by_id(environment_id)
        .one(db)
        .await?
        .map(|r| SharedGitLogin {
            stored: stored(
                &r.token_encrypted,
                &Aad::EnvironmentGitLogin { environment_id },
                &r.set_by,
                r.updated_at,
            ),
            host: r.host,
            username: r.username,
        });
    Ok(Json(SharedAccessResponse {
        secret_key_available: crypto::key_available(),
        agent_keys,
        git_login,
    }))
}

/// Every change is recorded: it changes what runs in other people's workspaces.
fn audit(caller: &AuthUser, environment_id: i32, action: &str, what: &str) {
    tracing::info!(
        actor_id = caller.user.id,
        environment_id,
        action,
        what,
        "shared access updated"
    );
}

/// GET /api/environments/{id}/shared-access
pub async fn get(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
    Path(id): Path<i32>,
) -> Result<Json<SharedAccessResponse>, AppError> {
    caller.require("settings.read")?;
    build_response(&db, id).await
}

/// PUT /api/environments/{id}/shared-access/agent-keys/{env_var}
pub async fn put_agent_key(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
    Path((id, env_var)): Path<(i32, String)>,
    Json(body): Json<PutAgentKeyRequest>,
) -> Result<Json<SharedAccessResponse>, AppError> {
    caller.require("settings.write")?;
    let kind = agent_credentials::lookup(&env_var).ok_or_else(|| {
        AppError::BadRequestOwned(format!("unknown agent credential `{env_var}`"))
    })?;
    find(&db, id).await?;
    let value = agent_credentials::validate_value(&body.value)?;
    environment_agent_key::Entity::insert(environment_agent_key::ActiveModel {
        environment_id: Set(id),
        env_var: Set(kind.env_var.to_string()),
        value_encrypted: Set(crypto::encrypt(&value, &key_aad(id, kind.env_var))?),
        set_by: Set(caller.user.username.clone()),
        updated_at: Set(Utc::now()),
    })
    .on_conflict(
        OnConflict::columns([
            environment_agent_key::Column::EnvironmentId,
            environment_agent_key::Column::EnvVar,
        ])
        .update_columns([
            environment_agent_key::Column::ValueEncrypted,
            environment_agent_key::Column::SetBy,
            environment_agent_key::Column::UpdatedAt,
        ])
        .to_owned(),
    )
    .exec(&db)
    .await?;
    audit(&caller, id, "set", kind.env_var);
    build_response(&db, id).await
}

/// DELETE /api/environments/{id}/shared-access/agent-keys/{env_var}
pub async fn delete_agent_key(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
    Path((id, env_var)): Path<(i32, String)>,
) -> Result<Json<SharedAccessResponse>, AppError> {
    caller.require("settings.write")?;
    find(&db, id).await?;
    environment_agent_key::Entity::delete_by_id((id, env_var.clone()))
        .exec(&db)
        .await?;
    audit(&caller, id, "delete", &env_var);
    build_response(&db, id).await
}

/// PUT /api/environments/{id}/shared-access/git-login
pub async fn put_git_login(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
    Path(id): Path<i32>,
    Json(body): Json<PutGitLoginRequest>,
) -> Result<Json<SharedAccessResponse>, AppError> {
    caller.require("settings.write")?;
    let environment = find(&db, id).await?;
    let (host, username) = checked_git_login(&body.host, &body.username)?;
    let token = agent_credentials::validate_value(&body.token)?;
    let token_encrypted =
        crypto::encrypt(&token, &Aad::EnvironmentGitLogin { environment_id: id })?;

    // Before the write, for the reason `update_git_credential` gives.
    rotate_bundle_tokens_of(&db, &environment).await?;
    environment_git_login::Entity::insert(environment_git_login::ActiveModel {
        environment_id: Set(id),
        host: Set(host),
        username: Set(username),
        token_encrypted: Set(token_encrypted),
        set_by: Set(caller.user.username.clone()),
        updated_at: Set(Utc::now()),
    })
    .on_conflict(
        OnConflict::column(environment_git_login::Column::EnvironmentId)
            .update_columns([
                environment_git_login::Column::Host,
                environment_git_login::Column::Username,
                environment_git_login::Column::TokenEncrypted,
                environment_git_login::Column::SetBy,
                environment_git_login::Column::UpdatedAt,
            ])
            .to_owned(),
    )
    .exec(&db)
    .await?;
    audit(&caller, id, "set", "git login");
    build_response(&db, id).await
}

/// DELETE /api/environments/{id}/shared-access/git-login
pub async fn delete_git_login(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
    Path(id): Path<i32>,
) -> Result<Json<SharedAccessResponse>, AppError> {
    caller.require("settings.write")?;
    let environment = find(&db, id).await?;
    rotate_bundle_tokens_of(&db, &environment).await?;
    environment_git_login::Entity::delete_by_id(id)
        .exec(&db)
        .await?;
    audit(&caller, id, "delete", "git login");
    build_response(&db, id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::{git_credential, user};
    use crate::environments;
    use crate::shared_access::{agent_keys, git_login, person_leaves};
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine;
    use sea_orm::ActiveModelTrait;

    const KEY: &str = "ANTHROPIC_API_KEY";

    /// A plain test driving its own runtime, because the guard on the secret key
    /// must not be held across an await; see `crate::secrets`.
    fn with_db<F: std::future::Future<Output = ()>>(body: impl FnOnce(DatabaseConnection) -> F) {
        let _guard = crypto::guard_key_env();
        std::env::set_var("CITYHALL_SECRET_KEY", B64.encode([5u8; 32]));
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
                body(db).await
            });
    }

    async fn make_user(db: &DatabaseConnection, name: &str) -> user::Model {
        crate::service::create(db, name, None, &crate::auth::random_token(24), false, None)
            .await
            .unwrap()
    }

    fn caller(user: &user::Model, permissions: &[&str]) -> AuthUser {
        let permissions: Vec<String> = permissions.iter().map(|p| p.to_string()).collect();
        AuthUser {
            user: user.clone(),
            auth_method: crate::auth::SessionAuthMethod::Password,
            perms: crate::rbac::Perms::from_role(Some(&crate::entities::role::Model {
                id: 0,
                name: "t".to_string(),
                description: None,
                permissions: crate::rbac::encode(&permissions),
                is_system: false,
                created_at: Utc::now(),
            })),
        }
    }

    async fn save_key(db: &DatabaseConnection, by: &user::Model, id: i32) -> SharedAccessResponse {
        let body = PutAgentKeyRequest {
            value: "sk-shared".to_string(),
        };
        put_agent_key(
            State(db.clone()),
            caller(by, &["settings.write"]),
            Path((id, KEY.to_string())),
            Json(body),
        )
        .await
        .unwrap()
        .0
    }

    async fn save_login(db: &DatabaseConnection, by: &user::Model, id: i32) {
        let body = PutGitLoginRequest {
            host: "https://github.com/".to_string(),
            username: "acme-bot".to_string(),
            token: "shared-token".to_string(),
        };
        let caller = caller(by, &["settings.write"]);
        let _ = put_git_login(State(db.clone()), caller, Path(id), Json(body))
            .await
            .unwrap();
    }

    async fn bundle_token(db: &DatabaseConnection, user_id: i32) -> Option<String> {
        crate::workspaces::get_or_create(db, user_id)
            .await
            .unwrap()
            .bundle_token
    }

    #[test]
    fn a_saved_secret_names_its_author_and_is_never_returned() {
        with_db(|db| async move {
            let admin = make_user(&db, "nina").await;
            let id = environments::default(&db).await.unwrap().id;
            let saved = save_key(&db, &admin, id).await;
            save_login(&db, &admin, id).await;

            let key = saved.agent_keys.iter().find(|k| k.env_var == KEY).unwrap();
            let stored = key.stored.as_ref().unwrap();
            assert!(stored.usable && !stored.person_left);
            assert_eq!(stored.set_by, "nina");

            let shown = get(
                State(db.clone()),
                caller(&admin, &["settings.read"]),
                Path(id),
            )
            .await
            .unwrap()
            .0;
            let shown = serde_json::to_string(&shown).unwrap();
            assert!(shown.contains("acme-bot"));
            assert!(!shown.contains("sk-shared") && !shown.contains("shared-token"));
        });
    }

    #[test]
    fn only_those_who_may_change_settings_can_change_it() {
        with_db(|db| async move {
            let ann = make_user(&db, "ann").await;
            let id = environments::default(&db).await.unwrap().id;
            let reader = || caller(&ann, &["settings.read"]);
            let key = PutAgentKeyRequest {
                value: "x".to_string(),
            };
            let login = PutGitLoginRequest {
                host: "h".to_string(),
                username: "u".to_string(),
                token: "t".to_string(),
            };
            let at = || Path((id, KEY.to_string()));
            assert!(put_agent_key(State(db.clone()), reader(), at(), Json(key))
                .await
                .is_err());
            assert!(delete_agent_key(State(db.clone()), reader(), at())
                .await
                .is_err());
            assert!(
                put_git_login(State(db.clone()), reader(), Path(id), Json(login))
                    .await
                    .is_err()
            );
            assert!(delete_git_login(State(db.clone()), reader(), Path(id))
                .await
                .is_err());
            assert!(get(State(db.clone()), caller(&ann, &[]), Path(id))
                .await
                .is_err());
        });
    }

    /// A key must not reach people of another environment, and a copy of its
    /// ciphertext in their row must not work.
    #[test]
    fn another_environment_gets_nothing() {
        with_db(|db| async move {
            let admin = make_user(&db, "nina").await;
            let ann = make_user(&db, "ann").await;
            environments::assign_new(&db, ann.id, "", "").await;
            let default = environments::default(&db).await.unwrap().id;
            let other = environments::for_user_id(&db, ann.id).await.unwrap().id;
            let ann_before = bundle_token(&db, ann.id).await;
            let admin_before = bundle_token(&db, admin.id).await;
            save_key(&db, &admin, default).await;
            save_login(&db, &admin, default).await;

            assert_eq!(agent_keys(&db, default).await.unwrap().len(), 1);
            assert!(agent_keys(&db, other).await.unwrap().is_empty());
            assert!(git_login(&db, other).await.unwrap().is_none());
            // Only the people whose document now carries the login get new tokens.
            assert_eq!(bundle_token(&db, ann.id).await, ann_before);
            assert_ne!(bundle_token(&db, admin.id).await, admin_before);

            let mut moved = environment_agent_key::Entity::find_by_id((default, KEY.to_string()))
                .one(&db)
                .await
                .unwrap()
                .unwrap();
            moved.environment_id = other;
            environment_agent_key::ActiveModel::from(moved)
                .insert(&db)
                .await
                .unwrap();
            assert!(agent_keys(&db, other).await.unwrap().is_empty());
        });
    }

    #[test]
    fn the_shared_login_stands_in_for_a_missing_one() {
        with_db(|db| async move {
            let admin = make_user(&db, "nina").await;
            let id = environments::default(&db).await.unwrap().id;
            save_login(&db, &admin, id).await;
            let username =
                |git: &toml::Value| git["credential_username"].as_str().map(String::from);
            let table = || super::super::workspace_config::git_table(&db, &admin, id);
            let git = table().await.unwrap();
            assert_eq!(username(&git).as_deref(), Some("acme-bot"));
            assert_eq!(git["credential_token"].as_str(), Some("shared-token"));
            // Commits stay the person's.
            assert_eq!(git["user_name"].as_str(), Some("nina"));

            let aad = Aad::GitCredential { user_id: admin.id };
            git_credential::ActiveModel {
                user_id: Set(admin.id),
                host: Set("https://github.com".to_string()),
                username: Set("nina-gh".to_string()),
                token_encrypted: Set(crypto::encrypt("own-token", &aad).unwrap()),
                updated_at: Set(Utc::now()),
            }
            .insert(&db)
            .await
            .unwrap();
            let git = table().await.unwrap();
            assert_eq!(username(&git).as_deref(), Some("nina-gh"));
            assert_eq!(git["credential_token"].as_str(), Some("own-token"));
        });
    }

    #[test]
    fn the_admins_are_told_until_they_change_what_a_leaver_could_read() {
        with_db(|db| async move {
            let admin = make_user(&db, "nina").await;
            let ann = make_user(&db, "ann").await;
            let id = environments::default(&db).await.unwrap().id;
            let left = |r: &SharedAccessResponse| {
                let key = r.agent_keys.iter().find(|k| k.env_var == KEY).unwrap();
                key.stored.as_ref().unwrap().person_left
            };

            bundle_token(&db, ann.id).await; // Ann has a workspace.
            assert!(person_leaves(&db, &ann).await.unwrap().is_none());
            save_key(&db, &admin, id).await;
            // Nina has none, so nothing ever reached her.
            assert!(person_leaves(&db, &admin).await.unwrap().is_none());
            assert_eq!(person_leaves(&db, &ann).await.unwrap().unwrap().id, id);
            assert!(left(&build_response(&db, id).await.unwrap().0));
            assert!(!left(&save_key(&db, &admin, id).await));
        });
    }
}
