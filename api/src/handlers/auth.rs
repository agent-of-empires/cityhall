use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use axum_extra::extract::cookie::CookieJar;
use sea_orm::{ActiveModelTrait, DatabaseConnection, Set};
use serde::{Deserialize, Serialize};

use crate::auth::{
    clear_session_cookie, consume_reset_token, create_reset_token, create_session, delete_session,
    session_cookie, verify_password, AuthUser, SessionAuthMethod, RESET_TOKEN_TTL_HOURS,
    SESSION_COOKIE,
};
use crate::entities::user;
use crate::error::AppError;
use crate::{mailer, service};

#[derive(Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Serialize)]
pub struct LoginResponse {
    pub must_change_password: bool,
}

#[derive(Serialize)]
pub struct MeResponse {
    pub id: i32,
    pub username: String,
    pub email: Option<String>,
    pub must_change_password: bool,
    pub role_id: Option<i32>,
    pub role: Option<String>,
    /// Effective permission keys, with the wildcard expanded, so the frontend
    /// can gate UI with a simple membership check.
    pub permissions: Vec<String>,
    /// Whether this user has dismissed the one-time onboarding UI.
    pub onboarding_dismissed: bool,
}

/// Build a `MeResponse`, resolving the role name for display.
async fn me_response(
    db: &DatabaseConnection,
    user: &user::Model,
    perms: &crate::rbac::Perms,
    auth_method: SessionAuthMethod,
) -> Result<MeResponse, AppError> {
    let role = match user.role_id {
        Some(id) => service::find_role_by_id(db, id).await?.map(|r| r.name),
        None => None,
    };
    Ok(MeResponse {
        id: user.id,
        username: user.username.clone(),
        email: user.email.clone(),
        must_change_password: crate::auth::password_change_required(user, auth_method),
        role_id: user.role_id,
        role,
        permissions: perms.effective_keys(),
        onboarding_dismissed: user.onboarding_dismissed,
    })
}

#[derive(Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

pub async fn login(
    State(db): State<DatabaseConnection>,
    jar: CookieJar,
    Json(body): Json<LoginRequest>,
) -> Result<(CookieJar, Json<LoginResponse>), AppError> {
    if !crate::auth::password_login_enabled() {
        return Err(AppError::Forbidden("password login is disabled"));
    }

    let user = service::find_by_username(&db, &body.username)
        .await?
        .ok_or(AppError::Unauthorized)?;

    if !verify_password(&body.password, &user.password_hash) {
        return Err(AppError::Unauthorized);
    }

    if !user.email_verified {
        return Err(AppError::Forbidden(
            "please verify your email address before signing in",
        ));
    }

    let token = create_session(&db, user.id, SessionAuthMethod::Password).await?;
    Ok((
        jar.add(session_cookie(token)),
        Json(LoginResponse {
            must_change_password: crate::auth::password_change_required(
                &user,
                SessionAuthMethod::Password,
            ),
        }),
    ))
}

pub async fn logout(
    State(db): State<DatabaseConnection>,
    jar: CookieJar,
) -> Result<CookieJar, AppError> {
    if let Some(cookie) = jar.get(SESSION_COOKIE) {
        delete_session(&db, cookie.value()).await?;
    }
    Ok(jar.remove(clear_session_cookie()))
}

pub async fn me(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
) -> Result<Json<MeResponse>, AppError> {
    Ok(Json(
        me_response(&db, &caller.user, &caller.perms, caller.auth_method).await?,
    ))
}

pub async fn change_password(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
    Json(body): Json<ChangePasswordRequest>,
) -> Result<Json<MeResponse>, AppError> {
    if !verify_password(&body.current_password, &caller.user.password_hash) {
        return Err(AppError::BadRequest("current password is incorrect"));
    }
    if body.new_password.len() < 8 {
        return Err(AppError::BadRequest(
            "new password must be at least 8 characters",
        ));
    }
    let updated = service::set_password(&db, caller.user, &body.new_password, false).await?;
    Ok(Json(
        me_response(&db, &updated, &caller.perms, caller.auth_method).await?,
    ))
}

#[derive(Deserialize)]
pub struct ForgotPasswordRequest {
    pub email: String,
}

/// Public endpoint. Always returns `200` regardless of whether the email
/// matches an account, so it cannot be used to enumerate registered addresses.
/// When it does match and SMTP is configured, a reset link is emailed.
pub async fn forgot_password(
    State(db): State<DatabaseConnection>,
    headers: HeaderMap,
    Json(body): Json<ForgotPasswordRequest>,
) -> Result<StatusCode, AppError> {
    let email = body.email.trim();
    if !email.is_empty() {
        if let Some(user) = service::find_by_email(&db, email).await? {
            match mailer::resolve(&db).await? {
                Some((cfg, _)) => {
                    let token = create_reset_token(&db, user.id, RESET_TOKEN_TTL_HOURS).await?;
                    let link = format!(
                        "{}/reset-password?token={token}",
                        mailer::base_url(&headers)
                    );
                    if let Err(e) = mailer::send_reset_link(&cfg, email, &link).await {
                        tracing::warn!("failed to send password reset email: {e}");
                    }
                }
                None => tracing::warn!("password reset requested but SMTP is not configured"),
            }
        }
    }
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
pub struct ResetPasswordRequest {
    pub token: String,
    pub new_password: String,
}

#[derive(Serialize)]
pub struct ResetPasswordResponse {
    /// Whether the response carries a session, so the client need not ask for
    /// the password that was just chosen.
    pub signed_in: bool,
}

/// Public endpoint. Redeems a reset/setup token, sets the new password, and signs
/// the person in, unless the password alone would not let them in either.
pub async fn reset_password(
    State(db): State<DatabaseConnection>,
    jar: CookieJar,
    Json(body): Json<ResetPasswordRequest>,
) -> Result<(CookieJar, Json<ResetPasswordResponse>), AppError> {
    if body.new_password.len() < 8 {
        return Err(AppError::BadRequest(
            "new password must be at least 8 characters",
        ));
    }
    let user = consume_reset_token(&db, &body.token).await?;
    let user = service::set_password(&db, user, &body.new_password, false).await?;
    if !crate::auth::password_login_enabled() || !user.email_verified {
        return Ok((jar, Json(ResetPasswordResponse { signed_in: false })));
    }
    let token = create_session(&db, user.id, SessionAuthMethod::Password).await?;
    Ok((
        jar.add(session_cookie(token)),
        Json(ResetPasswordResponse { signed_in: true }),
    ))
}

#[derive(Serialize)]
pub struct OnboardingDismissedResponse {
    pub onboarding_dismissed: bool,
}

/// POST /api/me/onboarding-dismissed
///
/// Any authenticated user, gated only on a session (like
/// `/auth/change-password`) rather than a permission: dismissing the caller's
/// own one-time onboarding UI is not an administrative action.
pub async fn dismiss_onboarding(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
) -> Result<Json<OnboardingDismissedResponse>, AppError> {
    let mut active: user::ActiveModel = caller.user.into();
    active.onboarding_dismissed = Set(true);
    active.update(&db).await?;
    Ok(Json(OnboardingDismissedResponse {
        onboarding_dismissed: true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migration::Migrator;
    use axum::extract::FromRequestParts;
    use axum::http::Request;
    use sea_orm::Database;
    use sea_orm_migration::MigratorTrait;

    struct PasswordLoginEnvGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        previous: Option<std::ffi::OsString>,
    }

    impl PasswordLoginEnvGuard {
        fn acquire(value: &str) -> Self {
            static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let previous = std::env::var_os("AUTH_PASSWORD_LOGIN");
            std::env::set_var("AUTH_PASSWORD_LOGIN", value);
            Self {
                _lock: lock,
                previous,
            }
        }
    }

    impl Drop for PasswordLoginEnvGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var("AUTH_PASSWORD_LOGIN", value),
                None => std::env::remove_var("AUTH_PASSWORD_LOGIN"),
            }
        }
    }

    struct OpenAccessGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        previous: Option<std::ffi::OsString>,
    }

    impl OpenAccessGuard {
        fn acquire(value: &str) -> Self {
            static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let previous = std::env::var_os("CITYHALL_OPEN_ACCESS");
            std::env::set_var("CITYHALL_OPEN_ACCESS", value);
            Self {
                _lock: lock,
                previous,
            }
        }
    }

    impl Drop for OpenAccessGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var("CITYHALL_OPEN_ACCESS", value),
                None => std::env::remove_var("CITYHALL_OPEN_ACCESS"),
            }
        }
    }

    async fn setup() -> DatabaseConnection {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        Migrator::up(&db, None).await.unwrap();
        db
    }

    /// Choosing a password signs in, except where signing in with it is refused.
    #[tokio::test]
    async fn a_chosen_password_signs_in_only_who_may_sign_in() {
        for (password_login, verified, expected) in [
            ("true", true, true),
            ("true", false, false),
            ("false", true, false),
        ] {
            let _env = PasswordLoginEnvGuard::acquire(password_login);
            let db = setup().await;
            let user = service::create(&db, "lee", None, "unknown", true, None)
                .await
                .unwrap();
            let id = user.id;
            let mut active: user::ActiveModel = user.into();
            active.email_verified = Set(verified);
            active.update(&db).await.unwrap();
            let body = ResetPasswordRequest {
                token: create_reset_token(&db, id, 1).await.unwrap(),
                new_password: "chosen-password".to_string(),
            };

            let (jar, Json(response)) = reset_password(State(db), CookieJar::new(), Json(body))
                .await
                .unwrap();
            assert_eq!(response.signed_in, expected);
            assert_eq!(jar.get(SESSION_COOKIE).is_some(), expected);
        }
    }

    #[tokio::test]
    async fn password_login_remains_enabled_by_default() {
        let _env = PasswordLoginEnvGuard::acquire("false");
        std::env::remove_var("AUTH_PASSWORD_LOGIN");
        let db = setup().await;
        service::create(&db, "admin", None, "correct horse", false, None)
            .await
            .unwrap();

        let result = login(
            State(db),
            CookieJar::new(),
            Json(LoginRequest {
                username: "admin".to_string(),
                password: "correct horse".to_string(),
            }),
        )
        .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn disabling_password_login_rejects_valid_credentials() {
        let _env = PasswordLoginEnvGuard::acquire("false");
        let db = setup().await;
        service::create(&db, "admin", None, "correct horse", false, None)
            .await
            .unwrap();

        let result = login(
            State(db),
            CookieJar::new(),
            Json(LoginRequest {
                username: "admin".to_string(),
                password: "correct horse".to_string(),
            }),
        )
        .await;

        assert!(matches!(
            result,
            Err(AppError::Forbidden("password login is disabled"))
        ));
    }

    async fn session_caller(db: &DatabaseConnection, token: &str) -> AuthUser {
        let request = Request::builder()
            .header("cookie", format!("{SESSION_COOKIE}={token}"))
            .body(())
            .unwrap();
        let (mut parts, _) = request.into_parts();
        AuthUser::from_request_parts(&mut parts, db).await.unwrap()
    }

    #[tokio::test]
    async fn sso_mode_only_suspends_forced_change_for_oidc_sessions() {
        let _env = PasswordLoginEnvGuard::acquire("true");
        let _open = OpenAccessGuard::acquire("true");
        let db = setup().await;
        let user = service::create(&db, "admin", None, "correct horse", true, None)
            .await
            .unwrap();
        let mut active: user::ActiveModel = user.into();
        active.oidc_subject = Set(Some("oidc-subject".to_string()));
        let user = active.update(&db).await.unwrap();

        // This session existed before the deployment switched to SSO-only mode.
        let password_token = create_session(&db, user.id, SessionAuthMethod::Password)
            .await
            .unwrap();
        std::env::set_var("AUTH_PASSWORD_LOGIN", "false");

        let password_caller = session_caller(&db, &password_token).await;
        assert_eq!(password_caller.auth_method, SessionAuthMethod::Password);
        assert!(matches!(
            password_caller.require("users.write"),
            Err(AppError::Forbidden("password change required"))
        ));
        let me = me_response(
            &db,
            &password_caller.user,
            &password_caller.perms,
            password_caller.auth_method,
        )
        .await
        .unwrap();
        assert!(me.must_change_password);

        // Account linkage does not release that password session, but a session
        // actually established by the OIDC callback can use the SSO-only path.
        let oidc_token = create_session(&db, user.id, SessionAuthMethod::Oidc)
            .await
            .unwrap();
        let oidc_caller = session_caller(&db, &oidc_token).await;
        assert_eq!(oidc_caller.auth_method, SessionAuthMethod::Oidc);
        assert!(matches!(
            oidc_caller.require("users.write"),
            Err(AppError::Forbidden("insufficient permissions"))
        ));
        let me = me_response(
            &db,
            &oidc_caller.user,
            &oidc_caller.perms,
            oidc_caller.auth_method,
        )
        .await
        .unwrap();
        assert!(!me.must_change_password);

        // The stored requirement is suspended, not silently discarded.
        std::env::set_var("AUTH_PASSWORD_LOGIN", "true");
        assert!(crate::auth::require_active(&user, SessionAuthMethod::Oidc).is_err());
    }

    #[tokio::test]
    async fn sso_insert_rechecks_admin_role_and_rolls_back_when_removed() {
        let _open = OpenAccessGuard::acquire("false");
        let mut opts = sea_orm::ConnectOptions::new("sqlite::memory:");
        opts.max_connections(1);
        let db = Database::connect(opts).await.unwrap();
        Migrator::up(&db, None).await.unwrap();
        let role = crate::entities::role::ActiveModel {
            name: Set("custom-admin".to_string()),
            description: Set(None),
            permissions: Set(crate::rbac::encode(&["*".to_string()])),
            is_system: Set(false),
            created_at: Set(chrono::Utc::now()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
        let role_id = role.id;
        let mut active: crate::entities::role::ActiveModel = role.into();
        active.permissions = Set(crate::rbac::encode(&[]));
        active.update(&db).await.unwrap();

        let err =
            service::create_sso_user(&db, "new@example.com", "new@example.com", role_id, "sub-1")
                .await
                .unwrap_err();
        assert!(matches!(err, AppError::Forbidden(_)));
        assert!(service::find_by_oidc_subject(&db, "sub-1")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn providers_report_that_password_login_is_disabled() {
        let _env = PasswordLoginEnvGuard::acquire("false");
        let _open = OpenAccessGuard::acquire("false");
        let db = setup().await;

        let response = crate::handlers::oidc::providers(State(db)).await.unwrap();
        assert_eq!(
            serde_json::to_value(response.0).unwrap(),
            serde_json::json!({"oidc": false, "signup": false, "password": false, "admin_only": true})
        );
    }
}
