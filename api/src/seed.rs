use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    Set,
};

use crate::auth::random_token;
use crate::entities::{role, user};
use crate::error::AppError;
use crate::rbac;
use crate::service;

/// Create the built-in roles if missing, then backfill any user without a role
/// to `admin`. Pre-RBAC every logged-in user could do everything, so existing
/// accounts keep that access. Safe to run on every startup.
pub async fn ensure_roles(db: &DatabaseConnection) -> Result<(), AppError> {
    for (name, description, keys) in rbac::system_roles() {
        if service::find_role_by_name(db, name).await?.is_none() {
            let keys: Vec<String> = keys.into_iter().map(String::from).collect();
            role::ActiveModel {
                name: Set(name.to_string()),
                description: Set(Some(description.to_string())),
                permissions: Set(rbac::encode(&keys)),
                is_system: Set(true),
                created_at: Set(chrono::Utc::now()),
                ..Default::default()
            }
            .insert(db)
            .await?;
        }
    }

    // Existing installs seeded `member` before workspaces existed; grant the
    // new default-member key in place so workspaces work out of the box.
    // Only the system member role is touched, never operator-created roles.
    if let Some(member) = service::find_role_by_name(db, rbac::MEMBER_ROLE).await? {
        if member.is_system {
            let mut keys: Vec<String> =
                serde_json::from_str(&member.permissions).unwrap_or_default();
            if !keys.iter().any(|k| k == "workspaces.use") {
                keys.push("workspaces.use".to_string());
                let mut active: role::ActiveModel = member.into();
                active.permissions = Set(rbac::encode(&keys));
                active.update(db).await?;
            }
        }
    }

    let admin = service::find_role_by_name(db, rbac::ADMIN_ROLE)
        .await?
        .ok_or(AppError::Internal("admin role missing after seeding"))?;
    user::Entity::update_many()
        .col_expr(user::Column::RoleId, admin.id.into())
        .filter(user::Column::RoleId.is_null())
        .exec(db)
        .await?;
    Ok(())
}

/// On an empty users table, create the default `admin` account with a random
/// password that must be changed on first login. The password is logged once
/// (there is no other way to recover it).
pub async fn ensure_admin(db: &DatabaseConnection) -> Result<(), AppError> {
    if user::Entity::find().count(db).await? > 0 {
        return Ok(());
    }
    let admin_role = service::find_role_by_name(db, rbac::ADMIN_ROLE)
        .await?
        .ok_or(AppError::Internal("admin role missing after seeding"))?;
    let password = random_token(24);
    service::create(db, "admin", None, &password, true, Some(admin_role.id)).await?;
    tracing::warn!(
        "seeded initial admin user | username: admin | password: {password} | change it on first login"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migration::Migrator;
    use sea_orm::Database;
    use sea_orm_migration::MigratorTrait;

    async fn setup() -> DatabaseConnection {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        Migrator::up(&db, None).await.unwrap();
        db
    }

    async fn role_keys(db: &DatabaseConnection, name: &str) -> Vec<String> {
        let role = service::find_role_by_name(db, name).await.unwrap().unwrap();
        serde_json::from_str(&role.permissions).unwrap()
    }

    async fn member_keys(db: &DatabaseConnection) -> Vec<String> {
        role_keys(db, rbac::MEMBER_ROLE).await
    }

    #[tokio::test]
    async fn a_fresh_install_seeds_member_with_full_mode() {
        let db = setup().await;
        ensure_roles(&db).await.unwrap();
        assert!(member_keys(&db)
            .await
            .iter()
            .any(|k| k == "workspaces.full"));
    }

    #[tokio::test]
    async fn a_fresh_install_seeds_the_least_privilege_triager_role() {
        let db = setup().await;
        ensure_roles(&db).await.unwrap();
        assert_eq!(
            role_keys(&db, rbac::TRIAGER_ROLE).await,
            vec!["workspaces.use", "workspaces.full"]
        );
        let role = service::find_role_by_name(&db, rbac::TRIAGER_ROLE)
            .await
            .unwrap()
            .unwrap();
        assert!(role.is_system);
    }

    /// Existing installs stay in Composer mode until an admin adds the key.
    #[tokio::test]
    async fn an_existing_member_role_is_not_backfilled_with_full_mode() {
        let db = setup().await;
        let before = vec!["users.read".to_string(), "workspaces.use".to_string()];
        role::ActiveModel {
            name: Set(rbac::MEMBER_ROLE.to_string()),
            description: Set(Some("Basic access".to_string())),
            permissions: Set(rbac::encode(&before)),
            is_system: Set(true),
            created_at: Set(chrono::Utc::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        ensure_roles(&db).await.unwrap();
        assert_eq!(member_keys(&db).await, before);
    }
}
