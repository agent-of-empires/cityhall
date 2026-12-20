use sea_orm::entity::prelude::*;

/// One agent credential everybody in an environment shares. Stored and injected
/// like `super::agent_credential`, which a person's own one is.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "environment_agent_keys")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub environment_id: i32,
    /// Always one of `crate::agent_credentials::CATALOG`.
    #[sea_orm(primary_key, auto_increment = false)]
    pub env_var: String,
    pub value_encrypted: String,
    /// Username of who saved it, kept as text so it outlives the account.
    pub set_by: String,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
