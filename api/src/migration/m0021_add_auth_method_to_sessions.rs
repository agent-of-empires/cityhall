use sea_orm_migration::prelude::*;
use sea_orm_migration::schema::*;

use super::m0002_create_sessions::Sessions;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Existing sessions have no authentication provenance. Treat them as
        // password sessions so an SSO-only deployment cannot release their
        // forced-password-change gate merely because the account is linked.
        manager
            .alter_table(
                Table::alter()
                    .table(Sessions::Table)
                    .add_column(string(Sessions::AuthMethod).default("password"))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Sessions::Table)
                    .drop_column(Sessions::AuthMethod)
                    .to_owned(),
            )
            .await
    }
}
