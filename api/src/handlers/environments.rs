//! Named environments: what a person's workspace is provisioned with.
//!
//! `/api/settings/workspace-config` and the `agents` of
//! `/api/settings/workspaces` edit the default environment; these edit any.

use axum::extract::{Path, State};
use axum::Json;
use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, IntoActiveModel, QueryFilter,
    QueryOrder, QuerySelect, Set,
};
use serde::{Deserialize, Serialize};

use super::workspace_config::{bundle_summary, checked_bundle, default_agent};
use crate::agent_credentials::AgentEnv;
use crate::auth::AuthUser;
use crate::entities::{environment, user};
use crate::error::AppError;
use crate::orchestrator::bundle_url;
use crate::{agent_credentials, agents, environments, shared_access};

const MAX_NAME_CHARS: usize = 60;

/// What aoe starts a new session with when the document names no agent.
const AOE_DEFAULT_AGENT: &str = "claude";

#[derive(Serialize)]
pub struct EnvironmentResponse {
    pub id: i32,
    pub name: String,
    pub is_default: bool,
    /// Number of people whose workspace uses it. For the default one this
    /// includes everybody without a choice of their own.
    pub people: usize,
    pub agents: Vec<String>,
    /// Names of the projects in `bundle`.
    pub projects: Vec<String>,
    pub bundle: String,
    pub bundle_updated_at: Option<DateTime<Utc>>,
}

/// What somebody who assigns people needs to choose one: what a person will
/// find in it, and whether they have to bring anything.
#[derive(Serialize)]
pub struct EnvironmentChoice {
    pub id: i32,
    pub name: String,
    pub is_default: bool,
    pub projects: Vec<String>,
    #[serde(flatten)]
    pub agent: StartAgent,
    pub has_git_login: bool,
}

/// The agent new sessions start with.
#[derive(Serialize)]
pub struct StartAgent {
    #[serde(rename = "agent")]
    pub label: String,
    /// Whether a workspace arrives with it.
    #[serde(rename = "agent_installed")]
    pub installed: bool,
    /// Whether it works without (another) key from the person; `None` for an
    /// agent CityHall knows nothing about.
    #[serde(rename = "agent_ready")]
    pub ready: Option<bool>,
}

/// What a person finds in their own workspace.
#[derive(Serialize)]
pub struct WorkspaceContents {
    pub projects: Vec<String>,
    #[serde(flatten)]
    pub agent: StartAgent,
}

#[derive(Deserialize)]
pub struct CreateEnvironmentRequest {
    pub name: String,
}

/// Absent fields stay as they are.
#[derive(Deserialize, Default)]
pub struct UpdateEnvironmentRequest {
    pub name: Option<String>,
    pub bundle: Option<String>,
    pub agents: Option<Vec<String>>,
}

/// The environment each person has chosen for them; `None` is the default.
async fn assignments(db: &DatabaseConnection) -> Result<Vec<Option<i32>>, AppError> {
    Ok(user::Entity::find()
        .select_only()
        .column(user::Column::EnvironmentId)
        .into_tuple()
        .all(db)
        .await?)
}

fn response(env: environment::Model, assignments: &[Option<i32>]) -> EnvironmentResponse {
    let people = assignments
        .iter()
        .filter(|id| id.map_or(env.is_default, |id| id == env.id))
        .count();
    EnvironmentResponse {
        id: env.id,
        name: env.name,
        is_default: env.is_default,
        people,
        agents: agents::parse(&env.agents),
        projects: bundle_summary(&env.bundle).projects,
        bundle: env.bundle,
        bundle_updated_at: env.bundle_updated_at,
    }
}

pub async fn find(db: &DatabaseConnection, id: i32) -> Result<environment::Model, AppError> {
    environment::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound("environment not found"))
}

/// Every environment, the default one first.
async fn ordered(db: &DatabaseConnection) -> Result<Vec<environment::Model>, AppError> {
    Ok(environment::Entity::find()
        .order_by_desc(environment::Column::IsDefault)
        .order_by_asc(environment::Column::Name)
        .all(db)
        .await?)
}

/// A trimmed name no other environment than `own_id` has.
async fn checked_name(
    db: &DatabaseConnection,
    name: &str,
    own_id: Option<i32>,
) -> Result<String, AppError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(AppError::BadRequest("an environment needs a name"));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(AppError::BadRequest(
            "the name is longer than 60 characters",
        ));
    }
    let taken = environment::Entity::find()
        .filter(environment::Column::Name.eq(name))
        .one(db)
        .await?
        .is_some_and(|other| Some(other.id) != own_id);
    if taken {
        return Err(AppError::Conflict("an environment with this name exists"));
    }
    Ok(name.to_string())
}

/// GET /api/environments
pub async fn list(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
) -> Result<Json<Vec<EnvironmentResponse>>, AppError> {
    caller.require("settings.read")?;
    let assignments = assignments(&db).await?;
    Ok(Json(
        ordered(&db)
            .await?
            .into_iter()
            .map(|env| response(env, &assignments))
            .collect(),
    ))
}

/// GET /api/environments/choices
///
/// For adding and editing people, so without the documents, which need
/// `settings.read`. Not for `users.read`: every member has that, and projects of
/// another environment are not theirs to see.
pub async fn choices(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
) -> Result<Json<Vec<EnvironmentChoice>>, AppError> {
    caller.require("users.write")?;
    Ok(Json(choices_for(&db, bundle_url().is_some()).await?))
}

async fn choices_for(
    db: &DatabaseConnection,
    delivered: bool,
) -> Result<Vec<EnvironmentChoice>, AppError> {
    // An unreadable server file stops workspaces from starting, which is shown
    // there. It must not close the people pages as well.
    let server = crate::workspace_env::extra().unwrap_or_default();
    let mut out = Vec::new();
    for env in ordered(db).await? {
        let bundle = if delivered { &env.bundle } else { "" };
        let keys = AgentEnv::default()
            .merge_operator(server.clone())
            .with_shared(shared_access::agent_keys(db, env.id).await?);
        out.push(EnvironmentChoice {
            id: env.id,
            is_default: env.is_default,
            projects: bundle_summary(bundle).projects,
            agent: start_agent(&env.agents, bundle, &keys),
            has_git_login: shared_access::git_login(db, env.id).await?.is_some(),
            name: env.name,
        });
    }
    Ok(out)
}

/// The agent new sessions start with, given what a workspace gets.
fn start_agent(installed: &str, bundle: &str, keys: &AgentEnv) -> StartAgent {
    let agent = default_agent(bundle).unwrap_or_else(|| AOE_DEFAULT_AGENT.to_string());
    let known = agents::CATALOG.iter().find(|a| a.name == agent);
    StartAgent {
        // An agent outside the catalog is one the image brings along.
        installed: known.is_none() || agents::parse(installed).contains(&agent),
        ready: known.map(|a| {
            a.works_without_key
                || keys.pairs.iter().any(|(name, _)| {
                    agent_credentials::lookup(name).is_some_and(|kind| kind.agent == agent)
                })
        }),
        label: known.map_or(agent, |a| a.label.to_string()),
    }
}

/// What `user` finds in their own workspace. Without `delivered` it never gets
/// the document of its environment, so neither projects nor a chosen agent.
pub async fn contents(
    db: &DatabaseConnection,
    user: &user::Model,
    delivered: bool,
) -> Result<WorkspaceContents, AppError> {
    let env = environments::for_user(db, user).await?;
    let bundle = if delivered { &env.bundle } else { "" };
    let server = crate::workspace_env::extra().unwrap_or_default();
    // Put together as at a start, so a key the start would skip does not count.
    let keys = agent_credentials::materialize(db, user.id)
        .await?
        .merge_operator(server)
        .with_shared(shared_access::agent_keys(db, env.id).await?);
    Ok(WorkspaceContents {
        projects: bundle_summary(bundle).projects,
        agent: start_agent(&env.agents, bundle, &keys),
    })
}

/// POST /api/environments
pub async fn create(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
    Json(body): Json<CreateEnvironmentRequest>,
) -> Result<Json<EnvironmentResponse>, AppError> {
    caller.require("settings.write")?;
    let created = environment::ActiveModel {
        name: Set(checked_name(&db, &body.name, None).await?),
        is_default: Set(false),
        bundle: Set(String::new()),
        bundle_updated_at: Set(None),
        agents: Set(String::new()),
        ..Default::default()
    }
    .insert(&db)
    .await?;
    Ok(Json(response(created, &[])))
}

/// PATCH /api/environments/{id}
pub async fn update(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
    Path(id): Path<i32>,
    Json(body): Json<UpdateEnvironmentRequest>,
) -> Result<Json<EnvironmentResponse>, AppError> {
    caller.require("settings.write")?;
    let env = write(&db, id, body).await?;
    Ok(Json(response(env, &assignments(&db).await?)))
}

async fn write(
    db: &DatabaseConnection,
    id: i32,
    body: UpdateEnvironmentRequest,
) -> Result<environment::Model, AppError> {
    let mut active = find(db, id).await?.into_active_model();
    if let Some(name) = body.name {
        active.name = Set(checked_name(db, &name, Some(id)).await?);
    }
    if let Some(bundle) = body.bundle {
        active.bundle = Set(checked_bundle(&bundle)?);
        active.bundle_updated_at = Set(Some(Utc::now()));
    }
    if let Some(requested) = body.agents {
        active.agents = Set(agents::canonicalize(&requested)?);
    }
    Ok(active.update(db).await?)
}

/// DELETE /api/environments/{id}
pub async fn delete(
    State(db): State<DatabaseConnection>,
    caller: AuthUser,
    Path(id): Path<i32>,
) -> Result<Json<serde_json::Value>, AppError> {
    caller.require("settings.write")?;
    remove(&db, id).await?;
    Ok(Json(serde_json::json!({ "deleted": true })))
}

async fn remove(db: &DatabaseConnection, id: i32) -> Result<(), AppError> {
    if find(db, id).await?.is_default {
        return Err(AppError::Conflict(
            "the default environment cannot be deleted",
        ));
    }
    // No DB-level FK, so enforce referential integrity here.
    if assignments(db).await?.contains(&Some(id)) {
        return Err(AppError::Conflict("people still use this environment"));
    }
    environment::Entity::delete_by_id(id).exec(db).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto;
    use crate::entities::agent_credential;
    use crate::migration::Migrator;
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine;
    use sea_orm::{ConnectOptions, Database};
    use sea_orm_migration::MigratorTrait;

    const BUNDLE: &str = "schema_version = 1\n[[projects]]\nname = \"web\"\nremote = \"r\"\n";

    async fn setup() -> DatabaseConnection {
        let mut opts = ConnectOptions::new("sqlite::memory:");
        opts.max_connections(1);
        let db = Database::connect(opts).await.unwrap();
        Migrator::up(&db, None).await.unwrap();
        db
    }

    async fn make_user(db: &DatabaseConnection, name: &str) -> i32 {
        crate::service::create(db, name, None, "pw", false, None)
            .await
            .unwrap()
            .id
    }

    /// Counts are what an admin judges a change by, and the people without a
    /// choice are the ones a plain lookup by id would miss.
    #[tokio::test]
    async fn people_without_a_choice_count_for_the_default() {
        let db = setup().await;
        let ann = make_user(&db, "ann").await;
        make_user(&db, "ben").await;
        environments::assign_new(&db, ann, BUNDLE, "codex").await;
        let people = assignments(&db).await.unwrap();

        let default = response(environments::default(&db).await.unwrap(), &people);
        assert_eq!(default.people, 1);
        let own = environments::for_user_id(&db, ann).await.unwrap();
        let own = response(own, &people);
        assert_eq!((own.people, own.projects), (1, vec!["web".to_string()]));
    }

    #[tokio::test]
    async fn a_change_leaves_the_absent_fields_alone() {
        let db = setup().await;
        let id = environments::default(&db).await.unwrap().id;
        let agents = UpdateEnvironmentRequest {
            agents: Some(vec!["opencode".into(), "claude".into()]),
            ..Default::default()
        };
        write(&db, id, agents).await.unwrap();
        let bundle = UpdateEnvironmentRequest {
            bundle: Some(BUNDLE.into()),
            ..Default::default()
        };
        let env = write(&db, id, bundle).await.unwrap();
        assert_eq!(env.agents, "claude,opencode");
        assert_eq!(env.name, "Default");
        assert_eq!(env.bundle, BUNDLE.trim());
    }

    /// The sentence an admin reads before inviting somebody is built from this.
    #[tokio::test]
    async fn a_choice_tells_what_a_person_will_find() {
        let db = setup().await;
        let mut ann = crate::service::create(&db, "ann", None, "pw", false, None)
            .await
            .unwrap();
        let caller = |user: &user::Model, permission: &str| AuthUser {
            user: user.clone(),
            auth_method: crate::auth::SessionAuthMethod::Password,
            perms: crate::rbac::Perms::from_role(Some(&crate::entities::role::Model {
                id: 0,
                name: "t".to_string(),
                description: None,
                permissions: crate::rbac::encode(&[permission.to_string()]),
                is_system: false,
                created_at: Utc::now(),
            })),
        };
        let bundle =
            |agent: &str| format!("{BUNDLE}[settings.session]\ndefault_tool = \"{agent}\"\n");
        environments::assign_new(&db, ann.id, &bundle("codex"), "codex").await;
        ann.id = make_user(&db, "ben").await;
        environments::assign_new(&db, ann.id, &bundle("our-own"), "").await;

        assert!(choices(State(db.clone()), caller(&ann, "users.read"))
            .await
            .is_err());
        assert!(choices(State(db.clone()), caller(&ann, "users.write"))
            .await
            .is_ok());
        let shown = choices_for(&db, true).await.unwrap();
        let facts: Vec<_> = shown
            .iter()
            .map(|c| (c.agent.label.as_str(), c.agent.installed, c.agent.ready))
            .collect();
        assert_eq!(
            facts,
            [
                ("Claude", false, Some(false)),
                ("Codex", true, Some(false)),
                ("our-own", true, None)
            ]
        );
        assert_eq!(shown[1].projects, ["web"]);
        assert!(shown[0].is_default && !shown[1].has_git_login);
    }

    /// A key counts only for the agent it signs in, and OpenCode needs none.
    #[tokio::test]
    async fn a_person_is_asked_for_a_key_only_when_the_agent_needs_one() {
        let _key = crypto::guard_key_env();
        std::env::set_var("CITYHALL_SECRET_KEY", B64.encode([9u8; 32]));
        let db = setup().await;
        let id = make_user(&db, "ann").await;
        let ann = user::Entity::find_by_id(id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let found = contents(&db, &ann, true).await.unwrap();
        assert!(found.projects.is_empty() && !found.agent.installed);
        assert_eq!(found.agent.ready, Some(false));

        let own_key = |env_var: &str| agent_credential::ActiveModel {
            user_id: Set(id),
            env_var: Set(env_var.to_string()),
            value_encrypted: Set(
                crypto::encrypt("sk-test", &agent_credentials::aad(id, env_var)).unwrap(),
            ),
            updated_at: Set(Utc::now()),
        };
        own_key("OPENAI_API_KEY").insert(&db).await.unwrap();
        assert_eq!(
            contents(&db, &ann, true).await.unwrap().agent.ready,
            Some(false),
            "a Codex key does not sign Claude in"
        );
        let claude = own_key("ANTHROPIC_API_KEY").insert(&db).await.unwrap();
        assert_eq!(
            contents(&db, &ann, true).await.unwrap().agent.ready,
            Some(true)
        );
        let mut unreadable = claude.into_active_model();
        unreadable.value_encrypted = Set("x".to_string());
        unreadable.update(&db).await.unwrap();
        assert_eq!(
            contents(&db, &ann, true).await.unwrap().agent.ready,
            Some(false),
            "a start leaves out a key it cannot decrypt"
        );

        let env = environments::default(&db).await.unwrap();
        for (value, ready) in [("sk-test", true), ("  ", false)] {
            let file = vec![("ANTHROPIC_API_KEY".to_string(), value.to_string())];
            let keys = AgentEnv::default().merge_operator(file);
            assert_eq!(
                start_agent(&env.agents, "", &keys).ready,
                Some(ready),
                "{value:?}"
            );
        }

        let ben = make_user(&db, "ben").await;
        let bundle = format!("{BUNDLE}[settings.session]\ndefault_tool = \"opencode\"\n");
        environments::assign_new(&db, ben, &bundle, "opencode").await;
        let ben = user::Entity::find_by_id(ben)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let unsent = contents(&db, &ben, false).await.unwrap();
        assert!(unsent.projects.is_empty() && unsent.agent.label == "Claude");
        let found = contents(&db, &ben, true).await.unwrap();
        assert_eq!(found.projects, ["web"]);
        assert_eq!(
            (
                found.agent.label.as_str(),
                found.agent.installed,
                found.agent.ready
            ),
            ("OpenCode", true, Some(true))
        );
        // The pages read these names.
        assert_eq!(
            serde_json::to_value(&found).unwrap(),
            serde_json::json!({
                "projects": ["web"], "agent": "OpenCode",
                "agent_installed": true, "agent_ready": true,
            })
        );
    }

    /// Nothing of a refused change is kept, not even its valid half.
    #[tokio::test]
    async fn an_invalid_field_refuses_the_whole_change() {
        let db = setup().await;
        let before = environments::default(&db).await.unwrap();
        for bad in [
            UpdateEnvironmentRequest {
                name: Some("Team".into()),
                bundle: Some("schema_version = 1\n[git]\n".into()),
                agents: None,
            },
            UpdateEnvironmentRequest {
                name: Some("Team".into()),
                bundle: None,
                agents: Some(vec!["nope".into()]),
            },
        ] {
            assert!(write(&db, before.id, bad).await.is_err());
        }
        assert_eq!(environments::default(&db).await.unwrap(), before);
    }

    #[tokio::test]
    async fn names_are_unique_and_never_empty() {
        let db = setup().await;
        assert!(checked_name(&db, "  ", None).await.is_err());
        assert!(checked_name(&db, &"x".repeat(61), None).await.is_err());
        assert!(checked_name(&db, " Default ", None).await.is_err());
        // Saving an environment under its own name is not a conflict.
        let id = environments::default(&db).await.unwrap().id;
        assert_eq!(
            checked_name(&db, " Default ", Some(id)).await.unwrap(),
            "Default"
        );
    }

    #[tokio::test]
    async fn neither_the_default_nor_one_in_use_can_be_deleted() {
        let db = setup().await;
        let default = environments::default(&db).await.unwrap().id;
        assert!(remove(&db, default).await.is_err());

        let ann = make_user(&db, "ann").await;
        environments::assign_new(&db, ann, "", "").await;
        let own = environments::for_user_id(&db, ann).await.unwrap().id;
        assert!(remove(&db, own).await.is_err());

        user::Entity::delete_by_id(ann).exec(&db).await.unwrap();
        remove(&db, own).await.unwrap();
        assert!(find(&db, own).await.is_err());
    }
}
