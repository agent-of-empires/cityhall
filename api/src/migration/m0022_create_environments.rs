use sea_orm_migration::prelude::*;
use sea_orm_migration::schema::*;

use super::m0001_create_users::Users;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(Environments::Table)
                    .if_not_exists()
                    .col(pk_auto(Environments::Id))
                    .col(string(Environments::Name).unique_key())
                    .col(boolean(Environments::IsDefault))
                    .col(text(Environments::Bundle))
                    .col(timestamp_with_time_zone_null(Environments::BundleUpdatedAt))
                    .col(string(Environments::Agents))
                    .to_owned(),
            )
            .await?;

        // What every workspace used until now becomes "Default". Either source
        // row may be missing on an install that never saved that form. The old
        // table and column stay in place, unread, so the data survives an
        // upgrade that has to be undone by hand; a later release drops them.
        manager
            .get_connection()
            .execute_unprepared(
                "INSERT INTO environments (name, is_default, bundle, bundle_updated_at, agents) \
                 SELECT 'Default', TRUE, \
                 COALESCE((SELECT bundle FROM workspace_config WHERE id = 1), ''), \
                 (SELECT updated_at FROM workspace_config WHERE id = 1), \
                 COALESCE((SELECT agents FROM workspace_settings WHERE id = 1), '')",
            )
            .await?;

        // Null means the default environment, so existing people and every way
        // of creating one need no change. No DB-level FK, for the same reason
        // as `role_id`: SQLite cannot add one via ALTER.
        manager
            .alter_table(
                Table::alter()
                    .table(Users::Table)
                    .add_column(integer_null(Users::EnvironmentId))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Users::Table)
                    .drop_column(Users::EnvironmentId)
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(Table::drop().table(Environments::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum Environments {
    Table,
    Id,
    Name,
    IsDefault,
    Bundle,
    BundleUpdatedAt,
    Agents,
}
