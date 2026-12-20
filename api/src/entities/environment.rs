use sea_orm::entity::prelude::*;

/// A named set of configuration a person's workspace is provisioned with.
///
/// `bundle` is opaque TOML: aoe defines the settings schema, so aoe owns the
/// format. CityHall stores it, composes the per-user `[git]` section onto it
/// when serving, and never parses the settings keys itself.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "environments")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    #[sea_orm(unique)]
    pub name: String,
    /// True for the one environment that people without their own choice use.
    pub is_default: bool,
    pub bundle: String,
    /// When `bundle` was last saved; `None` until an admin saves one.
    pub bundle_updated_at: Option<DateTimeUtc>,
    /// Coding agents a workspace should arrive with, as the comma-joined
    /// canonical form produced by `crate::agents::canonicalize`. Empty means
    /// users install their own.
    pub agents: String,
    /// When somebody who could read the shared access last left; see
    /// `crate::shared_access::person_leaves`.
    pub person_left_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
