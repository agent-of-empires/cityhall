//! The agent keys and the git login an environment shares with everybody in it.
//!
//! They reach a workspace the way a person's own do, and a person's own win.
//! Whoever works in such a workspace can read them, so what CityHall can do is
//! say so, record who set one, and remember when somebody who could read them
//! left.

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, IntoActiveModel,
    PaginatorTrait, QueryFilter, Set,
};

use crate::agent_credentials;
use crate::crypto::{self, Aad, Secret};
use crate::entities::{environment, environment_agent_key, environment_git_login, user, workspace};
use crate::error::AppError;

pub struct GitLogin {
    pub host: String,
    pub username: String,
    pub token: Secret,
}

pub fn key_aad(environment_id: i32, env_var: &str) -> Aad {
    Aad::EnvironmentAgentKey {
        environment_id,
        env_var: env_var.to_string(),
    }
}

/// The environment's keys, as variable and value. One that no longer decrypts is
/// left out, like a person's own: it must not cost anyone their workspace.
pub async fn agent_keys(
    db: &DatabaseConnection,
    environment_id: i32,
) -> Result<Vec<(String, Secret)>, AppError> {
    let rows = environment_agent_key::Entity::find()
        .filter(environment_agent_key::Column::EnvironmentId.eq(environment_id))
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .filter(|row| agent_credentials::lookup(&row.env_var).is_some())
        .filter_map(|row| {
            match crypto::decrypt(&row.value_encrypted, &key_aad(environment_id, &row.env_var)) {
                Ok(value) => Some((row.env_var, Secret::new(value))),
                Err(e) => {
                    tracing::warn!(
                        environment_id,
                        env_var = %row.env_var,
                        "shared agent key could not be decrypted, leaving it out: {e}"
                    );
                    None
                }
            }
        })
        .collect())
}

/// The environment's git login, or `None` when it has none that decrypts.
pub async fn git_login(
    db: &DatabaseConnection,
    environment_id: i32,
) -> Result<Option<GitLogin>, AppError> {
    let Some(row) = environment_git_login::Entity::find_by_id(environment_id)
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    match crypto::decrypt(
        &row.token_encrypted,
        &Aad::EnvironmentGitLogin { environment_id },
    ) {
        Ok(token) => Ok(Some(GitLogin {
            host: row.host,
            username: row.username,
            token: Secret::new(token),
        })),
        Err(e) => {
            tracing::warn!(
                environment_id,
                "shared git login could not be decrypted, leaving it out: {e}"
            );
            Ok(None)
        }
    }
}

/// `leaving` is about to lose their environment. When they could read shared
/// access there, remember the moment, so that the admins are told to change it,
/// and return the environment.
///
/// Somebody who never had a workspace never received anything.
pub async fn person_leaves(
    db: &DatabaseConnection,
    leaving: &user::Model,
) -> Result<Option<environment::Model>, AppError> {
    if workspace::Entity::find_by_id(leaving.id)
        .one(db)
        .await?
        .is_none()
    {
        return Ok(None);
    }
    let find = environment::Entity::find();
    let Some(env) = match leaving.environment_id {
        Some(id) => find.filter(environment::Column::Id.eq(id)),
        None => find.filter(environment::Column::IsDefault.eq(true)),
    }
    .one(db)
    .await?
    else {
        return Ok(None);
    };
    let keys = environment_agent_key::Entity::find()
        .filter(environment_agent_key::Column::EnvironmentId.eq(env.id))
        .count(db)
        .await?;
    let login = environment_git_login::Entity::find_by_id(env.id)
        .one(db)
        .await?;
    if keys == 0 && login.is_none() {
        return Ok(None);
    }
    let mut active = env.into_active_model();
    active.person_left_at = Set(Some(Utc::now()));
    Ok(Some(active.update(db).await?))
}
