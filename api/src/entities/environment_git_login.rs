use sea_orm::entity::prelude::*;

/// The git login everybody in an environment shares, for HTTPS remotes. The
/// counterpart of a person's own `super::git_credential`.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "environment_git_logins")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub environment_id: i32,
    pub host: String,
    pub username: String,
    pub token_encrypted: String,
    /// Username of who saved it, kept as text so it outlives the account.
    pub set_by: String,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
