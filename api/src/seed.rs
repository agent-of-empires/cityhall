use std::env::VarError;
use std::ffi::OsString;
use std::path::Path;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    Set,
};

use crate::auth::random_token;
use crate::entities::{role, user};
use crate::environments;
use crate::error::AppError;
use crate::handlers::workspace_config::checked_bundle;
use crate::rbac;
use crate::service;

/// Path to a file holding the default environment's config bundle, e.g. a
/// mounted ConfigMap. Takes precedence over [`DEFAULT_BUNDLE_VAR`].
pub const DEFAULT_BUNDLE_FILE_VAR: &str = "CITYHALL_DEFAULT_BUNDLE_FILE";

/// The default environment's config bundle as an inline TOML string.
pub const DEFAULT_BUNDLE_VAR: &str = "CITYHALL_DEFAULT_BUNDLE";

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

/// Read the configured default bundle seed, if any. A configured file that
/// cannot be read is an error rather than an absent seed, so a broken mount
/// does not silently leave the old bundle in place.
pub fn default_bundle_seed() -> Result<Option<String>, AppError> {
    configured_seed(
        std::env::var_os(DEFAULT_BUNDLE_FILE_VAR),
        std::env::var(DEFAULT_BUNDLE_VAR),
    )
}

/// A non-empty file path takes precedence and keeps its exact bytes. An inline
/// variable that is set, even to an empty string, is a configured seed:
/// `checked_bundle` accepts an empty document to turn config provisioning off.
/// A non-UTF-8 inline value is a configuration error, not an absent seed.
fn configured_seed(
    file: Option<OsString>,
    inline: Result<String, VarError>,
) -> Result<Option<String>, AppError> {
    if let Some(path) = file.filter(|v| !v.is_empty()) {
        return read_seed_file(Path::new(&path)).map(Some);
    }
    match inline {
        Ok(value) => Ok(Some(value)),
        Err(VarError::NotPresent) => Ok(None),
        Err(VarError::NotUnicode(_)) => Err(AppError::BadRequestOwned(format!(
            "{DEFAULT_BUNDLE_VAR} is not valid UTF-8"
        ))),
    }
}

fn read_seed_file(path: &Path) -> Result<String, AppError> {
    std::fs::read_to_string(path).map_err(|e| {
        AppError::BadRequestOwned(format!(
            "{DEFAULT_BUNDLE_FILE_VAR} could not be read ({}): {e}",
            path.display()
        ))
    })
}

/// Validate `raw` and write it to the default environment's bundle when it
/// differs from what is stored. Only the bundle columns are touched, so the
/// name, agents and other fields are preserved. Returns whether it wrote.
pub async fn apply_default_bundle(db: &DatabaseConnection, raw: &str) -> Result<bool, AppError> {
    let bundle = checked_bundle(raw)
        .map_err(|e| AppError::BadRequestOwned(format!("invalid default bundle seed: {e}")))?;
    if environments::default(db).await?.bundle == bundle {
        return Ok(false);
    }
    environments::save_default_bundle(db, bundle).await?;
    Ok(true)
}

/// Apply the startup default bundle seed, if one is configured.
pub async fn ensure_default_bundle(db: &DatabaseConnection) -> Result<(), AppError> {
    let Some(raw) = default_bundle_seed()? else {
        return Ok(());
    };
    if apply_default_bundle(db, &raw).await? {
        tracing::info!("seeded the default environment bundle from configuration");
    }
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

    async fn member_keys(db: &DatabaseConnection) -> Vec<String> {
        let member = service::find_role_by_name(db, rbac::MEMBER_ROLE)
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&member.permissions).unwrap()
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

    const SEED_ONE: &str =
        "schema_version = 1\n[[projects]]\nname = \"web\"\nremote = \"https://example.com/web.git\"\n";
    const SEED_TWO: &str =
        "schema_version = 1\n[[projects]]\nname = \"api\"\nremote = \"https://example.com/api.git\"\n";

    #[tokio::test]
    async fn a_seed_creates_the_default_bundle_and_preserves_other_fields() {
        let db = setup().await;
        let before = environments::default(&db).await.unwrap();
        assert_eq!(before.bundle, "");
        assert_eq!(before.bundle_updated_at, None);
        environments::save_default_agents(&db, "claude,codex".to_string())
            .await
            .unwrap();

        assert!(apply_default_bundle(&db, SEED_ONE).await.unwrap());

        let after = environments::default(&db).await.unwrap();
        assert_eq!(after.bundle, SEED_ONE.trim());
        assert!(after.bundle_updated_at.is_some());
        assert_eq!(after.name, "Default");
        assert!(after.is_default);
        assert_eq!(after.agents, "claude,codex");
        assert_eq!(after.id, before.id);
    }

    #[tokio::test]
    async fn a_changed_seed_replaces_the_bundle_and_updates_the_timestamp() {
        use sea_orm::IntoActiveModel;

        let db = setup().await;
        assert!(apply_default_bundle(&db, SEED_ONE).await.unwrap());
        let mut active = environments::default(&db)
            .await
            .unwrap()
            .into_active_model();
        let old = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        active.bundle_updated_at = Set(Some(old));
        active.update(&db).await.unwrap();

        assert!(apply_default_bundle(&db, SEED_TWO).await.unwrap());

        let after = environments::default(&db).await.unwrap();
        assert_eq!(after.bundle, SEED_TWO.trim());
        assert!(after.bundle_updated_at.unwrap() > old);
    }

    #[test]
    fn an_explicitly_empty_inline_seed_is_configured() {
        assert_eq!(
            configured_seed(None, Ok(String::new())).unwrap(),
            Some(String::new())
        );
        assert_eq!(
            configured_seed(None, Err(VarError::NotPresent)).unwrap(),
            None
        );
        assert_eq!(
            configured_seed(Some(OsString::new()), Ok(SEED_ONE.to_string())).unwrap(),
            Some(SEED_ONE.to_string())
        );
    }

    #[test]
    fn non_unicode_inline_configuration_is_an_error() {
        let error =
            configured_seed(None, Err(VarError::NotUnicode(OsString::from("x")))).unwrap_err();
        assert!(error.to_string().contains(DEFAULT_BUNDLE_VAR));
    }

    #[tokio::test]
    async fn an_empty_seed_clears_the_stored_bundle() {
        let db = setup().await;
        assert!(apply_default_bundle(&db, SEED_ONE).await.unwrap());

        assert!(apply_default_bundle(&db, "").await.unwrap());

        let after = environments::default(&db).await.unwrap();
        assert_eq!(after.bundle, "");
        assert!(after.bundle_updated_at.is_some());
    }

    #[tokio::test]
    async fn an_unchanged_seed_is_a_no_op() {
        let db = setup().await;
        assert!(apply_default_bundle(&db, SEED_ONE).await.unwrap());
        let before = environments::default(&db).await.unwrap();

        assert!(!apply_default_bundle(&db, &format!("  {SEED_ONE}\n"))
            .await
            .unwrap());

        assert_eq!(environments::default(&db).await.unwrap(), before);
    }

    #[tokio::test]
    async fn an_invalid_seed_fails_and_leaves_the_default_alone() {
        let db = setup().await;
        assert!(apply_default_bundle(&db, SEED_ONE).await.unwrap());
        let before = environments::default(&db).await.unwrap();

        let error = apply_default_bundle(&db, "schema_version = 1\n[git]\n")
            .await
            .unwrap_err();

        assert!(error.to_string().contains("invalid default bundle seed"));
        assert_eq!(environments::default(&db).await.unwrap(), before);
    }

    #[test]
    fn a_seed_file_is_read_and_a_missing_one_is_an_error() {
        let path = std::env::temp_dir().join(format!(
            "cityhall-default-bundle-seed-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, SEED_ONE).unwrap();
        assert_eq!(read_seed_file(&path).unwrap(), SEED_ONE);
        std::fs::remove_file(&path).unwrap();
        let error = read_seed_file(&path).unwrap_err();
        assert!(error.to_string().contains(DEFAULT_BUNDLE_FILE_VAR));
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
