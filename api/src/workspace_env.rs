//! Deployment-wide environment applied to every workspace.
//!
//! CityHall injects per-user agent credentials, but a gateway that needs both a
//! base URL and a key cannot be expressed by the credential catalog alone
//! (`OPENAI_API_KEY` without `OPENAI_BASE_URL` falls back to another provider's
//! endpoint). An operator can therefore point `WORKSPACE_ENV_FILE` at a
//! `KEY=VALUE` file; its entries are merged over each user's credentials on the
//! reconcile paths, so they reach every workspace the way a stored credential
//! does, and a change to the file recreates workspaces through the existing env
//! fingerprint drift.
//!
//! The file is read by CityHall, never by a workspace, and its values are
//! never logged.

use std::path::Path;

use crate::error::AppError;

/// Names the `KEY=VALUE` file whose entries every workspace receives.
pub const ENV_FILE_VAR: &str = "WORKSPACE_ENV_FILE";

/// The configured extra variables, in file order. Empty when unset or when the
/// file holds no entries. A configured but unreadable file fails reconciliation
/// rather than looking like an intentional removal and recreating a working
/// workspace without its operator-provided environment.
pub fn extra() -> Result<Vec<(String, String)>, AppError> {
    let Some(path) = std::env::var_os(ENV_FILE_VAR) else {
        return Ok(Vec::new());
    };
    let path = Path::new(&path);
    if path.as_os_str().is_empty() {
        return Ok(Vec::new());
    }
    read(path)
}

fn read(path: &Path) -> Result<Vec<(String, String)>, AppError> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        AppError::WorkspaceUnavailable(format!(
            "{ENV_FILE_VAR} could not be read ({}): {e}; refusing to reconcile workspaces without its configured environment",
            path.display()
        ))
    })?;
    Ok(parse(&text))
}

/// Parse `KEY=VALUE` lines. Blank lines and `#` comments are skipped; a line
/// without `=` is reported and dropped. The value keeps everything after the
/// first `=`. Surrounding whitespace and value validity are handled when the
/// entries are merged into `AgentEnv`, using the same rules as a credential.
fn parse(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            tracing::warn!("{ENV_FILE_VAR} line without '=' ignored");
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            tracing::warn!("{ENV_FILE_VAR} line with an empty variable name ignored");
            continue;
        }
        out.push((name.to_string(), value.to_string()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_comments_blanks_and_values_with_equals() {
        let pairs = parse("# comment\n\nOPENAI_BASE_URL=https://tokenharbor.ai/v1\nODD=a=b= c\n");
        assert_eq!(
            pairs,
            vec![
                (
                    "OPENAI_BASE_URL".to_string(),
                    "https://tokenharbor.ai/v1".to_string()
                ),
                ("ODD".to_string(), "a=b= c".to_string()),
            ]
        );
    }

    #[test]
    fn malformed_lines_are_dropped() {
        assert_eq!(
            parse("NOPE\n=missing-name\nA=1\n"),
            vec![("A".to_string(), "1".to_string())]
        );
    }

    #[test]
    fn rereading_a_changed_file_changes_the_agent_env_fingerprint() {
        let path = std::env::temp_dir().join(format!(
            "cityhall-workspace-env-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, "OPENAI_BASE_URL=https://one.example/v1\n").unwrap();
        let first =
            crate::agent_credentials::AgentEnv::default().merge_operator(read(&path).unwrap());

        std::fs::write(&path, "OPENAI_BASE_URL=https://two.example/v1\n").unwrap();
        let second =
            crate::agent_credentials::AgentEnv::default().merge_operator(read(&path).unwrap());

        std::fs::remove_file(&path).unwrap();
        assert_eq!(first.pairs.len(), 1);
        assert_ne!(first.fingerprint, second.fingerprint);
    }

    #[test]
    fn an_unreadable_file_fails_instead_of_removing_environment() {
        let path = std::env::temp_dir().join(format!(
            "cityhall-missing-workspace-env-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let error = read(&path).unwrap_err();

        assert!(matches!(error, AppError::WorkspaceUnavailable(_)));
        assert!(error.to_string().contains(ENV_FILE_VAR));
        assert!(error.to_string().contains("refusing to reconcile"));
    }
}
