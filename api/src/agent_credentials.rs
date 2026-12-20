//! Per-user coding-agent credentials, forwarded into a workspace as
//! environment variables (#16).
//!
//! Storage mirrors the git credential (#43): one encrypted row per user per
//! variable, never read back out to a client. Delivery differs, because the aoe
//! config bundle cannot carry these: aoe deserializes the bundle into a fixed
//! struct with no `deny_unknown_fields`, so an invented section is parsed and
//! silently dropped. Environment injection at container create is what reaches
//! the agent processes without an aoe-side change.
//!
//! Which variables are storable is a closed catalog rather than a denylist. The
//! values become the workspace's environment, so anything not named here (from
//! `PATH` and `LD_PRELOAD` to CityHall's own `AOE_CITYHALL_BUNDLE_TOKEN`) would
//! be a way to reconfigure the workspace from a credential form.

use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use sha2::{Digest, Sha256};

use crate::crypto::{self, Secret};
use crate::entities::agent_credential;
use crate::error::AppError;

/// Longest value accepted. Provider keys and OAuth tokens are far shorter; the
/// cap exists so a credential form cannot be used to push an unbounded blob
/// through into a container environment.
const MAX_VALUE_LEN: usize = 8 * 1024;

/// One storable credential.
pub struct CredentialKind {
    pub env_var: &'static str,
    pub label: &'static str,
    /// Variables of one provider are alternatives for the same login.
    pub provider: &'static str,
}

/// Every variable a user may store, and nothing else.
pub const CATALOG: &[CredentialKind] = &[
    CredentialKind {
        env_var: "ANTHROPIC_API_KEY",
        label: "Anthropic API key (Claude)",
        provider: "anthropic",
    },
    CredentialKind {
        env_var: "ANTHROPIC_AUTH_TOKEN",
        label: "Anthropic auth token (Claude via a gateway)",
        provider: "anthropic",
    },
    CredentialKind {
        env_var: "CLAUDE_CODE_OAUTH_TOKEN",
        label: "Claude Code OAuth token (subscription login)",
        provider: "anthropic",
    },
    CredentialKind {
        env_var: "OPENAI_API_KEY",
        label: "OpenAI API key (Codex)",
        provider: "openai",
    },
    CredentialKind {
        env_var: "GEMINI_API_KEY",
        label: "Gemini API key",
        provider: "gemini",
    },
    CredentialKind {
        env_var: "OPENROUTER_API_KEY",
        label: "OpenRouter API key (OpenCode)",
        provider: "openrouter",
    },
];

/// What one stored credential's ciphertext is bound to.
///
/// Shared so the three places that decrypt one (the workspace start path below,
/// the owner's status view in `handlers::agent_credentials`, and rotation in
/// `crate::secrets`) cannot disagree about the binding and read each other's
/// rows as unusable.
pub fn aad(user_id: i32, env_var: &str) -> crypto::Aad {
    crypto::Aad::AgentCredential {
        user_id,
        env_var: env_var.to_string(),
    }
}

/// The catalog entry for `env_var`, matched exactly. Case-sensitive: environment
/// variable names are, and a lenient match here would let `path` through as
/// `PATH` on a case-insensitive comparison.
pub fn lookup(env_var: &str) -> Option<&'static CredentialKind> {
    CATALOG.iter().find(|k| k.env_var == env_var)
}

/// Normalize and check a submitted value, or explain why it is unusable.
///
/// Outer whitespace goes: keys are pasted, and a trailing newline is a
/// copy-paste artifact rather than part of the secret.
///
/// A NUL byte cannot exist in a process environment at all. An interior newline
/// or carriage return cannot survive the docker backend either, which delivers
/// these through a line-oriented `--env-file`, where one value spanning two
/// lines would silently become two wrong variables. No provider key contains
/// one, so both are rejected here rather than corrupting a container start.
pub fn validate_value(value: &str) -> Result<String, AppError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(AppError::BadRequest("a value is required"));
    }
    if value.contains('\0') {
        return Err(AppError::BadRequest(
            "a credential value cannot contain a NUL byte",
        ));
    }
    if value.contains('\n') || value.contains('\r') {
        return Err(AppError::BadRequest(
            "a credential value cannot contain a line break",
        ));
    }
    if value.len() > MAX_VALUE_LEN {
        return Err(AppError::BadRequest("credential value is too long"));
    }
    Ok(value.to_string())
}

/// A user's credentials, resolved into what a backend needs to inject.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentEnv {
    /// Sorted by variable name, so the fingerprint of an unchanged set is
    /// stable no matter what order the rows came back in.
    pub pairs: Vec<(String, Secret)>,
    /// Identifies this exact set of values to a backend, so a credential change
    /// is detectable as drift. Empty when there are no credentials, which is
    /// what a container predating this feature reports, so those are not
    /// recreated on upgrade.
    pub fingerprint: String,
}

impl AgentEnv {
    fn new(pairs: Vec<(String, Secret)>) -> Self {
        let fingerprint = fingerprint(&pairs);
        Self { pairs, fingerprint }
    }

    /// Layer deployment-wide variables over a user's credentials. An operator
    /// value replaces a user credential of the same name, so a gateway pair
    /// configured for the whole deployment cannot be shadowed by a stored key
    /// that needs a different endpoint. Names and values are validated like a
    /// stored credential; an unusable entry is skipped with a warning rather
    /// than failing the workspace.
    pub fn merge_operator(mut self, extra: Vec<(String, String)>) -> Self {
        for (name, value) in extra {
            let name_ok = {
                let mut chars = name.chars();
                chars
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
            };
            match validate_value(&value) {
                Ok(value) if name_ok => {
                    self.pairs.retain(|(existing, _)| existing != &name);
                    self.pairs.push((name, Secret::new(value)));
                }
                _ => tracing::warn!(
                    env_var = %name,
                    "skipping an unusable deployment workspace environment entry"
                ),
            }
        }
        self.pairs.sort_by(|a, b| a.0.cmp(&b.0));
        self.fingerprint = fingerprint(&self.pairs);
        self
    }

    /// Add an environment's shared keys for the providers that have none yet.
    ///
    /// By provider rather than by variable: an agent given two variables picks
    /// one by its own rules, so a shared API key next to a person's own
    /// subscription token could win over it.
    pub fn with_shared(mut self, shared: Vec<(String, Secret)>) -> Self {
        let provider = |name: &str| lookup(name).map(|kind| kind.provider);
        let taken: Vec<&str> = self
            .pairs
            .iter()
            .filter_map(|(name, _)| provider(name))
            .collect();
        self.pairs.extend(
            shared
                .into_iter()
                .filter(|(name, _)| provider(name).is_some_and(|p| !taken.contains(&p))),
        );
        self.pairs.sort_by(|a, b| a.0.cmp(&b.0));
        self.fingerprint = fingerprint(&self.pairs);
        self
    }
}

/// Hex SHA-256 over the sorted `name=value` pairs, or empty for none.
///
/// Computed rather than stored as a revision counter on the workspace row: there
/// is then nothing to keep in step with the rows it describes, no increment to
/// make transactional, and no lost update when two writes race.
fn fingerprint(pairs: &[(String, Secret)]) -> String {
    if pairs.is_empty() {
        return String::new();
    }
    let mut hasher = Sha256::new();
    for (name, value) in pairs {
        hasher.update(name.as_bytes());
        hasher.update(b"=");
        hasher.update(value.expose().as_bytes());
        hasher.update(b"\n");
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Load and decrypt `user_id`'s credentials.
///
/// Called on the reconcile path only, never before the endpoint cache lookup:
/// the proxy calls `ensure_started` for every request and almost always returns
/// a cached address, so decrypting here would run a query and several AES-GCM
/// decryptions per proxied request for a value used only when a container is
/// actually created.
///
/// A row that will not decrypt is skipped rather than failing the workspace. A
/// `CITYHALL_SECRET_KEY` rotation would otherwise cost the user their whole
/// workspace, not just the credential; this matches how the bundle's git table
/// handles the same case.
pub async fn materialize(db: &DatabaseConnection, user_id: i32) -> Result<AgentEnv, AppError> {
    let rows = agent_credential::Entity::find()
        .filter(agent_credential::Column::UserId.eq(user_id))
        .order_by_asc(agent_credential::Column::EnvVar)
        .all(db)
        .await?;

    let mut pairs = Vec::with_capacity(rows.len());
    for row in rows {
        // A row for a variable dropped from the catalog since it was stored
        // must not keep being injected.
        if lookup(&row.env_var).is_none() {
            tracing::warn!(
                user_id,
                env_var = %row.env_var,
                "stored agent credential is not in the catalog, skipping it"
            );
            continue;
        }
        // Bound to this user and variable, so a row moved here from another
        // user's is skipped like any other undecryptable value rather than
        // injected. Computed before the match so `row.env_var` can move into
        // the pair.
        let aad = aad(user_id, &row.env_var);
        match crypto::decrypt(&row.value_encrypted, &aad) {
            Ok(value) => pairs.push((row.env_var, Secret::new(value))),
            Err(e) => tracing::warn!(
                user_id,
                env_var = %row.env_var,
                "agent credential could not be decrypted, starting the workspace without it: {e}"
            ),
        }
    }
    Ok(AgentEnv::new(pairs))
}

/// Whether a stored value decrypts as the credential `aad` describes.
///
/// Reported to the owner so the UI cannot claim a credential is configured while
/// the workspace silently drops it. Takes the binding rather than the ciphertext
/// alone: without it a caller holding only a column value could report someone
/// else's credential as usable, which is the confusion this whole change removes.
pub fn usable(value_encrypted: &str, aad: &crypto::Aad) -> bool {
    crypto::decrypt(value_encrypted, aad).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_closed() {
        assert!(lookup("ANTHROPIC_API_KEY").is_some());
        // The variables that would let a credential form reconfigure the
        // workspace, or steal its bundle.
        assert!(lookup("PATH").is_none());
        assert!(lookup("LD_PRELOAD").is_none());
        assert!(lookup("HOME").is_none());
        assert!(lookup("AOE_CITYHALL_BUNDLE_TOKEN").is_none());
        // Storable would mean a user could choose what their own workspace
        // installs at boot, which is the operator's setting, not theirs.
        assert!(lookup(crate::agents::ENV_VAR).is_none());
        // Case-sensitive, so a lowercase spelling is not a way in.
        assert!(lookup("anthropic_api_key").is_none());
    }

    /// The binding for a credential is `agent-credential:<user>:<env_var>`, so a
    /// name containing the separator could make two different rows authenticate
    /// against the same bytes. The catalog is closed, which is what makes the
    /// plain string encoding safe; this pins that.
    #[test]
    fn catalog_names_cannot_break_the_binding() {
        assert!(CATALOG.iter().all(|k| !k.env_var.contains(':')));
    }

    #[test]
    fn catalog_has_no_duplicates() {
        let mut names: Vec<&str> = CATALOG.iter().map(|k| k.env_var).collect();
        names.sort_unstable();
        let count = names.len();
        names.dedup();
        assert_eq!(names.len(), count);
    }

    #[test]
    fn values_are_trimmed_and_bounded() {
        assert_eq!(validate_value("  sk-abc\n").unwrap(), "sk-abc");
        assert!(validate_value("   ").is_err());
        assert!(validate_value("sk-\0abc").is_err());
        // Would split into two variables in a docker --env-file.
        assert!(validate_value("sk-abc\ninjected=1").is_err());
        assert!(validate_value("sk-abc\rinjected=1").is_err());
        assert!(validate_value(&"x".repeat(MAX_VALUE_LEN + 1)).is_err());
    }

    fn env(pairs: &[(&str, &str)]) -> AgentEnv {
        AgentEnv::new(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), Secret::new(v.to_string())))
                .collect(),
        )
    }

    fn operator(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn exposed<'a>(env: &'a AgentEnv, name: &str) -> Option<&'a str> {
        env.pairs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, value)| value.expose())
    }

    #[test]
    fn operator_gateway_pair_overrides_user_credentials() {
        let user = env(&[
            ("ANTHROPIC_API_KEY", "user-claude-key"),
            ("OPENAI_API_KEY", "user-openai-key"),
        ]);
        let merged = user.clone().merge_operator(operator(&[
            ("OPENAI_BASE_URL", "https://gateway.example/v1"),
            ("OPENAI_API_KEY", "operator-openai-key"),
        ]));

        assert_eq!(merged.pairs.len(), 3);
        assert_eq!(
            exposed(&merged, "OPENAI_API_KEY"),
            Some("operator-openai-key")
        );
        assert_eq!(
            exposed(&merged, "OPENAI_BASE_URL"),
            Some("https://gateway.example/v1")
        );
        assert_eq!(
            exposed(&merged, "ANTHROPIC_API_KEY"),
            Some("user-claude-key")
        );
        assert_ne!(merged.fingerprint, user.fingerprint);
        assert_eq!(user.clone().merge_operator(Vec::new()), user);

        let changed = user.merge_operator(operator(&[
            ("OPENAI_BASE_URL", "https://other-gateway.example/v1"),
            ("OPENAI_API_KEY", "operator-openai-key"),
        ]));
        assert_ne!(merged.fingerprint, changed.fingerprint);

        let debug = format!("{merged:?}");
        for value in [
            "user-claude-key",
            "operator-openai-key",
            "https://gateway.example/v1",
        ] {
            assert!(!debug.contains(value), "operator value leaked into Debug");
        }
    }

    #[test]
    fn invalid_operator_entries_are_skipped() {
        let merged = env(&[("OPENAI_API_KEY", "user-key")]).merge_operator(operator(&[
            ("1INVALID", "value"),
            ("BAD-NAME", "value"),
            ("NON_ASCII_É", "value"),
            ("EMPTY", "   "),
            ("MULTILINE", "one\ntwo"),
            ("NUL", "one\0two"),
            // An invalid override must not erase the valid user credential.
            ("OPENAI_API_KEY", "\n"),
            ("_VALID_2", "  accepted  "),
        ]));

        assert_eq!(merged.pairs.len(), 2);
        assert_eq!(exposed(&merged, "OPENAI_API_KEY"), Some("user-key"));
        assert_eq!(exposed(&merged, "_VALID_2"), Some("accepted"));
    }

    fn shared(pairs: &[(&str, &str)]) -> Vec<(String, Secret)> {
        env(pairs).pairs
    }

    #[test]
    fn a_shared_key_fills_only_a_provider_without_a_key() {
        let all = shared(&[
            ("ANTHROPIC_API_KEY", "shared-claude"),
            ("OPENAI_API_KEY", "shared-openai"),
            ("GEMINI_API_KEY", "shared-gemini"),
        ]);
        let env = env(&[("CLAUDE_CODE_OAUTH_TOKEN", "own-claude")])
            .merge_operator(operator(&[
                ("OPENAI_API_KEY", "operator-openai"),
                // Configures Gemini without being a key for it.
                ("GOOGLE_GEMINI_BASE_URL", "https://gateway.example"),
            ]))
            .with_shared(all);

        assert_eq!(exposed(&env, "ANTHROPIC_API_KEY"), None);
        assert_eq!(exposed(&env, "CLAUDE_CODE_OAUTH_TOKEN"), Some("own-claude"));
        assert_eq!(exposed(&env, "OPENAI_API_KEY"), Some("operator-openai"));
        assert_eq!(exposed(&env, "GEMINI_API_KEY"), Some("shared-gemini"));
    }

    /// Otherwise the update that brings shared access would recreate every
    /// running workspace.
    #[test]
    fn nothing_shared_leaves_the_fingerprint_alone() {
        let own = env(&[("OPENAI_API_KEY", "k"), ("ANTHROPIC_API_KEY", "k")]);
        let before = own.clone().merge_operator(Vec::new());
        assert_eq!(before.clone().with_shared(Vec::new()), before);
        assert_eq!(env(&[]).with_shared(Vec::new()).fingerprint, "");
    }

    #[test]
    fn no_credentials_fingerprints_empty() {
        // A container created before this feature carries no fingerprint at
        // all, which reads back as empty. If this were a hash of nothing,
        // every such container would be recreated once on upgrade.
        assert_eq!(env(&[]).fingerprint, "");
    }

    #[test]
    fn fingerprint_tracks_the_values() {
        let a = env(&[("ANTHROPIC_API_KEY", "one")]);
        assert_ne!(a.fingerprint, "");
        assert_eq!(
            a.fingerprint,
            env(&[("ANTHROPIC_API_KEY", "one")]).fingerprint
        );
        // A changed value, a renamed variable, and an added variable all differ.
        assert_ne!(
            a.fingerprint,
            env(&[("ANTHROPIC_API_KEY", "two")]).fingerprint
        );
        assert_ne!(a.fingerprint, env(&[("OPENAI_API_KEY", "one")]).fingerprint);
        assert_ne!(
            a.fingerprint,
            env(&[("ANTHROPIC_API_KEY", "one"), ("OPENAI_API_KEY", "two")]).fingerprint
        );
    }

    #[test]
    fn fingerprint_does_not_confuse_name_and_value_boundaries() {
        // Without a separator between pairs, ("AB", "C") and ("A", "BC") would
        // hash the same bytes.
        assert_ne!(
            fingerprint(&[("AB".to_string(), Secret::new("C".to_string()))]),
            fingerprint(&[("A".to_string(), Secret::new("BC".to_string()))])
        );
    }
}
