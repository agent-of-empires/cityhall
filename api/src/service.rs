//! User operations shared by the HTTP handlers and the CLI.

use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
    TransactionTrait,
};

use crate::auth::{hash_password, random_token};
use crate::entities::{auth_settings, role, user};
use crate::error::AppError;

pub async fn find_by_username(
    db: &DatabaseConnection,
    username: &str,
) -> Result<Option<user::Model>, AppError> {
    Ok(user::Entity::find()
        .filter(user::Column::Username.eq(username))
        .one(db)
        .await?)
}

pub async fn find_by_email(
    db: &DatabaseConnection,
    email: &str,
) -> Result<Option<user::Model>, AppError> {
    Ok(user::Entity::find()
        .filter(user::Column::Email.eq(email))
        .one(db)
        .await?)
}

pub async fn list(db: &DatabaseConnection) -> Result<Vec<user::Model>, AppError> {
    Ok(user::Entity::find()
        .order_by_asc(user::Column::Id)
        .all(db)
        .await?)
}

pub async fn create(
    db: &DatabaseConnection,
    username: &str,
    email: Option<String>,
    password: &str,
    must_change_password: bool,
    role_id: Option<i32>,
) -> Result<user::Model, AppError> {
    create_in(
        db,
        username,
        email,
        password,
        must_change_password,
        role_id,
        None,
    )
    .await
}

/// [`create`], with the environment the user starts in; `None` is the default.
pub async fn create_in(
    db: &DatabaseConnection,
    username: &str,
    email: Option<String>,
    password: &str,
    must_change_password: bool,
    role_id: Option<i32>,
    environment_id: Option<i32>,
) -> Result<user::Model, AppError> {
    if username.trim().is_empty() {
        return Err(AppError::BadRequest("username is required"));
    }
    if password.is_empty() {
        return Err(AppError::BadRequest("password is required"));
    }
    if find_by_username(db, username).await?.is_some() {
        return Err(AppError::Conflict("username already exists"));
    }
    let model = user::ActiveModel {
        username: Set(username.to_string()),
        email: Set(email),
        password_hash: Set(hash_password(password)?),
        must_change_password: Set(must_change_password),
        created_at: Set(chrono::Utc::now()),
        role_id: Set(role_id),
        environment_id: Set(environment_id),
        ..Default::default()
    }
    .insert(db)
    .await?;
    Ok(model)
}

pub async fn find_by_oidc_subject(
    db: &DatabaseConnection,
    subject: &str,
) -> Result<Option<user::Model>, AppError> {
    Ok(user::Entity::find()
        .filter(user::Column::OidcSubject.eq(subject))
        .one(db)
        .await?)
}

/// Provision a local account for an OIDC identity. The password is a random,
/// unusable value (the user authenticates via SSO), so password login fails
/// until they set one through the reset flow.
pub async fn create_sso_user(
    db: &DatabaseConnection,
    username: &str,
    email: &str,
    role_id: i32,
    oidc_subject: &str,
) -> Result<user::Model, AppError> {
    let model = user::ActiveModel {
        username: Set(username.to_string()),
        email: Set(Some(email.to_string())),
        password_hash: Set(hash_password(&random_token(32))?),
        must_change_password: Set(false),
        created_at: Set(chrono::Utc::now()),
        role_id: Set(Some(role_id)),
        oidc_subject: Set(Some(oidc_subject.to_string())),
        ..Default::default()
    };
    let txn = db.begin().await?;
    crate::auth::ensure_role_allowed_in_txn(&txn, role_id).await?;
    let model = model.insert(&txn).await?;
    txn.commit().await?;
    Ok(model)
}

/// Create a self-signup account: password set, but unverified until the user
/// confirms their email (they cannot log in meanwhile).
pub async fn create_signup_user(
    db: &DatabaseConnection,
    username: &str,
    email: &str,
    password: &str,
    role_id: i32,
) -> Result<user::Model, AppError> {
    if password.is_empty() {
        return Err(AppError::BadRequest("password is required"));
    }
    let model = user::ActiveModel {
        username: Set(username.to_string()),
        email: Set(Some(email.to_string())),
        password_hash: Set(hash_password(password)?),
        must_change_password: Set(false),
        created_at: Set(chrono::Utc::now()),
        role_id: Set(Some(role_id)),
        email_verified: Set(false),
        ..Default::default()
    }
    .insert(db)
    .await?;
    Ok(model)
}

pub async fn find_auth_settings(
    db: &DatabaseConnection,
) -> Result<Option<auth_settings::Model>, AppError> {
    Ok(auth_settings::Entity::find_by_id(1).one(db).await?)
}

/// Whether self-signup is enabled (false when unset).
pub async fn signup_enabled(db: &DatabaseConnection) -> Result<bool, AppError> {
    Ok(find_auth_settings(db)
        .await?
        .map(|s| s.signup_enabled)
        .unwrap_or(false))
}

/// The role id assigned to new external accounts (password signup and SSO
/// first-login): the configured signup role, else the `member` role.
pub async fn signup_role_id(db: &DatabaseConnection) -> Result<i32, AppError> {
    match find_auth_settings(db)
        .await?
        .and_then(|s| s.signup_default_role_id)
    {
        Some(id) => find_role_by_id(db, id)
            .await?
            .map(|r| r.id)
            .ok_or(AppError::Internal("configured signup role missing")),
        None => find_role_by_name(db, crate::rbac::MEMBER_ROLE)
            .await?
            .map(|r| r.id)
            .ok_or(AppError::Internal("default role missing")),
    }
}

pub async fn find_role_by_name(
    db: &DatabaseConnection,
    name: &str,
) -> Result<Option<role::Model>, AppError> {
    Ok(role::Entity::find()
        .filter(role::Column::Name.eq(name))
        .one(db)
        .await?)
}

pub async fn find_role_by_id(
    db: &DatabaseConnection,
    id: i32,
) -> Result<Option<role::Model>, AppError> {
    Ok(role::Entity::find_by_id(id).one(db).await?)
}

pub async fn set_password(
    db: &DatabaseConnection,
    user: user::Model,
    new_password: &str,
    must_change_password: bool,
) -> Result<user::Model, AppError> {
    if new_password.is_empty() {
        return Err(AppError::BadRequest("password is required"));
    }
    let mut active: user::ActiveModel = user.into();
    active.password_hash = Set(hash_password(new_password)?);
    active.must_change_password = Set(must_change_password);
    Ok(active.update(db).await?)
}

pub async fn delete_by_username(db: &DatabaseConnection, username: &str) -> Result<(), AppError> {
    let user = find_by_username(db, username)
        .await?
        .ok_or(AppError::NotFound("user not found"))?;
    user::Entity::delete_by_id(user.id).exec(db).await?;
    Ok(())
}
