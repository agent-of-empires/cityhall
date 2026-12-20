use sea_orm_migration::prelude::*;
use sea_orm_migration::schema::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // One row per variable, like `agent_credentials`, so two admins saving
        // different keys cannot lose each other's.
        manager
            .create_table(
                Table::create()
                    .table(EnvironmentAgentKeys::Table)
                    .if_not_exists()
                    .col(integer(EnvironmentAgentKeys::EnvironmentId))
                    .col(string(EnvironmentAgentKeys::EnvVar))
                    .col(text(EnvironmentAgentKeys::ValueEncrypted))
                    .col(string(EnvironmentAgentKeys::SetBy))
                    .col(timestamp_with_time_zone(EnvironmentAgentKeys::UpdatedAt))
                    .primary_key(
                        Index::create()
                            .col(EnvironmentAgentKeys::EnvironmentId)
                            .col(EnvironmentAgentKeys::EnvVar),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .from(
                                EnvironmentAgentKeys::Table,
                                EnvironmentAgentKeys::EnvironmentId,
                            )
                            .to(Environments::Table, Environments::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .create_table(
                Table::create()
                    .table(EnvironmentGitLogins::Table)
                    .if_not_exists()
                    .col(integer(EnvironmentGitLogins::EnvironmentId).primary_key())
                    .col(string(EnvironmentGitLogins::Host))
                    .col(string(EnvironmentGitLogins::Username))
                    .col(text(EnvironmentGitLogins::TokenEncrypted))
                    .col(string(EnvironmentGitLogins::SetBy))
                    .col(timestamp_with_time_zone(EnvironmentGitLogins::UpdatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .from(
                                EnvironmentGitLogins::Table,
                                EnvironmentGitLogins::EnvironmentId,
                            )
                            .to(Environments::Table, Environments::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Environments::Table)
                    .add_column(timestamp_with_time_zone_null(Environments::PersonLeftAt))
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Environments::Table)
                    .drop_column(Environments::PersonLeftAt)
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(Table::drop().table(EnvironmentGitLogins::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(EnvironmentAgentKeys::Table).to_owned())
            .await
    }
}

#[derive(DeriveIden)]
enum Environments {
    Table,
    Id,
    PersonLeftAt,
}

#[derive(DeriveIden)]
enum EnvironmentAgentKeys {
    Table,
    EnvironmentId,
    EnvVar,
    ValueEncrypted,
    SetBy,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum EnvironmentGitLogins {
    Table,
    EnvironmentId,
    Host,
    Username,
    TokenEncrypted,
    SetBy,
    UpdatedAt,
}
