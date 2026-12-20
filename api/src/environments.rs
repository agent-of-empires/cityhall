//! Environments: the named sets of configuration workspaces are provisioned
//! with. Every install has one default environment, created by the migration,
//! and a person without their own choice uses it.

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, EntityTrait, IntoActiveModel,
    QueryFilter, QuerySelect, Set,
};

use crate::entities::{environment, user};
use crate::error::AppError;

/// The default environment.
pub async fn default(db: &impl ConnectionTrait) -> Result<environment::Model, AppError> {
    environment::Entity::find()
        .filter(environment::Column::IsDefault.eq(true))
        .one(db)
        .await?
        .ok_or(AppError::Internal("the default environment is missing"))
}

/// The environment `user`'s workspace is provisioned with.
///
/// An assignment to an environment that no longer exists is an error rather
/// than a fall back to the default: the two may be meant for different people.
pub async fn for_user(
    db: &impl ConnectionTrait,
    user: &user::Model,
) -> Result<environment::Model, AppError> {
    let Some(id) = user.environment_id else {
        return default(db).await;
    };
    environment::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(AppError::Internal("the user's environment is missing"))
}

/// [`for_user`], for callers that hold only the id.
pub async fn for_user_id(
    db: &impl ConnectionTrait,
    user_id: i32,
) -> Result<environment::Model, AppError> {
    let user = user::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound("user not found"))?;
    for_user(db, &user).await
}

/// Ids of the people who use `environment`.
pub async fn people(
    db: &impl ConnectionTrait,
    environment: &environment::Model,
) -> Result<Vec<i32>, AppError> {
    let mut uses_it = Condition::any().add(user::Column::EnvironmentId.eq(environment.id));
    if environment.is_default {
        uses_it = uses_it.add(user::Column::EnvironmentId.is_null());
    }
    Ok(user::Entity::find()
        .select_only()
        .column(user::Column::Id)
        .filter(uses_it)
        .into_tuple()
        .all(db)
        .await?)
}

/// Replace the default environment's config bundle. Writes only the bundle's
/// own columns, so a concurrent change of the agents is not undone.
pub async fn save_default_bundle(
    db: &impl ConnectionTrait,
    bundle: String,
) -> Result<environment::Model, AppError> {
    let mut active = default(db).await?.into_active_model();
    active.bundle = Set(bundle);
    active.bundle_updated_at = Set(Some(Utc::now()));
    Ok(active.update(db).await?)
}

/// Replace the default environment's agents, already canonical.
pub async fn save_default_agents(
    db: &impl ConnectionTrait,
    agents: String,
) -> Result<(), AppError> {
    let mut active = default(db).await?.into_active_model();
    active.agents = Set(agents);
    active.update(db).await?;
    Ok(())
}

/// Give `user_id` an environment of their own.
#[cfg(test)]
pub async fn assign_new(
    db: &sea_orm::DatabaseConnection,
    user_id: i32,
    bundle: &str,
    agents: &str,
) {
    let env = environment::ActiveModel {
        name: Set(format!("env-{user_id}")),
        is_default: Set(false),
        bundle: Set(bundle.to_string()),
        bundle_updated_at: Set(None),
        agents: Set(agents.to_string()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    user::ActiveModel {
        id: Set(user_id),
        environment_id: Set(Some(env.id)),
        ..Default::default()
    }
    .update(db)
    .await
    .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migration::Migrator;
    use sea_orm::{ConnectOptions, Database, DatabaseConnection};
    use sea_orm_migration::MigratorTrait;

    /// Migrations that ran before environments existed.
    const BEFORE: u32 = 21;

    async fn connect() -> DatabaseConnection {
        let mut opts = ConnectOptions::new("sqlite::memory:");
        opts.max_connections(1);
        Database::connect(opts).await.unwrap()
    }

    /// The upgrade an existing install goes through: what its admin saved
    /// becomes Default, and the people it already has use it.
    #[tokio::test]
    async fn the_upgrade_turns_the_stored_setup_into_default() {
        let db = connect().await;
        Migrator::up(&db, Some(BEFORE)).await.unwrap();
        for sql in [
            "INSERT INTO workspace_config (id, bundle, updated_at) \
             VALUES (1, 'schema_version = 1', '2026-01-02T03:04:05+00:00')",
            "INSERT INTO workspace_settings (id, updated_at, agents) \
             VALUES (1, '2026-01-02T03:04:05+00:00', 'claude,codex')",
            "INSERT INTO users (username, password_hash, must_change_password, created_at) \
             VALUES ('ann', 'x', FALSE, '2026-01-02T03:04:05+00:00')",
        ] {
            db.execute_unprepared(sql).await.unwrap();
        }

        Migrator::up(&db, None).await.unwrap();

        let env = default(&db).await.unwrap();
        assert_eq!(env.name, "Default");
        assert_eq!(env.bundle, "schema_version = 1");
        assert_eq!(env.agents, "claude,codex");
        assert_eq!(
            env.bundle_updated_at.unwrap().to_rfc3339(),
            "2026-01-02T03:04:05+00:00"
        );
        let ann = user::Entity::find().one(&db).await.unwrap().unwrap();
        assert_eq!(for_user(&db, &ann).await.unwrap(), env);
    }

    /// An install that never saved either form has no rows to copy, and still
    /// needs a default environment to serve and to edit.
    #[tokio::test]
    async fn an_install_without_a_stored_setup_gets_an_empty_default() {
        let db = connect().await;
        Migrator::up(&db, None).await.unwrap();
        let env = default(&db).await.unwrap();
        assert_eq!((env.bundle.as_str(), env.agents.as_str()), ("", ""));
        assert_eq!(env.bundle_updated_at, None);
    }

    /// Falling back would hand a person a setup meant for others.
    #[tokio::test]
    async fn an_assignment_to_a_missing_environment_is_an_error() {
        let db = connect().await;
        Migrator::up(&db, None).await.unwrap();
        let mut ann = crate::service::create(&db, "ann", None, "pw", false, None)
            .await
            .unwrap();
        ann.environment_id = Some(999);
        assert!(for_user(&db, &ann).await.is_err());
    }
}
