use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use serde::{Deserialize, Serialize};

use crate::auth::{
    create_reset_token, hash_password, random_token, AuthUser, SETUP_TOKEN_TTL_HOURS,
};
use crate::entities::{environment, user};
use crate::error::AppError;
use crate::rbac;
use crate::{environments, mailer, service, shared_access, workspaces};

#[derive(Deserialize)]
pub struct CreateUserRequest {
    pub username: String,
    pub email: Option<String>,
    /// Omitted or empty generates a random password (returned once), unless
    /// `send_setup_email` is set.
    #[serde(default)]
    pub password: Option<String>,
    /// When true, email the user a setup link instead of setting a password.
    #[serde(default)]
    pub send_setup_email: bool,
    /// Role to assign; defaults to the `member` role when omitted.
    #[serde(default)]
    pub role_id: Option<i32>,
    /// Environment to start in; the default one when omitted.
    #[serde(default)]
    pub environment_id: Option<i32>,
}

/// The created user, plus the generated password when one was generated (so the
/// admin can hand it over). Never set when a setup email was sent.
#[derive(Serialize)]
pub struct CreateUserResponse {
    #[serde(flatten)]
    pub user: user::Model,
    pub generated_password: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateUserRequest {
    pub username: Option<String>,
    pub email: Option<String>,
    pub password: Option<String>,
    pub role_id: Option<i32>,
    pub environment_id: Option<i32>,
}

/// An environment whose shared access somebody could read who no longer belongs
/// to it.
#[derive(Serialize)]
pub struct ExposedEnvironment {
    pub id: i32,
    pub name: String,
}

impl From<environment::Model> for ExposedEnvironment {
    fn from(env: environment::Model) -> Self {
        Self {
            id: env.id,
            name: env.name,
        }
    }
}

#[derive(Serialize)]
pub struct UpdateUserResponse {
    #[serde(flatten)]
    pub user: user::Model,
    /// Set when the change moved them out of an environment with shared access.
    pub change_shared_access: Option<ExposedEnvironment>,
}

#[derive(Serialize)]
pub struct DeleteUserResponse {
    pub deleted: bool,
    pub change_shared_access: Option<ExposedEnvironment>,
}

/// The environment a request names.
async fn requested_environment(
    db: &DatabaseConnection,
    id: i32,
) -> Result<environment::Model, AppError> {
    environment::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(AppError::BadRequest("unknown environment"))
}

/// How an environment is stored on a person: the default one as no choice, like
/// for everybody who never had one.
fn stored_choice(env: &environment::Model) -> Option<i32> {
    (!env.is_default).then_some(env.id)
}

/// Resolve the role id to assign at creation: the requested role if valid, else
/// the default `member` role.
async fn resolve_create_role(
    db: &DatabaseConnection,
    role_id: Option<i32>,
) -> Result<i32, AppError> {
    match role_id {
        Some(id) => service::find_role_by_id(db, id)
            .await?
            .map(|r| r.id)
            .ok_or(AppError::BadRequest("unknown role")),
        None => service::find_role_by_name(db, rbac::MEMBER_ROLE)
            .await?
            .map(|r| r.id)
            .ok_or(AppError::Internal("default role missing")),
    }
}

pub async fn list(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
) -> Result<Json<Vec<user::Model>>, AppError> {
    caller.require("users.read")?;
    Ok(Json(service::list(&db).await?))
}

pub async fn get(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
    Path(id): Path<i32>,
) -> Result<Json<user::Model>, AppError> {
    caller.require("users.read")?;
    let user = user::Entity::find_by_id(id)
        .one(&db)
        .await?
        .ok_or(AppError::NotFound("user not found"))?;
    Ok(Json(user))
}

pub async fn create(
    State(db): State<DatabaseConnection>,
    headers: HeaderMap,
    caller: AuthUser,
    Json(body): Json<CreateUserRequest>,
) -> Result<Json<CreateUserResponse>, AppError> {
    caller.require("users.write")?;
    let email = body.email.filter(|e| !e.trim().is_empty());
    let role_id = resolve_create_role(&db, body.role_id).await?;

    let environment = match body.environment_id {
        Some(id) => requested_environment(&db, id).await?,
        None => environments::default(&db).await?,
    };

    let invite = if body.send_setup_email {
        let address = email.clone().ok_or(AppError::BadRequest(
            "an email address is required to send a setup email",
        ))?;
        let (cfg, _) = mailer::resolve(&db).await?.ok_or(AppError::BadRequest(
            "SMTP is not configured; cannot send a setup email",
        ))?;
        Some((address, cfg))
    } else {
        None
    };
    // Invited people choose their own password, so theirs is random and unknown.
    let given = body.password.filter(|p| !p.is_empty() && invite.is_none());
    let generated = given.is_none().then(|| random_token(16));
    let user = service::create_in(
        &db,
        &body.username,
        email,
        given.as_ref().or(generated.as_ref()).map_or("", |p| p),
        generated.is_some(),
        Some(role_id),
        stored_choice(&environment),
    )
    .await?;

    let Some((address, cfg)) = invite else {
        return Ok(Json(CreateUserResponse {
            user,
            generated_password: generated,
        }));
    };
    let token = create_reset_token(&db, user.id, SETUP_TOKEN_TTL_HOURS).await?;
    let sent = mailer::send_invite(
        &cfg,
        &address,
        &mailer::Invite {
            sender: &caller.user.username,
            username: &user.username,
            environment: &environment.name,
            link: &format!(
                "{}/reset-password?token={token}&welcome=1",
                mailer::base_url(&headers)
            ),
            valid_hours: SETUP_TOKEN_TTL_HOURS,
        },
    )
    .await;
    if let Err(e) = sent {
        // So that a retry is clean.
        tracing::warn!("setup email failed, rolling back user: {e}");
        user::Entity::delete_by_id(user.id).exec(&db).await?;
        return Err(AppError::Internal("failed to send setup email"));
    }
    Ok(Json(CreateUserResponse {
        user,
        generated_password: None,
    }))
}

pub async fn update(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
    Path(id): Path<i32>,
    Json(body): Json<UpdateUserRequest>,
) -> Result<Json<UpdateUserResponse>, AppError> {
    caller.require("users.write")?;
    let existing = user::Entity::find_by_id(id)
        .one(&db)
        .await?
        .ok_or(AppError::NotFound("user not found"))?;

    let mut active: user::ActiveModel = existing.clone().into();

    if let Some(username) = body.username {
        if username.trim().is_empty() {
            return Err(AppError::BadRequest("username cannot be empty"));
        }
        // Reject a rename that collides with a different user.
        if let Some(other) = user::Entity::find()
            .filter(user::Column::Username.eq(&username))
            .one(&db)
            .await?
        {
            if other.id != id {
                return Err(AppError::Conflict("username already exists"));
            }
        }
        active.username = Set(username);
    }
    if let Some(email) = body.email {
        active.email = Set(Some(email));
    }
    if let Some(password) = body.password {
        if password.is_empty() {
            return Err(AppError::BadRequest("password cannot be empty"));
        }
        active.password_hash = Set(hash_password(&password)?);
    }
    if let Some(role_id) = body.role_id {
        // Validate the role exists before assigning it.
        service::find_role_by_id(&db, role_id)
            .await?
            .ok_or(AppError::BadRequest("unknown role"))?;
        active.role_id = Set(Some(role_id));
    }

    let mut exposed = None;
    if let Some(id) = body.environment_id {
        let choice = stored_choice(&requested_environment(&db, id).await?);
        if choice != existing.environment_id {
            exposed = shared_access::person_leaves(&db, &existing).await?;
            // Their bundle token now opens the new environment's shared login, so
            // a copy of the old one must not.
            workspaces::rotate_bundle_token(&db, existing.id).await?;
            active.environment_id = Set(choice);
        }
    }

    Ok(Json(UpdateUserResponse {
        user: active.update(&db).await?,
        change_shared_access: exposed.map(Into::into),
    }))
}

pub async fn delete(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
    Path(id): Path<i32>,
) -> Result<Json<DeleteUserResponse>, AppError> {
    caller.require("users.write")?;
    if caller.user.id == id {
        return Err(AppError::BadRequest("cannot delete your own account"));
    }
    let leaving = user::Entity::find_by_id(id)
        .one(&db)
        .await?
        .ok_or(AppError::NotFound("user not found"))?;
    // First, because afterwards nothing says which environment they were in.
    let exposed = shared_access::person_leaves(&db, &leaving).await?;
    user::Entity::delete_by_id(id).exec(&db).await?;
    Ok(Json(DeleteUserResponse {
        deleted: true,
        change_shared_access: exposed.map(Into::into),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::{role, workspace};
    use crate::migration::Migrator;
    use sea_orm::{ConnectOptions, Database};
    use sea_orm_migration::MigratorTrait;

    async fn setup() -> DatabaseConnection {
        let mut opts = ConnectOptions::new("sqlite::memory:");
        opts.max_connections(1);
        let db = Database::connect(opts).await.unwrap();
        Migrator::up(&db, None).await.unwrap();
        role::ActiveModel {
            name: Set(rbac::MEMBER_ROLE.to_string()),
            description: Set(None),
            permissions: Set(rbac::encode(&["workspaces.use".to_string()])),
            is_system: Set(true),
            created_at: Set(chrono::Utc::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        db
    }

    async fn admin(db: &DatabaseConnection) -> AuthUser {
        let user = match service::find_by_username(db, "nina").await.unwrap() {
            Some(user) => user,
            None => service::create(db, "nina", None, &random_token(24), false, None)
                .await
                .unwrap(),
        };
        AuthUser {
            user,
            auth_method: crate::auth::SessionAuthMethod::Password,
            perms: rbac::Perms::from_role(Some(&role::Model {
                id: 0,
                name: "t".to_string(),
                description: None,
                permissions: rbac::encode(&["users.write".to_string()]),
                is_system: false,
                created_at: chrono::Utc::now(),
            })),
        }
    }

    async fn team(db: &DatabaseConnection, name: &str) -> i32 {
        environment::ActiveModel {
            name: Set(name.to_string()),
            is_default: Set(false),
            bundle: Set(String::new()),
            agents: Set(String::new()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap()
        .id
    }

    fn new_user(username: &str, environment_id: Option<i32>) -> CreateUserRequest {
        CreateUserRequest {
            username: username.to_string(),
            email: None,
            password: None,
            send_setup_email: false,
            role_id: None,
            environment_id,
        }
    }

    async fn add(
        db: &DatabaseConnection,
        body: CreateUserRequest,
    ) -> Result<CreateUserResponse, AppError> {
        let caller = admin(db).await;
        let created = create(State(db.clone()), HeaderMap::new(), caller, Json(body)).await?;
        Ok(created.0)
    }

    async fn move_to(
        db: &DatabaseConnection,
        user_id: i32,
        environment_id: i32,
    ) -> Result<UpdateUserResponse, AppError> {
        let body = UpdateUserRequest {
            username: None,
            email: None,
            password: None,
            role_id: None,
            environment_id: Some(environment_id),
        };
        let caller = admin(db).await;
        Ok(update(State(db.clone()), caller, Path(user_id), Json(body))
            .await?
            .0)
    }

    #[tokio::test]
    async fn a_new_person_starts_in_the_chosen_environment() {
        let db = setup().await;
        let default = environments::default(&db).await.unwrap().id;
        let backend = team(&db, "Backend team").await;

        let lee = add(&db, new_user("lee", Some(backend))).await.unwrap();
        assert_eq!(lee.user.environment_id, Some(backend));
        assert!(lee.user.must_change_password && lee.generated_password.is_some());
        // Naming the default one is the same as naming none.
        let kim = add(&db, new_user("kim", Some(default))).await.unwrap();
        assert_eq!(kim.user.environment_id, None);
        assert!(add(&db, new_user("sam", Some(999))).await.is_err());
        assert!(service::find_by_username(&db, "sam")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn a_given_password_is_kept_and_not_returned() {
        let db = setup().await;
        let mut body = new_user("lee", None);
        body.password = Some("given-password".to_string());
        let lee = add(&db, body).await.unwrap();
        assert!(lee.generated_password.is_none() && !lee.user.must_change_password);
        assert!(crate::auth::verify_password(
            "given-password",
            &lee.user.password_hash
        ));
    }

    #[tokio::test]
    async fn moving_somebody_asks_to_change_what_they_could_read() {
        let db = setup().await;
        let default = environments::default(&db).await.unwrap().id;
        let backend = team(&db, "Backend team").await;
        let lee = add(&db, new_user("lee", Some(backend))).await.unwrap().user;
        crate::entities::environment_agent_key::ActiveModel {
            environment_id: Set(backend),
            env_var: Set("OPENAI_API_KEY".to_string()),
            value_encrypted: Set("unread".to_string()),
            set_by: Set("nina".to_string()),
            updated_at: Set(chrono::Utc::now()),
        }
        .insert(&db)
        .await
        .unwrap();
        let before = workspaces::get_or_create(&db, lee.id).await.unwrap();

        // Saving the same one is not a move.
        let same = move_to(&db, lee.id, backend).await.unwrap();
        assert!(same.change_shared_access.is_none());
        let moved = move_to(&db, lee.id, default).await.unwrap();
        assert_eq!(moved.user.environment_id, None);
        assert_eq!(moved.change_shared_access.unwrap().name, "Backend team");
        let after = workspace::Entity::find_by_id(lee.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(after.bundle_token, before.bundle_token);
        // Nothing is shared in the default one.
        let back = move_to(&db, lee.id, backend).await.unwrap();
        assert!(back.change_shared_access.is_none());
        assert!(move_to(&db, lee.id, 999).await.is_err());
    }
}
