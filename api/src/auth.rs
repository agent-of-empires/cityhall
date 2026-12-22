use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use argon2::Argon2;
use axum::extract::{FromRef, FromRequestParts};
use axum::http::request::Parts;
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use chrono::{Duration, Utc};
use rand::distr::Alphanumeric;
use rand::RngExt;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, QuerySelect, Set};

use crate::entities::{password_reset_token, role, session, user};
use crate::error::AppError;
use crate::rbac::Perms;

pub const SESSION_COOKIE: &str = "cityhall_session";
const SESSION_TTL_DAYS: i64 = 30;

/// Authentication provenance recorded on a session. Unknown values fall back
/// to `Password` so old or malformed rows never bypass a forced change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionAuthMethod {
    Password,
    Oidc,
}

impl SessionAuthMethod {
    fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Oidc => "oidc",
        }
    }

    fn from_stored(value: &str) -> Self {
        match value {
            "oidc" => Self::Oidc,
            _ => Self::Password,
        }
    }
}

/// Whether username/password authentication is accepted. Local login stays on
/// unless the operator explicitly disables it for an SSO-only deployment.
pub fn password_login_enabled() -> bool {
    match std::env::var("AUTH_PASSWORD_LOGIN") {
        Ok(value) => !value.trim().eq_ignore_ascii_case("false"),
        Err(_) => true,
    }
}

/// City Hall OAuth/Quick Submit open-access flag. Defaults to true so existing
/// deployments keep their member access; set `CITYHALL_OPEN_ACCESS=false` to
/// put OIDC sign-in into admin-only mode.
pub fn open_access() -> bool {
    open_access_from(std::env::var("CITYHALL_OPEN_ACCESS").ok())
}

pub fn open_access_from(value: Option<String>) -> bool {
    match value {
        Some(value) if !value.trim().is_empty() => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
        _ => true,
    }
}

pub fn admin_only() -> bool {
    !open_access()
}

/// Role accepted from the ID token `roles` claim in admin-only mode. Off
/// unless configured, so generic providers with an unrelated `roles` array do
/// not break; Odin deployments set this to `admin`.
pub fn oidc_admin_role() -> Option<String> {
    oidc_admin_role_from(std::env::var("CITYHALL_OIDC_ADMIN_ROLE").ok())
}

pub fn oidc_admin_role_from(value: Option<String>) -> Option<String> {
    let role = value?.trim().to_string();
    (!role.is_empty()).then_some(role)
}

pub fn roles_claim_allows_admin(roles: Option<&[String]>, admin_role: Option<&str>) -> bool {
    match admin_role {
        Some(role) => roles.is_some_and(|roles| roles.iter().any(|candidate| candidate == role)),
        None => true,
    }
}

/// Reject non-admin accounts while the deployment is in admin-only pilot mode.
pub async fn ensure_user_allowed(
    db: &DatabaseConnection,
    user: &user::Model,
) -> Result<(), AppError> {
    ensure_role_allowed(db, user.role_id).await
}

pub async fn ensure_role_allowed(
    db: &DatabaseConnection,
    role_id: Option<i32>,
) -> Result<(), AppError> {
    if !admin_only() {
        return Ok(());
    }
    let role = match role_id {
        Some(id) => crate::service::find_role_by_id(db, id).await?,
        None => None,
    };
    if Perms::from_role(role.as_ref()).is_admin() {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "City Hall is limited to administrators",
        ))
    }
}

/// Recheck a role inside an insert transaction while holding its row locked,
/// so a concurrent role update cannot remove the admin wildcard between the
/// check and the insert that assigns the role.
pub async fn ensure_role_allowed_in_txn(
    txn: &sea_orm::DatabaseTransaction,
    role_id: i32,
) -> Result<(), AppError> {
    if !admin_only() {
        return Ok(());
    }
    let role = role::Entity::find_by_id(role_id)
        .lock_exclusive()
        .one(txn)
        .await?;
    if Perms::from_role(role.as_ref()).is_admin() {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "City Hall is limited to administrators",
        ))
    }
}

/// Decode the verified ID token's payload to read the Odin `roles` claim. The
/// caller must only call this after openidconnect has verified the token.
pub fn id_token_roles(raw: &str) -> Option<Vec<String>> {
    use base64::Engine;
    let payload = raw.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let value = serde_json::from_slice::<serde_json::Value>(&bytes).ok()?;
    value.get("roles").map(|roles| {
        roles
            .as_array()
            .map(|roles| {
                roles
                    .iter()
                    .filter_map(|r| r.as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// `Domain` from `CITYHALL_COOKIE_DOMAIN` (empty: host-only) and `Secure` when
/// `CITYHALL_BASE_URL` is https. Set and clear must share these.
fn cookie_scope() -> (String, bool) {
    let domain = std::env::var("CITYHALL_COOKIE_DOMAIN").unwrap_or_default();
    let secure = std::env::var("CITYHALL_BASE_URL").is_ok_and(|u| u.starts_with("https://"));
    (domain, secure)
}

/// True when `domain` (one leading dot ignored) equals the host of `base_url`
/// or is a parent of it.
fn domain_covers_base_url(domain: &str, base_url: &str) -> bool {
    let domain = domain.trim_start_matches('.').to_ascii_lowercase();
    let Some(host) = url::Url::parse(base_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
    else {
        return true; // ponytail: unparseable base URL, nothing to compare
    };
    host == domain || host.ends_with(&format!(".{domain}"))
}

/// Warn at startup when browsers would reject the session cookie.
pub fn warn_if_cookie_domain_mismatch() {
    let domain = std::env::var("CITYHALL_COOKIE_DOMAIN").unwrap_or_default();
    let base = std::env::var("CITYHALL_BASE_URL").unwrap_or_default();
    if !domain.is_empty() && !base.is_empty() && !domain_covers_base_url(&domain, &base) {
        tracing::warn!(
            "CITYHALL_COOKIE_DOMAIN={domain} does not cover the CITYHALL_BASE_URL host; \
             browsers will reject the session cookie and login will fail"
        );
    }
}

fn scope(cookie: &mut Cookie<'static>, domain: &str, secure: bool) {
    if !domain.is_empty() {
        cookie.set_domain(domain.to_string());
    }
    if secure {
        cookie.set_secure(true);
    }
}

fn session_cookie_scoped(token: String, domain: &str, secure: bool) -> Cookie<'static> {
    let mut cookie = Cookie::new(SESSION_COOKIE, token);
    cookie.set_http_only(true);
    cookie.set_same_site(SameSite::Lax);
    cookie.set_path("/");
    scope(&mut cookie, domain, secure);
    cookie
}

fn clear_cookie_scoped(domain: &str, secure: bool) -> Cookie<'static> {
    let mut cookie = Cookie::from(SESSION_COOKIE);
    // Logout is POST /api/auth/logout; without Path=/ the browser defaults to
    // /api/auth and the removal misses the Path=/ session cookie.
    cookie.set_path("/");
    scope(&mut cookie, domain, secure);
    cookie
}

/// Build the HttpOnly session cookie carrying `token`.
pub fn session_cookie(token: String) -> Cookie<'static> {
    let (domain, secure) = cookie_scope();
    session_cookie_scoped(token, &domain, secure)
}

/// The removal cookie for logout, scoped like `session_cookie`.
pub fn clear_session_cookie() -> Cookie<'static> {
    let (domain, secure) = cookie_scope();
    clear_cookie_scoped(&domain, secure)
}

/// How long a self-service password-reset token is valid, in hours.
pub const RESET_TOKEN_TTL_HOURS: i64 = 1;
/// How long an admin-issued account-setup token is valid, in hours.
pub const SETUP_TOKEN_TTL_HOURS: i64 = 72;
/// How long a self-signup email-verification token is valid, in hours.
pub const EMAIL_VERIFY_TTL_HOURS: i64 = 24;

/// Generate a random ASCII-alphanumeric string of `len` chars.
pub fn random_token(len: usize) -> String {
    rand::rng()
        .sample_iter(&Alphanumeric)
        .take(len)
        .map(char::from)
        .collect()
}

pub fn hash_password(password: &str) -> Result<String, AppError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|_| AppError::Internal("failed to hash password"))
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    Argon2::default()
        .verify_password(password.as_bytes(), hash)
        .is_ok()
}

/// Create a session row for `user_id` and return its token.
pub async fn create_session(
    db: &DatabaseConnection,
    user_id: i32,
    auth_method: SessionAuthMethod,
) -> Result<String, AppError> {
    let token = random_token(48);
    let now = Utc::now();
    session::ActiveModel {
        id: Set(token.clone()),
        user_id: Set(user_id),
        auth_method: Set(auth_method.as_str().to_string()),
        expires_at: Set(now + Duration::days(SESSION_TTL_DAYS)),
        created_at: Set(now),
    }
    .insert(db)
    .await?;
    Ok(token)
}

pub async fn delete_session(db: &DatabaseConnection, token: &str) -> Result<(), AppError> {
    session::Entity::delete_by_id(token.to_string())
        .exec(db)
        .await?;
    Ok(())
}

/// Create a single-use password-reset/setup token for `user_id`, valid for
/// `ttl_hours`, and return it.
pub async fn create_reset_token(
    db: &DatabaseConnection,
    user_id: i32,
    ttl_hours: i64,
) -> Result<String, AppError> {
    let token = random_token(48);
    let now = Utc::now();
    password_reset_token::ActiveModel {
        token: Set(token.clone()),
        user_id: Set(user_id),
        expires_at: Set(now + Duration::hours(ttl_hours)),
        created_at: Set(now),
        used_at: Set(None),
    }
    .insert(db)
    .await?;
    Ok(token)
}

/// Validate a reset token and mark it used, returning the owning user. Rejects
/// tokens that are unknown, already used, or expired.
pub async fn consume_reset_token(
    db: &DatabaseConnection,
    token: &str,
) -> Result<user::Model, AppError> {
    let row = password_reset_token::Entity::find_by_id(token.to_string())
        .one(db)
        .await?
        .ok_or(AppError::BadRequest("invalid or expired reset token"))?;

    if row.used_at.is_some() || row.expires_at < Utc::now() {
        return Err(AppError::BadRequest("invalid or expired reset token"));
    }

    let user = user::Entity::find_by_id(row.user_id)
        .one(db)
        .await?
        .ok_or(AppError::BadRequest("invalid or expired reset token"))?;

    let mut active: password_reset_token::ActiveModel = row.into();
    active.used_at = Set(Some(Utc::now()));
    active.update(db).await?;

    Ok(user)
}

/// Whether this user must settle a local password before using CityHall.
/// SSO-only mode suspends the gate for sessions actually authenticated through
/// OIDC without discarding it. Account linkage alone is not enough: an existing
/// password session cannot use the deployment toggle to escape its own change.
pub fn password_change_required(user: &user::Model, auth_method: SessionAuthMethod) -> bool {
    user.must_change_password
        && (password_login_enabled() || auth_method != SessionAuthMethod::Oidc)
}

/// Callers must have completed a forced password change before touching any
/// authenticated route, unless local passwords are disabled for SSO-only mode.
pub fn require_active(user: &user::Model, auth_method: SessionAuthMethod) -> Result<(), AppError> {
    if password_change_required(user, auth_method) {
        return Err(AppError::Forbidden("password change required"));
    }
    Ok(())
}

/// The authenticated user with the permission set resolved from their role.
/// Rejects with 401 when the session cookie is missing, unknown, or expired
/// (expired rows are pruned).
pub struct AuthUser {
    pub user: user::Model,
    pub perms: Perms,
    pub auth_method: SessionAuthMethod,
}

impl AuthUser {
    /// Whether the caller holds `permission`.
    pub fn can(&self, permission: &str) -> bool {
        self.perms.can(permission)
    }

    /// Require `permission`, returning `403` when the caller lacks it. Also
    /// enforces the forced-password-change gate: a user who must change their
    /// password cannot exercise any permission.
    pub fn require(&self, permission: &str) -> Result<(), AppError> {
        require_active(&self.user, self.auth_method)?;
        if self.can(permission) {
            Ok(())
        } else {
            Err(AppError::Forbidden("insufficient permissions"))
        }
    }
}

// Generic over the state so the same extractor serves the main router (state
// is `AppState`) and DB-only contexts; anything holding a `DatabaseConnection`
// via `FromRef` works.
impl<S> FromRequestParts<S> for AuthUser
where
    DatabaseConnection: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let db = &DatabaseConnection::from_ref(state);
        let jar = CookieJar::from_headers(&parts.headers);
        let token = jar
            .get(SESSION_COOKIE)
            .map(|c| c.value().to_string())
            .ok_or(AppError::Unauthorized)?;

        let session = session::Entity::find_by_id(token.clone())
            .one(db)
            .await?
            .ok_or(AppError::Unauthorized)?;

        if session.expires_at < Utc::now() {
            let _ = delete_session(db, &token).await;
            return Err(AppError::Unauthorized);
        }

        let user = user::Entity::find_by_id(session.user_id)
            .one(db)
            .await?
            .ok_or(AppError::Unauthorized)?;

        let role = match user.role_id {
            Some(id) => role::Entity::find_by_id(id).one(db).await?,
            None => None,
        };
        let perms = Perms::from_role(role.as_ref());
        let auth_method = SessionAuthMethod::from_stored(&session.auth_method);
        if admin_only() && auth_method == SessionAuthMethod::Oidc && !perms.is_admin() {
            return Err(AppError::Forbidden(
                "City Hall is limited to administrators",
            ));
        }

        Ok(AuthUser {
            user,
            perms,
            auth_method,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migration::Migrator;
    use sea_orm::Database;
    use sea_orm_migration::MigratorTrait;

    fn set_cookie_header(jar: CookieJar) -> String {
        use axum::response::IntoResponse;
        jar.into_response()
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    }

    fn cleared(c: Cookie<'static>) -> String {
        let mut h = axum::http::HeaderMap::new();
        h.insert("cookie", format!("{SESSION_COOKIE}=t").parse().unwrap());
        set_cookie_header(CookieJar::from_headers(&h).remove(c))
    }

    #[test]
    fn cookie_attrs_empty_unchanged() {
        assert_eq!(
            session_cookie_scoped("t".into(), "", false).to_string(),
            "cityhall_session=t; HttpOnly; SameSite=Lax; Path=/"
        );
        let h = cleared(clear_cookie_scoped("", false));
        assert!(h.contains("Path=/"), "{h}");
        assert!(!h.contains("Domain") && !h.contains("Secure"), "{h}");
    }

    #[test]
    fn cookie_attrs_set_and_clear_share_scope() {
        assert_eq!(
            session_cookie_scoped("t".into(), "cityhall.example.com", true).to_string(),
            "cityhall_session=t; HttpOnly; SameSite=Lax; Secure; Path=/; Domain=cityhall.example.com"
        );
        let h = cleared(clear_cookie_scoped("cityhall.example.com", true));
        assert!(h.contains("Domain=cityhall.example.com"), "{h}");
        assert!(h.contains("Secure"), "{h}");
        assert!(h.contains("Path=/"), "{h}");
    }

    #[test]
    fn cookie_domain_coverage() {
        let f = domain_covers_base_url;
        assert!(f("cityhall.example.com", "https://cityhall.example.com"));
        assert!(f(".example.com", "https://cityhall.example.com:8443/x"));
        assert!(f("Example.com", "https://cityhall.example.com"));
        assert!(!f("example.com", "https://notexample.com"));
        assert!(!f("ws.example.com", "https://cityhall.example.com"));
    }

    async fn setup() -> DatabaseConnection {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        Migrator::up(&db, None).await.unwrap();
        db
    }

    async fn make_user(db: &DatabaseConnection) -> i32 {
        crate::service::create(db, "u", None, "password123", false, None)
            .await
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn reset_token_valid_then_single_use() {
        let db = setup().await;
        let uid = make_user(&db).await;
        let token = create_reset_token(&db, uid, RESET_TOKEN_TTL_HOURS)
            .await
            .unwrap();
        assert_eq!(consume_reset_token(&db, &token).await.unwrap().id, uid);
        // A second redemption is rejected.
        assert!(consume_reset_token(&db, &token).await.is_err());
    }

    #[tokio::test]
    async fn expired_token_rejected() {
        let db = setup().await;
        let uid = make_user(&db).await;
        let token = create_reset_token(&db, uid, -1).await.unwrap();
        assert!(consume_reset_token(&db, &token).await.is_err());
    }

    #[test]
    fn verifies_hash_from_argon2_0_5() {
        // Produced by argon2 0.5.3 `Argon2::default().hash_password`, the format
        // already stored in existing databases.
        let hash = "$argon2id$v=19$m=19456,t=2,p=1$Dca0jtd1m1wK/S59aRTTCg$SYdafPz+JKfylpKDdA9zQxlx6QgxE+kvcdmd7CQImaY";
        assert!(verify_password("correct horse battery staple", hash));
        assert!(!verify_password("wrong password", hash));
    }

    #[tokio::test]
    async fn unknown_token_rejected() {
        let db = setup().await;
        assert!(consume_reset_token(&db, "does-not-exist").await.is_err());
    }

    #[test]
    fn open_access_defaults_to_open_and_can_be_disabled() {
        assert!(open_access_from(None));
        assert!(open_access_from(Some(String::new())));
        assert!(open_access_from(Some("true".to_string())));
        assert!(!open_access_from(Some("false".to_string())));
        assert!(!open_access_from(Some("0".to_string())));
    }

    #[test]
    fn id_token_roles_is_none_without_roles_claim() {
        use base64::Engine;
        let encode = |payload: &str| {
            format!(
                "e30.{}.sig",
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload)
            )
        };
        assert_eq!(id_token_roles(&encode(r#"{"sub":"user"}"#)), None);
        assert_eq!(
            id_token_roles(&encode(r#"{"roles":"admin"}"#)),
            Some(vec![])
        );
        assert_eq!(
            id_token_roles(&encode(r#"{"roles":["admin","researcher"]}"#)),
            Some(vec!["admin".to_string(), "researcher".to_string()])
        );
    }
}
