//! Docker CLI workspace backend.
//!
//! Shells out to the `docker` binary (override with `CONTAINER_CLI`, e.g.
//! `podman`) rather than a docker API crate: the aoe ecosystem already drives
//! containers through the CLI, it needs no extra dependencies, and only
//! structured output (`--format '{{json .}}'`) is parsed.
//!
//! Two addressing modes:
//! - Published (default): CityHall runs natively on the docker host and
//!   reaches workspaces through loopback-published ephemeral ports.
//! - Shared network (`WORKSPACE_DOCKER_NETWORK`): CityHall itself runs in a
//!   container on the named docker network (socket mounted); workspaces join
//!   that network with no published ports and are dialed by container DNS.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use tokio::process::Command;

use super::{
    daemon_token, foreground_flag, plaintext_flag, proxy_allowed_host, proxy_allowed_origin,
    wait_ready, Begin, Orchestrator, OrchestratorError, ProvisioningRegistry, TelemetryPolicy,
    UsageReport, WorkspaceMode, WorkspaceRuntime, WorkspaceSpec, WorkspaceStatus, WorkspaceUsage,
};

/// Port aoe serves on inside the workspace container.
const AOE_PORT: u16 = 8080;
/// The `$HOME` of the reference image's user `aoe`; the per-user volume is
/// mounted here, same layout as the kubernetes backend.
const HOME_DIR: &str = "/home/aoe";
const CLI_TIMEOUT: Duration = Duration::from_secs(60);
/// Image pulls and first builds legitimately take minutes.
const PROVISION_TIMEOUT: Duration = Duration::from_secs(600);
/// Budget for the dashboard's batch reads. Short on purpose: these run on a
/// sampling interval, and a stuck daemon should leave the last good snapshot in
/// place rather than pin a sampler tick for a minute.
const BATCH_TIMEOUT: Duration = Duration::from_secs(10);
/// Why Full mode is unavailable on docker. Workspace containers share a bridge
/// network that allows container to container traffic (with or without
/// `WORKSPACE_DOCKER_NETWORK`), and docker has no network isolation between
/// workspaces, so a Full mode terminal can reach every other workspace's aoe
/// port. aoe runs `--auth token` and a peer container gets 401 without the
/// token (checked on the default bridge), but the bearer is the only barrier.
/// The refusal is deliberate; kubernetes is the supported backend for Full mode.
pub(crate) const DOCKER_FULL_MODE_BLOCKER: &str = "Full mode is unavailable on docker: workspaces share a network with no isolation between them. Use the kubernetes backend for Full mode";

/// Records a Full mode container. Absent means Composer.
const MODE_LABEL: &str = "cityhall.workspace.mode";
/// Marks every container CityHall created, and the only thing that makes a
/// container ours.
const MANAGED_FILTER: &str = "label=cityhall.managed=true";
const USER_ID_LABEL: &str = "cityhall.user_id";
/// Fingerprint of the container's daemon token. Absent on a container created
/// before per-workspace tokens (it runs `--auth none`), which is why absence is
/// drift here, unlike the other labels.
const DAEMON_TOKEN_LABEL: &str = "cityhall.workspace.daemon-token";
/// Fingerprint of the bundle token the container was created with. `docker
/// start` reuses the stored env, so a rotated token only reaches a container
/// that is recreated.
const BUNDLE_TOKEN_LABEL: &str = "cityhall.workspace.bundle-token";
const VERSION_LABEL: &str = "cityhall.workspace.version";

/// The reference workspace image build, embedded so a running CityHall can
/// build missing images without a repo checkout. It needs no build context
/// (it downloads the release tarball itself), so it is piped to
/// `docker build -`. Its `AOE_SOURCE=git` path, which compiles a commit, is
/// for an operator building by hand and is never used from here.
const AOE_IMAGE_DOCKERFILE: &str = include_str!("../../../deploy/aoe-image/Dockerfile");

pub fn container_name(user_id: i32) -> String {
    format!("cityhall-workspace-u{user_id}")
}

pub fn volume_name(user_id: i32) -> String {
    format!("cityhall-workspace-u{user_id}-data")
}

pub struct DockerCliOrchestrator {
    cli: String,
    /// Shared-network addressing mode: workspaces join this docker network
    /// (no published ports) and are dialed by container DNS name.
    network: Option<String>,
    provisioning: Arc<ProvisioningRegistry>,
}

impl DockerCliOrchestrator {
    pub fn from_env(provisioning: Arc<ProvisioningRegistry>) -> Self {
        DockerCliOrchestrator {
            cli: std::env::var("CONTAINER_CLI").unwrap_or_else(|_| "docker".to_string()),
            network: std::env::var("WORKSPACE_DOCKER_NETWORK")
                .ok()
                .filter(|n| !n.trim().is_empty()),
            provisioning,
        }
    }

    /// Run the container CLI, returning stdout on success. `NotFound` is
    /// reported as `Ok(None)` so callers can treat missing objects as state,
    /// not failure.
    async fn run(&self, args: &[&str]) -> Result<Option<String>, OrchestratorError> {
        self.run_timeout(args, CLI_TIMEOUT).await
    }

    /// [`Self::run`] with an explicit budget, for the dashboard's batch reads:
    /// they run on a poll and must fail fast, where a lifecycle command can
    /// legitimately sit for the full minute.
    async fn run_timeout(
        &self,
        args: &[&str],
        timeout: Duration,
    ) -> Result<Option<String>, OrchestratorError> {
        let mut cmd = Command::new(&self.cli);
        cmd.args(args).kill_on_drop(true);
        let output = tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| {
                OrchestratorError::Runtime(format!("{} {} timed out", self.cli, args.join(" ")))
            })?
            .map_err(|e| OrchestratorError::Runtime(format!("failed to run {}: {e}", self.cli)))?;

        if output.status.success() {
            return Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lower = stderr.to_lowercase();
        if lower.contains("no such") || lower.contains("not found") {
            return Ok(None);
        }
        Err(OrchestratorError::Runtime(format!(
            "{} {} failed: {}",
            self.cli,
            args.join(" "),
            stderr.trim()
        )))
    }

    async fn inspect(&self, name: &str) -> Result<Option<ContainerState>, OrchestratorError> {
        let out = self
            .run(&["container", "inspect", "--format", "{{json .}}", name])
            .await?;
        match out {
            Some(json) => {
                let raw: InspectOutput = serde_json::from_str(json.trim()).map_err(|e| {
                    OrchestratorError::Runtime(format!("unparseable inspect output: {e}"))
                })?;
                let labels = raw.config.labels.unwrap_or_default();
                Ok(Some(ContainerState {
                    running: raw.state.running,
                    version_label: labels.get("cityhall.workspace.version").cloned(),
                    network_label: labels.get("cityhall.workspace.network").cloned(),
                    env_label: labels.get("cityhall.workspace.env").cloned(),
                    telemetry_label: labels.get("cityhall.workspace.telemetry").cloned(),
                    agents_label: labels.get("cityhall.workspace.agents").cloned(),
                    mode_label: labels.get(MODE_LABEL).cloned(),
                    daemon_token_label: labels.get(DAEMON_TOKEN_LABEL).cloned(),
                    bundle_token_label: labels.get(BUNDLE_TOKEN_LABEL).cloned(),
                }))
            }
            None => Ok(None),
        }
    }

    /// The loopback address of the container's published aoe port.
    async fn published_addr(&self, name: &str) -> Result<String, OrchestratorError> {
        let port_arg = format!("{AOE_PORT}/tcp");
        let out = self
            .run(&["port", name, &port_arg])
            .await?
            .ok_or_else(|| OrchestratorError::Runtime(format!("container {name} not found")))?;
        parse_published_addr(&out).ok_or_else(|| {
            OrchestratorError::Runtime(format!("no published port for {name}: {out}"))
        })
    }

    async fn image_exists(&self, image: &str) -> Result<bool, OrchestratorError> {
        Ok(self
            .run(&["image", "inspect", "--format", "{{.Id}}", image])
            .await?
            .is_some())
    }

    async fn create_and_start(&self, spec: &WorkspaceSpec) -> Result<(), OrchestratorError> {
        if !self.image_exists(&spec.image).await? {
            return Err(self.provision_image(spec));
        }
        // An image from before the volume became the whole $HOME has an entrypoint
        // that would create the app dir on top of an old-layout volume, hiding its
        // data from the migration. Refuse it loudly instead of starting it.
        let label = self
            .run(&[
                "image",
                "inspect",
                "--format",
                "{{index .Config.Labels \"cityhall.home-volume\"}}",
                &spec.image,
            ])
            .await?
            .unwrap_or_default();
        require_home_volume_label(&spec.image, &label)?;
        if let Some(net) = &self.network {
            // Surface a clear error now instead of `docker run`'s "not found"
            // (which run() would misread as a missing container).
            if self
                .run(&["network", "inspect", "--format", "{{.Id}}", net])
                .await?
                .is_none()
            {
                return Err(OrchestratorError::Runtime(format!(
                    "docker network '{net}' (WORKSPACE_DOCKER_NETWORK) does not exist"
                )));
            }
        }
        let volume = volume_name(spec.user_id);
        self.run(&[
            "volume",
            "create",
            "--label",
            "cityhall.managed=true",
            &volume,
        ])
        .await?;

        // The guard's Drop removes the file on every exit path below,
        // including an early `?` return from a failed or timed-out
        // `docker run`; the values must not linger on disk after the CLI
        // returns.
        let contents = env_file_contents(spec);
        let env_file = if contents.is_empty() {
            None
        } else {
            Some(write_env_file(spec.user_id, &contents)?)
        };
        let args = run_args(
            spec,
            self.network.as_deref(),
            env_file.as_ref().map(EnvFileGuard::path),
        );
        self.run(&args.iter().map(String::as_str).collect::<Vec<_>>())
            .await?;
        Ok(())
    }

    /// The address the proxy dials: container DNS on the shared network, or
    /// the loopback published port.
    async fn addr(&self, name: &str) -> Result<String, OrchestratorError> {
        match &self.network {
            Some(_) => Ok(format!("{name}:{AOE_PORT}")),
            None => self.published_addr(name).await,
        }
    }

    /// Kick off (or report) background provisioning of a missing image:
    /// `docker pull`, then a local build from the embedded reference
    /// Dockerfile. Detached from the request so a closed browser tab cannot
    /// kill a multi-minute build; callers get a retry-shortly error.
    fn provision_image(&self, spec: &WorkspaceSpec) -> OrchestratorError {
        let image = spec.image.clone();
        let message = format!("pulling image {image}");
        match self.provisioning.begin(&image, &message) {
            Begin::AlreadyRunning(msg) => OrchestratorError::Provisioning(msg),
            Begin::RecentlyFailed(msg) => OrchestratorError::ArtifactMissing(msg),
            Begin::Started => {
                let cli = self.cli.clone();
                let registry = self.provisioning.clone();
                let version = spec.version.clone();
                tokio::spawn(provision_image_job(cli, image, version, registry));
                OrchestratorError::Provisioning(message)
            }
        }
    }
}

/// `label` is the image's `cityhall.home-volume` label value ("" when absent).
fn require_home_volume_label(image: &str, label: &str) -> Result<(), OrchestratorError> {
    if label.trim() == "1" {
        return Ok(());
    }
    Err(OrchestratorError::Runtime(format!(
        "image {image} predates the whole-home volume layout; rebuild it from \
         deploy/aoe-image/Dockerfile or pull a current tag"
    )))
}

async fn provision_image_job(
    cli: String,
    image: String,
    version: String,
    registry: Arc<ProvisioningRegistry>,
) {
    let pull_err = match provision_run(&cli, &["pull", &image], None, &image).await {
        Ok(()) => {
            tracing::info!(%image, "pulled workspace image");
            registry.succeed(&image);
            return;
        }
        Err(e) => e,
    };
    registry.progress(
        &image,
        &format!("building image {image} (a first build takes a few minutes)"),
    );
    let build_arg = format!("AOE_VERSION={version}");
    match provision_run(
        &cli,
        &["build", "--build-arg", &build_arg, "-t", &image, "-"],
        Some(AOE_IMAGE_DOCKERFILE),
        &image,
    )
    .await
    {
        Ok(()) => {
            tracing::info!(%image, "built workspace image from the reference Dockerfile");
            registry.succeed(&image);
        }
        Err(build_err) => {
            tracing::warn!(%image, "workspace image provisioning failed");
            registry.fail(
                &image,
                format!("provisioning image {image} failed; pull: {pull_err}; build: {build_err}"),
            );
        }
    }
}

/// Run a slow provisioning command with its output streamed to a log file
/// (build logs can be megabytes); failures return the log tail.
async fn provision_run(
    cli: &str,
    args: &[&str],
    stdin: Option<&str>,
    log_name: &str,
) -> Result<(), String> {
    let sanitized: String = log_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let log_path = std::env::temp_dir().join(format!("cityhall-provision-{sanitized}.log"));
    let log = std::fs::File::create(&log_path).map_err(|e| format!("cannot open log: {e}"))?;
    let log_err = log
        .try_clone()
        .map_err(|e| format!("cannot open log: {e}"))?;

    let mut cmd = Command::new(cli);
    cmd.args(args)
        // The reference image needs BuildKit: it writes its entrypoint with a
        // COPY heredoc and selects a build stage by argument, and the classic
        // builder supports neither, silently building every stage instead.
        // Asking for it explicitly turns a missing buildx plugin into a clear
        // error here rather than a confusing failure inside the wrong stage.
        .env("DOCKER_BUILDKIT", "1")
        // kill_on_drop reaps the CLI when the timeout fires; the docker
        // daemon may still finish server-side, which the next existence
        // check picks up.
        .kill_on_drop(true)
        .stdin(if stdin.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::from(log))
        .stderr(std::process::Stdio::from(log_err));

    let run = async {
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to run {cli}: {e}"))?;
        if let Some(payload) = stdin {
            use tokio::io::AsyncWriteExt;
            let mut pipe = child.stdin.take().expect("stdin piped");
            pipe.write_all(payload.as_bytes())
                .await
                .map_err(|e| format!("failed to feed {cli} stdin: {e}"))?;
            drop(pipe);
        }
        child.wait().await.map_err(|e| format!("{cli} failed: {e}"))
    };
    let status = tokio::time::timeout(PROVISION_TIMEOUT, run)
        .await
        .map_err(|_| format!("{cli} {} timed out after {PROVISION_TIMEOUT:?}", args[0]))??;

    if status.success() {
        Ok(())
    } else {
        Err(log_tail(&log_path))
    }
}

/// The tail of a provisioning log, for error messages. Whole lines only: a
/// byte-counted tail cuts mid-word, and the result reads as corruption rather
/// than as the end of a build log.
fn log_tail(path: &std::path::Path) -> String {
    const MAX_LINES: usize = 12;
    const MAX_BYTES: usize = 2000;
    match std::fs::read_to_string(path) {
        Ok(s) => {
            let mut tail = String::new();
            for line in s.lines().rev().take(MAX_LINES) {
                if tail.len() + line.len() > MAX_BYTES {
                    break;
                }
                tail.insert_str(0, line);
                tail.insert(0, '\n');
            }
            let tail = tail.trim();
            if !tail.is_empty() {
                tail.to_string()
            } else if s.trim().is_empty() {
                "command failed (no output)".to_string()
            } else {
                // The loop breaks before adding a line that would not fit, so a
                // single line longer than the budget leaves the tail empty even
                // though the log has content. Saying "no output" there sends an
                // admin looking for a log that is sitting right there.
                format!("command failed (last log line exceeds {MAX_BYTES} bytes)")
            }
        }
        Err(_) => "command failed (no log available)".to_string(),
    }
}

/// `KEY=value` lines for everything the workspace's environment needs: the
/// bundle location and token (when configured), the telemetry policy's own
/// variables, the coding agents to install (when any), then every agent
/// credential, then the daemon token. One line per pair, in that order;
/// `agent_credentials::validate_value` guarantees a value can contain no NUL,
/// newline, or carriage return before it ever reaches here, which this
/// line-oriented format depends on, and the agent set is a canonical join of
/// catalog names that cannot contain any of the three either.
///
/// Neither the policy's variables nor the agent set is secret, and both could
/// have travelled as plain `-e` pairs, but they ride the same file: one place
/// builds this container's environment rather than two.
fn env_file_contents(spec: &WorkspaceSpec) -> String {
    let mut out = String::new();
    if let Some(bundle) = &spec.bundle {
        out.push_str(&format!("AOE_CITYHALL_BUNDLE_URL={}\n", bundle.url));
        out.push_str(&format!("AOE_CITYHALL_BUNDLE_TOKEN={}\n", bundle.token));
    }
    for (name, value) in spec.telemetry.env_pairs() {
        out.push_str(&format!("{name}={value}\n"));
    }
    if !spec.agents.is_empty() {
        out.push_str(&format!("{}={}\n", crate::agents::ENV_VAR, spec.agents));
    }
    for (name, value) in &spec.agent_env.pairs {
        out.push_str(&format!("{name}={}\n", value.expose()));
    }
    if let Some(token) = &spec.daemon_token {
        out.push_str(&format!("{}={}\n", daemon_token::ENV_VAR, token.expose()));
    }
    out
}

/// A workspace's `--env-file` on disk, deleted as soon as it goes out of
/// scope. `docker run` only needs the file to exist for the moment it reads
/// it client-side; an RAII guard rather than an explicit remove-on-every-path
/// means an early `?` return from a failed or timed-out `docker run` still
/// cleans it up.
struct EnvFileGuard(PathBuf);

impl EnvFileGuard {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for EnvFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Write `contents` to a fresh, mode-0600 file in the process temp dir (never
/// a directory mounted into a container), named so a concurrent create for
/// any user cannot collide with it. The permission is set at creation time
/// (`mode` on `OpenOptions`) rather than after writing, so there is no window
/// where the file is world-readable.
fn write_env_file(user_id: i32, contents: &str) -> Result<EnvFileGuard, OrchestratorError> {
    use std::io::Write;

    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix)
        .map_err(|_| OrchestratorError::Runtime("secure RNG failure".to_string()))?;
    let suffix = u64::from_le_bytes(suffix);
    let path = std::env::temp_dir().join(format!(
        "cityhall-workspace-env-u{user_id}-{suffix:016x}.env"
    ));

    let open_result = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
        }
        #[cfg(not(unix))]
        {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
        }
    };
    let mut file = open_result
        .map_err(|e| OrchestratorError::Runtime(format!("failed to create env file: {e}")))?;
    // Wrapped in the guard immediately: a write failure below must still
    // delete the file rather than leave credentials sitting on disk.
    let guard = EnvFileGuard(path);
    file.write_all(contents.as_bytes())
        .map_err(|e| OrchestratorError::Runtime(format!("failed to write env file: {e}")))?;
    Ok(guard)
}

/// The full `docker run` invocation for a workspace container.
fn run_args(spec: &WorkspaceSpec, network: Option<&str>, env_file: Option<&Path>) -> Vec<String> {
    let name = container_name(spec.user_id);
    let volume = volume_name(spec.user_id);
    let mut args: Vec<String> = vec![
        "run".into(),
        "-d".into(),
        "--name".into(),
        name,
        "--label".into(),
        "cityhall.managed=true".into(),
        "--label".into(),
        format!("cityhall.user_id={}", spec.user_id),
        "--label".into(),
        format!("cityhall.workspace.version={}", spec.version),
        // Empty (never absent) when the user has no stored credentials, so an
        // unconfigured user's fingerprint and a pre-feature container's
        // absent label compare equal and neither is treated as drift.
        "--label".into(),
        format!("cityhall.workspace.env={}", spec.agent_env.fingerprint),
        // Its own label rather than folded into the env fingerprint above: an
        // operator inspecting a container should be able to read the policy it
        // runs under, and a policy change is not a credential change.
        "--label".into(),
        format!("cityhall.workspace.telemetry={}", spec.telemetry.as_str()),
        // The agent set the container was created with. Recorded rather than
        // derived from the environment because `docker start` reuses a stopped
        // container's stored environment, so without this a container would
        // never see a changed set. Empty (never absent) for the same reason the
        // env label is: a pre-feature container's absent label and an
        // unconfigured set have to compare equal.
        "--label".into(),
        format!("cityhall.workspace.agents={}", spec.agents),
        // Fingerprint only, never the token. Drives recreation on a token
        // change, and on upgrade from `--auth none` (no label).
        "--label".into(),
        format!("{DAEMON_TOKEN_LABEL}={}", daemon_token_fingerprint(spec)),
        // Fingerprint only, never the token.
        "--label".into(),
        format!("{BUNDLE_TOKEN_LABEL}={}", spec.bundle_token_fingerprint()),
        "-v".into(),
        format!("{volume}:{HOME_DIR}"),
    ];
    // Written only for Full, so a Composer container is byte-identical to one
    // created before modes existed and an absent label reads as Composer.
    if spec.mode == WorkspaceMode::Full {
        args.push("--label".into());
        args.push(format!("{MODE_LABEL}={}", spec.mode.as_str()));
    }
    match network {
        Some(net) => {
            // Reachable by container DNS from inside the network only; the
            // addressing mode is recorded so flipping it recreates the
            // container.
            args.push("--label".into());
            args.push(format!("cityhall.workspace.network={net}"));
            args.push("--network".into());
            args.push(net.into());
        }
        None => {
            args.push("-p".into());
            args.push(format!("127.0.0.1:0:{AOE_PORT}"));
        }
    }
    // The bundle token and every agent credential travel through
    // `--env-file` rather than `-e`. `--env-file` is read client-side, so the
    // values still reach the container config and `docker inspect` still
    // shows them; what it buys is keeping them out of argv, out of the host
    // process list, and out of the `args.join(" ")` error strings in `run`.
    if let Some(path) = env_file {
        args.push("--env-file".into());
        args.push(path.display().to_string());
    }
    args.push(spec.image.clone());
    // The image's ENTRYPOINT stays in charge (it is what puts each agent's
    // config on the volume); this is only the command it execs, wrapped to
    // write the daemon token (and, for force-on, assert the telemetry policy)
    // before aoe starts.
    args.extend(daemon_token::wrap_command(
        spec.telemetry,
        [
            "aoe",
            "serve",
            "--host",
            "0.0.0.0",
            "--port",
            &AOE_PORT.to_string(),
            // aoe adopts the per-workspace token the wrapper writes (see
            // `daemon_token`); the proxy presents it as the bearer.
            "--auth",
            "token",
            "--behind-proxy",
            // The proxy forwards the public Host and Origin, both of which
            // aoe's DNS-rebinding gate requires on the allowlist.
            "--allowed-host",
            &proxy_allowed_host(),
            "--allowed-origin",
            &proxy_allowed_origin(),
        ]
        .iter()
        .map(|s| s.to_string())
        // Composer mode is the locked-down end-user client (composer +
        // structured view only); Full mode omits the flag.
        .chain(spec.mode.cityhall_flag().map(String::from))
        .chain(plaintext_flag(&spec.version))
        .chain(foreground_flag(&spec.version))
        .collect(),
    ));
    args
}

#[async_trait]
impl Orchestrator for DockerCliOrchestrator {
    fn full_mode_blocker(&self) -> Option<&'static str> {
        Some(DOCKER_FULL_MODE_BLOCKER)
    }

    async fn ensure_started(&self, spec: &WorkspaceSpec) -> Result<String, OrchestratorError> {
        daemon_token::require_or_stop(&spec.version, spec.user_id, || self.stop(spec.user_id))
            .await?;
        if spec.daemon_token.is_none() {
            return Err(daemon_token::missing_token());
        }
        let name = container_name(spec.user_id);
        match self.inspect(&name).await? {
            Some(state) if needs_recreate(&state, spec, self.network.as_deref()) => {
                // Version, addressing, or credential drift: recreate the
                // container, keeping the volume. `docker start` reuses the
                // stored container config, so it cannot pick up a new
                // environment; recreation is the only way a credential
                // change ever reaches the workspace process.
                tracing::info!(
                    user_id = spec.user_id,
                    from = state.version_label.as_deref().unwrap_or("unknown"),
                    to = %spec.version,
                    "recreating workspace for version, addressing, or credential change"
                );
                self.run(&["rm", "-f", &name]).await?;
                self.create_and_start(spec).await?;
            }
            Some(state) if state.running => {}
            Some(_) => {
                self.run(&["start", &name]).await?;
            }
            None => {
                self.create_and_start(spec).await?;
            }
        }
        let addr = self.addr(&name).await?;
        wait_ready(&addr).await?;
        Ok(addr)
    }

    async fn stop(&self, user_id: i32) -> Result<(), OrchestratorError> {
        self.run(&["stop", "-t", "10", &container_name(user_id)])
            .await?;
        Ok(())
    }

    async fn destroy(&self, user_id: i32) -> Result<(), OrchestratorError> {
        self.run(&["rm", "-f", &container_name(user_id)]).await?;
        self.run(&["volume", "rm", &volume_name(user_id)]).await?;
        Ok(())
    }

    async fn status(&self, user_id: i32) -> Result<WorkspaceStatus, OrchestratorError> {
        let name = container_name(user_id);
        match self.inspect(&name).await? {
            None => Ok(WorkspaceStatus::NotCreated),
            Some(state) if state.running => Ok(WorkspaceStatus::Running {
                addr: self.addr(&name).await?,
            }),
            Some(_) => Ok(WorkspaceStatus::Stopped),
        }
    }

    async fn running_mode(&self, user_id: i32) -> Result<Option<WorkspaceMode>, OrchestratorError> {
        Ok(self
            .inspect(&container_name(user_id))
            .await?
            .filter(|state| state.running)
            .map(|state| WorkspaceMode::from_stored(state.mode_label.as_deref())))
    }

    /// One `docker ps` for the whole fleet, replacing a `container inspect` per
    /// user.
    async fn statuses(&self) -> Result<Option<Vec<WorkspaceRuntime>>, OrchestratorError> {
        let out = self
            .run_timeout(
                &[
                    "ps",
                    "-a",
                    "--filter",
                    MANAGED_FILTER,
                    "--format",
                    "{{json .}}",
                ],
                BATCH_TIMEOUT,
            )
            .await?
            .unwrap_or_default();
        Ok(Some(parse_ps(&out)))
    }

    async fn usage(&self) -> Result<UsageReport, OrchestratorError> {
        // Listed first so `stats` is handed only our containers. `docker stats`
        // takes no `--filter`, and left unqualified it makes the daemon sample
        // every unrelated workload on the host.
        let ids = self
            .run_timeout(
                &[
                    "ps",
                    "-q",
                    "--filter",
                    MANAGED_FILTER,
                    "--filter",
                    "status=running",
                ],
                BATCH_TIMEOUT,
            )
            .await?
            .unwrap_or_default();
        let ids: Vec<&str> = ids
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if ids.is_empty() {
            return Ok(UsageReport::Sampled(Vec::new()));
        }

        let mut args = vec!["stats", "--no-stream", "--format", "{{json .}}"];
        args.extend_from_slice(&ids);
        let out = self
            .run_timeout(&args, BATCH_TIMEOUT)
            .await?
            .unwrap_or_default();
        Ok(UsageReport::Sampled(parse_stats(&out)))
    }
}

/// One line of `docker ps --format '{{json .}}'`.
///
/// Every field is optional and tolerantly typed because podman is a supported
/// `CONTAINER_CLI` and does not agree with docker on all of them: `Names` is a
/// string in docker and can be an array in podman, and `Labels` is a joined
/// string in docker and an object in podman.
#[derive(Deserialize)]
struct PsRow {
    #[serde(rename = "Names")]
    names: Option<NameField>,
    #[serde(rename = "State")]
    state: Option<String>,
    #[serde(rename = "Labels")]
    labels: Option<LabelField>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NameField {
    One(String),
    Many(Vec<String>),
}

impl NameField {
    fn first(&self) -> &str {
        match self {
            NameField::One(name) => name,
            NameField::Many(names) => names.first().map(String::as_str).unwrap_or_default(),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum LabelField {
    /// docker: `a=1,b=2`. Ambiguous if a value contained a comma, which none
    /// of CityHall's do (a numeric id, a docker tag, a hex fingerprint).
    Joined(String),
    Map(std::collections::HashMap<String, String>),
}

impl LabelField {
    fn get(&self, key: &str) -> Option<&str> {
        match self {
            LabelField::Joined(joined) => joined
                .split(',')
                .filter_map(|pair| pair.split_once('='))
                .find(|(k, _)| k.trim() == key)
                .map(|(_, v)| v.trim()),
            LabelField::Map(map) => map.get(key).map(String::as_str),
        }
    }
}

/// Runtime rows from `docker ps` output, skipping anything that is not an
/// identifiable CityHall workspace. A line that does not parse is dropped
/// rather than failing the batch: one odd container must not blank the whole
/// dashboard.
fn parse_ps(out: &str) -> Vec<WorkspaceRuntime> {
    out.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<PsRow>(line).ok())
        .filter_map(|row| {
            let user_id = row
                .labels
                .as_ref()
                .and_then(|l| l.get(USER_ID_LABEL))
                .and_then(|v| v.parse().ok())
                // Pre-label containers, and any runtime whose ps output omits
                // labels, still carry the id in their deterministic name.
                .or_else(|| user_id_from_name(row.names.as_ref()?.first()))?;
            let running = row.state.as_deref() == Some("running");
            Some(WorkspaceRuntime {
                user_id,
                running,
                mode: running.then(|| {
                    WorkspaceMode::from_stored(row.labels.as_ref().and_then(|l| l.get(MODE_LABEL)))
                }),
                version: row
                    .labels
                    .as_ref()
                    .and_then(|l| l.get(VERSION_LABEL))
                    .map(str::to_string),
                addr: None,
            })
        })
        .collect()
}

/// The user id inside a workspace container name, inverting
/// [`container_name`]. `None` for anything else on the host.
fn user_id_from_name(name: &str) -> Option<i32> {
    name.trim()
        .trim_start_matches('/')
        .strip_prefix("cityhall-workspace-u")?
        .parse()
        .ok()
}

/// One line of `docker stats --format '{{json .}}'`.
#[derive(Deserialize)]
struct StatsRow {
    #[serde(rename = "Name")]
    name: Option<NameField>,
    #[serde(rename = "CPUPerc")]
    cpu_perc: Option<String>,
    #[serde(rename = "MemUsage")]
    mem_usage: Option<String>,
}

/// Usage rows from `docker stats` output. A container that stopped between the
/// listing and the sample, or whose figures do not parse, is skipped: its
/// workspace shows a status with no usage, which beats reporting zeros or
/// discarding everyone else's numbers.
fn parse_stats(out: &str) -> Vec<WorkspaceUsage> {
    out.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<StatsRow>(line).ok())
        .filter_map(|row| {
            let user_id = user_id_from_name(row.name.as_ref()?.first())?;
            let (memory_bytes, memory_limit_bytes) = parse_mem_usage(row.mem_usage.as_deref()?)?;
            Some(WorkspaceUsage {
                user_id,
                cpu_percent: parse_cpu_percent(row.cpu_perc.as_deref()?)?,
                memory_bytes,
                memory_limit_bytes,
            })
        })
        .collect()
}

/// `"0.05%"`, and podman's `"0.05 %"`.
fn parse_cpu_percent(raw: &str) -> Option<f32> {
    raw.trim().trim_end_matches('%').trim().parse().ok()
}

/// `"1.5MiB / 7.6GiB"` into `(used, Some(limit))`. An unlimited container can
/// report a dash for the limit, which becomes `None` rather than zero.
fn parse_mem_usage(raw: &str) -> Option<(u64, Option<u64>)> {
    let (used, limit) = match raw.split_once('/') {
        Some((used, limit)) => (used, Some(limit)),
        None => (raw, None),
    };
    Some((parse_size(used)?, limit.and_then(parse_size)))
}

/// A container-runtime size: `"1.5MiB"` (IEC, docker) or `"1.5MB"` (SI,
/// podman), and plain `"512B"` / `"512"`. The `i` decides the base, so the two
/// are not silently conflated.
fn parse_size(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    let digits = raw
        .trim_end_matches(|c: char| c.is_ascii_alphabetic())
        .trim();
    let unit = raw[digits.len()..].trim().to_ascii_lowercase();
    let value: f64 = digits.parse().ok()?;
    let base: f64 = if unit.contains('i') { 1024.0 } else { 1000.0 };
    let exponent = match unit.trim_end_matches('b').trim_end_matches('i') {
        "" => 0,
        "k" => 1,
        "m" => 2,
        "g" => 3,
        "t" => 4,
        "p" => 5,
        _ => return None,
    };
    let scaled = value * base.powi(exponent);
    (scaled.is_finite() && scaled >= 0.0).then_some(scaled as u64)
}

struct ContainerState {
    running: bool,
    version_label: Option<String>,
    network_label: Option<String>,
    env_label: Option<String>,
    telemetry_label: Option<String>,
    agents_label: Option<String>,
    mode_label: Option<String>,
    daemon_token_label: Option<String>,
    bundle_token_label: Option<String>,
}

/// Whether a running container must be recreated rather than reused or
/// resumed: the pinned version changed, the addressing mode changed, the
/// injected credential set changed, the telemetry policy changed, or the
/// coding-agent set changed. Extracted as a pure function so the drift
/// conditions are testable without a docker daemon.
///
/// The env, telemetry, and agents labels are absent on any container created
/// before the feature that added each. Treating those absences as the empty
/// string (or, for telemetry, as `user_choice`) means a user with no stored
/// credentials, a container predating the policy, and an install with no
/// configured agents are all left alone rather than recreated by an upgrade.
///
/// The policy and the agent set both have to be here and not only in the create
/// path: a stopped container is otherwise resumed with `docker start`, which
/// reuses its stored environment, so a change to either would never reach it.
/// The agent set therefore drifts like a credential does rather than more
/// gently; the endpoint cache means a workspace being actively used is not
/// reconciled at all until it is stopped, restarted, or CityHall itself
/// restarts.
fn needs_recreate(state: &ContainerState, spec: &WorkspaceSpec, network: Option<&str>) -> bool {
    let telemetry = state
        .telemetry_label
        .as_deref()
        .map(TelemetryPolicy::from_stored)
        .unwrap_or_default();
    state.version_label.as_deref() != Some(spec.version.as_str())
        || state.network_label.as_deref() != network
        || state.env_label.as_deref().unwrap_or("") != spec.agent_env.fingerprint
        || telemetry != spec.telemetry
        || state.agents_label.as_deref().unwrap_or("") != spec.agents
        // A running container keeps the mode it started with unless this is an
        // explicit restart; a stopped one is recreated, since `docker start`
        // would reuse its stored command line.
        || ((!state.running || spec.apply_mode_to_running)
            && WorkspaceMode::from_stored(state.mode_label.as_deref()) != spec.mode)
        || state.daemon_token_label.as_deref() != Some(daemon_token_fingerprint(spec).as_str())
        // Like the mode: a running container keeps the token it started with
        // (a rotation must not interrupt a live session) unless this is an
        // explicit restart; a stopped one is recreated, since `docker start`
        // would resume it with the revoked token. An absent label counts as
        // drift, so a container from before this label is recreated once.
        || ((!state.running || spec.apply_mode_to_running)
            && state.bundle_token_label.as_deref().unwrap_or("")
                != spec.bundle_token_fingerprint())
}

/// The fingerprint `spec`'s token should carry on the container. Empty without a
/// token, which never equals a real label (and `ensure_started` rejects such a
/// spec before it gets here).
fn daemon_token_fingerprint(spec: &WorkspaceSpec) -> String {
    spec.daemon_token
        .as_ref()
        .map(|t| daemon_token::fingerprint(t.expose()))
        .unwrap_or_default()
}

#[derive(Deserialize)]
struct InspectOutput {
    #[serde(rename = "State")]
    state: InspectState,
    #[serde(rename = "Config")]
    config: InspectConfig,
}

#[derive(Deserialize)]
struct InspectState {
    #[serde(rename = "Running")]
    running: bool,
}

#[derive(Deserialize)]
struct InspectConfig {
    #[serde(rename = "Labels")]
    labels: Option<std::collections::HashMap<String, String>>,
}

/// Parse `docker port` output (`127.0.0.1:55000`, possibly multiple lines with
/// an IPv6 line like `[::1]:55000`) into a dialable loopback address.
fn parse_published_addr(out: &str) -> Option<String> {
    out.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('['))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::{FOREGROUND_FLAG, PLAINTEXT_FLAG};

    #[test]
    fn names_are_deterministic() {
        assert_eq!(container_name(42), "cityhall-workspace-u42");
        assert_eq!(volume_name(42), "cityhall-workspace-u42-data");
    }

    #[test]
    fn parse_port_output() {
        assert_eq!(
            parse_published_addr("127.0.0.1:55000\n").as_deref(),
            Some("127.0.0.1:55000")
        );
        // IPv4 line preferred over the IPv6 one regardless of order.
        assert_eq!(
            parse_published_addr("[::1]:55000\n127.0.0.1:55000\n").as_deref(),
            Some("127.0.0.1:55000")
        );
        assert_eq!(parse_published_addr(""), None);
    }

    #[test]
    fn inspect_json_parses() {
        let json = r#"{"State":{"Running":true},"Config":{"Labels":{"cityhall.workspace.version":"v1.0.0"}}}"#;
        let raw: InspectOutput = serde_json::from_str(json).unwrap();
        assert!(raw.state.running);
        assert_eq!(
            raw.config.labels.unwrap().get("cityhall.workspace.version"),
            Some(&"v1.0.0".to_string())
        );
    }

    fn spec() -> WorkspaceSpec {
        WorkspaceSpec {
            user_id: 42,
            image: "cityhall/aoe:v1.0.0".to_string(),
            version: "v1.0.0".to_string(),
            bundle: None,
            agent_env: crate::agent_credentials::AgentEnv::default(),
            daemon_token: None,
            telemetry: TelemetryPolicy::default(),
            agents: String::new(),
            mode: WorkspaceMode::Composer,
            apply_mode_to_running: false,
        }
    }

    fn spec_with_token() -> WorkspaceSpec {
        WorkspaceSpec {
            daemon_token: Some(crate::crypto::Secret::new(TEST_TOKEN.to_string())),
            ..spec()
        }
    }

    const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn spec_with_bundle() -> WorkspaceSpec {
        WorkspaceSpec {
            bundle: Some(super::super::BundleAccess {
                url: "http://cityhall:3000/api/workspace-bundle".to_string(),
                token: BUNDLE_PROBE.to_string(),
            }),
            ..spec()
        }
    }

    /// A distinctive credential value, checked for absence in argv and error
    /// strings elsewhere: any test that finds this substring outside the
    /// env file content has found a leak.
    /// Distinctive bundle token: a plain substring check on it cannot be
    /// confused with the word `token` in argv.
    const BUNDLE_PROBE: &str = "bundle-probe-7f3a";
    const SECRET_VALUE: &str = "sk-super-secret-value";

    fn spec_with_agent_env() -> WorkspaceSpec {
        WorkspaceSpec {
            agent_env: crate::agent_credentials::AgentEnv {
                pairs: vec![(
                    "ANTHROPIC_API_KEY".to_string(),
                    crate::crypto::Secret::new(SECRET_VALUE.to_string()),
                )],
                fingerprint: "abc123fingerprint".to_string(),
            },
            ..spec()
        }
    }

    fn spec_with_bundle_and_agent_env() -> WorkspaceSpec {
        WorkspaceSpec {
            agent_env: spec_with_agent_env().agent_env,
            ..spec_with_bundle()
        }
    }

    #[test]
    fn env_file_contents_lists_bundle_and_agent_pairs_one_per_line() {
        let contents = env_file_contents(&spec_with_bundle_and_agent_env());
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(
            lines,
            vec![
                "AOE_CITYHALL_BUNDLE_URL=http://cityhall:3000/api/workspace-bundle",
                &format!("AOE_CITYHALL_BUNDLE_TOKEN={BUNDLE_PROBE}"),
                &format!("ANTHROPIC_API_KEY={SECRET_VALUE}"),
            ]
        );
    }

    #[test]
    fn env_file_contents_is_empty_with_nothing_to_inject() {
        assert_eq!(env_file_contents(&spec()), "");
    }

    #[test]
    fn run_args_pass_each_gated_flag_only_to_an_aoe_that_knows_it() {
        for (version, plaintext, foreground) in [
            ("v1.21.0", false, false),
            ("v1.22.0", true, false),
            ("v1.27.0", true, false),
            ("v1.28.0", true, true),
            ("nightly-20261213", true, true),
            ("abc1234", true, true),
        ] {
            let spec = WorkspaceSpec {
                version: version.to_string(),
                ..spec()
            };
            let args = run_args(&spec, None, None);
            let has = |flag: &str| args.iter().any(|a| a == flag);
            assert_eq!(has(PLAINTEXT_FLAG), plaintext, "{version}");
            assert_eq!(has(FOREGROUND_FLAG), foreground, "{version}");
        }
    }

    /// Neither the bundle token nor an agent credential may ever reach argv:
    /// they travel through `--env-file` instead of `-e`, because `run()`
    /// joins argv into its error strings on a failed or timed-out command.
    #[test]
    fn run_args_never_puts_credentials_in_argv() {
        let args = run_args(&spec_with_bundle_and_agent_env(), None, None);
        assert!(!args.iter().any(|a| a == "-e"), "{args:?}");
        assert!(
            !args.iter().any(|a| a.contains(SECRET_VALUE)),
            "credential value leaked into argv: {args:?}"
        );
        assert!(
            !args.iter().any(|a| a.contains(BUNDLE_PROBE)),
            "bundle token leaked into argv: {args:?}"
        );
    }

    /// The flag has to precede the image argument, or docker treats it as an
    /// argument to aoe instead of as container configuration. This replaces the
    /// same guard the old `-e` pairs had.
    #[test]
    fn run_args_passes_the_given_env_file_path_before_the_image() {
        let path = std::path::Path::new("/tmp/cityhall-workspace-env-test.env");
        let args = run_args(&spec_with_bundle(), None, Some(path));
        let at = args.iter().position(|a| a == "--env-file").unwrap();
        assert_eq!(args[at + 1], path.display().to_string());
        let image_at = args
            .iter()
            .position(|a| a == "cityhall/aoe:v1.0.0")
            .unwrap();
        assert!(at < image_at, "--env-file must precede the image: {args:?}");
    }

    /// Nothing to inject means no file was created, so there is nothing to
    /// point `--env-file` at.
    #[test]
    fn no_bundle_or_credentials_means_no_env_file_flag() {
        let args = run_args(&spec(), None, None);
        assert!(!args.iter().any(|a| a == "--env-file"), "{args:?}");
        assert!(!args.iter().any(|a| a == "-e"), "{args:?}");
    }

    #[test]
    fn an_image_without_the_home_volume_label_is_refused() {
        assert!(require_home_volume_label("cityhall/aoe:v1", "1\n").is_ok());
        for label in ["", "0", "<no value>"] {
            let err = require_home_volume_label("cityhall/aoe:v1", label).unwrap_err();
            assert!(err.to_string().contains("predates the whole-home"), "{err}");
        }
    }

    /// The whole `$HOME` is the volume, same layout as the kubernetes backend.
    #[test]
    fn the_volume_is_mounted_at_home() {
        let args = run_args(&spec(), None, None);
        let mount_at = args.iter().position(|a| a == "-v").unwrap();
        assert_eq!(args[mount_at + 1], "cityhall-workspace-u42-data:/home/aoe");
    }

    #[test]
    fn published_mode_publishes_loopback_and_no_network() {
        let args = run_args(&spec(), None, None);
        let publish_at = args.iter().position(|a| a == "-p").unwrap();
        assert_eq!(args[publish_at + 1], "127.0.0.1:0:8080");
        assert!(!args.iter().any(|a| a == "--network"));
        assert!(!args
            .iter()
            .any(|a| a.starts_with("cityhall.workspace.network=")));
    }

    #[test]
    fn workspaces_run_in_cityhall_client_mode() {
        let args = run_args(&spec(), None, None);
        // Locked-down end-user client, never the full aoe dashboard.
        assert!(args.iter().any(|a| a == "--cityhall"));
        // --behind-proxy without this makes `aoe serve` refuse to start.
        assert!(args.iter().any(|a| a == "--allowed-host"));
    }

    #[test]
    fn network_mode_joins_network_and_publishes_nothing() {
        let args = run_args(&spec(), Some("cityhall-workspaces"), None);
        let net_at = args.iter().position(|a| a == "--network").unwrap();
        assert_eq!(args[net_at + 1], "cityhall-workspaces");
        assert!(!args.iter().any(|a| a == "-p"));
        // The mode is recorded so flipping WORKSPACE_DOCKER_NETWORK recreates.
        assert!(args
            .iter()
            .any(|a| a == "cityhall.workspace.network=cityhall-workspaces"));
    }

    fn spec_with_telemetry(policy: TelemetryPolicy) -> WorkspaceSpec {
        WorkspaceSpec {
            telemetry: policy,
            ..spec()
        }
    }

    fn spec_with_agents() -> WorkspaceSpec {
        WorkspaceSpec {
            agents: "claude,codex".to_string(),
            ..spec()
        }
    }

    /// Force-off is delivered as `DO_NOT_TRACK`, which aoe treats as absolute,
    /// and leaves the command alone. The other two policies inject nothing.
    #[test]
    fn only_force_off_puts_do_not_track_in_the_env_file() {
        let contents = env_file_contents(&spec_with_telemetry(TelemetryPolicy::ForceOff));
        assert_eq!(contents, "DO_NOT_TRACK=1\n");
        for policy in [TelemetryPolicy::UserChoice, TelemetryPolicy::ForceOn] {
            assert!(env_file_contents(&spec_with_telemetry(policy)).is_empty());
        }
    }

    /// Force-on runs aoe's own CLI first, so aoe records the opt-in (and the
    /// answered consent that suppresses its modal) in the volume. The wrapper
    /// goes after the image, so it is the container's command, and the image's
    /// ENTRYPOINT still runs first.
    #[test]
    fn force_on_wraps_the_container_command_after_the_image() {
        let args = run_args(&spec_with_telemetry(TelemetryPolicy::ForceOn), None, None);
        let image_at = args
            .iter()
            .position(|a| a == "cityhall/aoe:v1.0.0")
            .unwrap();
        assert_eq!(args[image_at + 1], "sh");
        assert_eq!(args[image_at + 2], "-c");
        assert!(args[image_at + 3].contains("aoe telemetry enable"));
        // The serve command survives as separate argv elements, not a string.
        assert_eq!(args[image_at + 4], "aoe");
        assert_eq!(args[image_at + 5], "serve");
        assert!(args.iter().any(|a| a == "--cityhall"));

        // Every policy is wrapped now (the token is always written), but only
        // force-on asserts telemetry.
        let plain = run_args(&spec(), None, None);
        let image_at = plain
            .iter()
            .position(|a| a == "cityhall/aoe:v1.0.0")
            .unwrap();
        assert_eq!(plain[image_at + 1], "sh");
        assert!(!plain[image_at + 3].contains("aoe telemetry enable"));
        assert_eq!(plain[image_at + 4], "aoe");
    }

    #[test]
    fn workspaces_launch_under_token_auth_never_none() {
        let args = run_args(&spec_with_token(), None, None);
        let at = args.iter().position(|a| a == "--auth").unwrap();
        assert_eq!(args[at + 1], "token");
        assert!(!args.iter().any(|a| a == "none"), "{args:?}");
    }

    /// The token reaches the container through the env file only: not argv, and
    /// only its fingerprint on a label.
    #[test]
    fn the_daemon_token_travels_in_the_env_file_not_argv() {
        let spec = spec_with_token();
        assert_eq!(
            env_file_contents(&spec),
            format!("CITYHALL_DAEMON_TOKEN={TEST_TOKEN}\n")
        );
        let args = run_args(&spec, None, None);
        assert!(!args.iter().any(|a| a.contains(TEST_TOKEN)), "{args:?}");
        let fp = daemon_token::fingerprint(TEST_TOKEN);
        assert!(args
            .iter()
            .any(|a| *a == format!("cityhall.workspace.daemon-token={fp}")));
    }

    /// A container from the `--auth none` era has no label and must be recreated
    /// once; so must one carrying a different token. Unlike the other labels,
    /// absence is drift.
    #[test]
    fn a_missing_or_different_daemon_token_label_triggers_recreate() {
        let spec = spec_with_token();
        let fp = daemon_token::fingerprint(TEST_TOKEN);
        let mut state = container_state("v1.0.0", None, None);
        state.daemon_token_label = None;
        assert!(needs_recreate(&state, &spec, None));
        state.daemon_token_label = Some("0000000000000000".to_string());
        assert!(needs_recreate(&state, &spec, None));
        state.daemon_token_label = Some(fp);
        assert!(!needs_recreate(&state, &spec, None));
    }

    #[tokio::test]
    async fn ensure_started_refuses_old_aoe_and_a_missing_token() {
        let orch = DockerCliOrchestrator::from_env(Arc::default());
        let old = WorkspaceSpec {
            version: "v1.17.0".to_string(),
            ..spec_with_token()
        };
        let err = orch.ensure_started(&old).await.unwrap_err().to_string();
        assert!(err.contains("v1.17.0"), "{err}");
        let no_token = WorkspaceSpec {
            version: "v1.26.0".to_string(),
            ..spec()
        };
        let err = orch
            .ensure_started(&no_token)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("daemon token"), "{err}");
    }

    #[test]
    fn the_policy_is_recorded_on_the_container() {
        let args = run_args(&spec_with_telemetry(TelemetryPolicy::ForceOff), None, None);
        assert!(args
            .iter()
            .any(|a| a == "cityhall.workspace.telemetry=force_off"));
    }

    /// A container created before the policy existed has no telemetry label,
    /// which reads as `user_choice`: what it is in fact running under. So the
    /// upgrade alone recreates nothing, while an actual policy change does, and
    /// it has to, because a stopped container would otherwise be resumed with
    /// `docker start` and its old environment.
    #[test]
    fn telemetry_policy_change_is_drift_but_the_upgrade_alone_is_not() {
        let state = container_state("v1.0.0", None, None);
        assert!(!needs_recreate(&state, &spec(), None));
        assert!(needs_recreate(
            &state,
            &spec_with_telemetry(TelemetryPolicy::ForceOff),
            None
        ));

        let forced = ContainerState {
            telemetry_label: Some("force_off".to_string()),
            ..container_state("v1.0.0", None, None)
        };
        assert!(!needs_recreate(
            &forced,
            &spec_with_telemetry(TelemetryPolicy::ForceOff),
            None
        ));
        // Including switching between the two forced states, and back.
        assert!(needs_recreate(
            &forced,
            &spec_with_telemetry(TelemetryPolicy::ForceOn),
            None
        ));
        assert!(needs_recreate(&forced, &spec(), None));
    }

    fn container_state(
        version: &str,
        network: Option<&str>,
        env_label: Option<&str>,
    ) -> ContainerState {
        ContainerState {
            running: true,
            version_label: Some(version.to_string()),
            network_label: network.map(str::to_string),
            env_label: env_label.map(str::to_string),
            // Absent, like a container created before the policy existed. The
            // telemetry cases below set it explicitly.
            telemetry_label: None,
            agents_label: None,
            mode_label: None,
            // Matches `spec()`, which carries no token (fingerprint ""), so the
            // existing cases isolate the drift they test. The daemon-token
            // cases below use `spec_with_token()`.
            daemon_token_label: Some(String::new()),
            // Matches `spec()`, which carries no bundle (fingerprint "").
            bundle_token_label: Some(String::new()),
        }
    }

    fn full_spec() -> WorkspaceSpec {
        WorkspaceSpec {
            mode: WorkspaceMode::Full,
            ..spec()
        }
    }

    #[test]
    fn run_args_omit_cityhall_and_label_the_mode_only_in_full_mode() {
        let composer = run_args(&spec(), None, None);
        assert!(composer.iter().any(|a| a == "--cityhall"));
        assert!(!composer
            .iter()
            .any(|a| a.starts_with("cityhall.workspace.mode")));

        let full = run_args(&full_spec(), None, None);
        assert!(!full.iter().any(|a| a == "--cityhall"));
        assert!(full.iter().any(|a| a == "cityhall.workspace.mode=full"));
        // The rest of the launch line is unchanged.
        let at = full.iter().position(|a| a == "--auth").unwrap();
        assert_eq!(full[at + 1], "token");
        assert!(!full.iter().any(|a| a == "none"));
    }

    /// A container from before modes existed has no mode label. It is a
    /// Composer container, so a Composer spec must not recreate it.
    #[test]
    fn absent_mode_label_and_composer_spec_do_not_trigger_recreate() {
        let state = container_state("v1.0.0", None, None);
        assert!(state.mode_label.is_none());
        assert!(!needs_recreate(&state, &spec(), None));
    }

    /// An explicit restart applies a changed mode to a running container, in
    /// both directions.
    #[test]
    fn a_mode_change_triggers_recreate_on_an_explicit_restart() {
        let restart = |spec: WorkspaceSpec| WorkspaceSpec {
            apply_mode_to_running: true,
            ..spec
        };
        // Composer container, Full spec.
        let composer = container_state("v1.0.0", None, None);
        assert!(needs_recreate(&composer, &restart(full_spec()), None));

        // Full container, Composer spec (permission removed).
        let mut full = container_state("v1.0.0", None, None);
        full.mode_label = Some("full".to_string());
        assert!(needs_recreate(&full, &restart(spec()), None));
        assert!(!needs_recreate(&full, &restart(full_spec()), None));
    }

    /// A rotated bundle token reaches a stopped container (`docker start` would
    /// resume it with the revoked one) or an explicit restart, never a running
    /// container on a request-driven start.
    #[test]
    fn a_rotated_bundle_token_recreates_only_stopped_or_explicitly_restarted() {
        let fp = spec_with_bundle().bundle_token_fingerprint();
        let mut current = container_state("v1.0.0", None, None);
        current.bundle_token_label = Some(fp);
        // Same token: no drift in any state.
        assert!(!needs_recreate(&current, &spec_with_bundle(), None));

        // Rotated: the spec now carries a different token.
        let mut rotated = spec_with_bundle();
        rotated.bundle.as_mut().unwrap().token = "rotated".to_string();
        assert!(current.running);
        assert!(!needs_recreate(&current, &rotated, None));
        current.running = false;
        assert!(needs_recreate(&current, &rotated, None));
        current.running = true;
        rotated.apply_mode_to_running = true;
        assert!(needs_recreate(&current, &rotated, None));
    }

    #[test]
    fn the_container_records_only_a_fingerprint_of_the_bundle_token() {
        let args = run_args(&spec_with_bundle(), None, None);
        let label = format!(
            "{BUNDLE_TOKEN_LABEL}={}",
            spec_with_bundle().bundle_token_fingerprint()
        );
        assert!(args.contains(&label), "{args:?}");
        assert!(!args.iter().any(|a| a.contains(BUNDLE_PROBE)), "{args:?}");
    }

    /// Request-driven rediscovery (CityHall restarted, a forward failed) must
    /// leave a running container in the mode it started with, or an upgrade
    /// would kill every admin's Composer workspace the moment `*` resolves to
    /// Full.
    #[test]
    fn a_running_container_keeps_its_mode_on_request_driven_starts() {
        let composer = container_state("v1.0.0", None, None);
        assert!(composer.running);
        assert!(!needs_recreate(&composer, &full_spec(), None));
        let mut full = container_state("v1.0.0", None, None);
        full.mode_label = Some("full".to_string());
        assert!(!needs_recreate(&full, &spec(), None));
    }

    /// A stopped container is recreated: `docker start` reuses the stored
    /// command line, so a changed mode only reaches it through recreation.
    #[test]
    fn a_stopped_container_picks_up_a_changed_mode() {
        let mut stopped = container_state("v1.0.0", None, None);
        stopped.running = false;
        assert!(needs_recreate(&stopped, &full_spec(), None));
        assert!(!needs_recreate(&stopped, &spec(), None));
    }

    #[test]
    fn docker_refuses_full_mode_with_and_without_a_network() {
        let orch = |network: Option<&str>| DockerCliOrchestrator {
            cli: "docker".to_string(),
            network: network.map(str::to_string),
            provisioning: Arc::new(ProvisioningRegistry::default()),
        };
        assert!(orch(Some("cityhall")).full_mode_blocker().is_some());
        assert!(orch(None).full_mode_blocker().is_some());
    }

    /// A container from before this feature has no env label at all. A user
    /// with no stored credentials has an empty fingerprint. Those two must
    /// compare equal, or every pre-feature container would be recreated once
    /// on upgrade.
    #[test]
    fn absent_env_label_and_empty_fingerprint_do_not_trigger_recreate() {
        let spec = spec();
        assert_eq!(spec.agent_env.fingerprint, "");
        let state = container_state("v1.0.0", None, None);
        assert!(!needs_recreate(&state, &spec, None));
    }

    #[test]
    fn a_differing_env_label_triggers_recreate() {
        let spec = spec_with_agent_env();
        let stale = container_state("v1.0.0", None, Some("some-other-fingerprint"));
        assert!(needs_recreate(&stale, &spec, None));

        let current = container_state("v1.0.0", None, Some(&spec.agent_env.fingerprint));
        assert!(!needs_recreate(&current, &spec, None));
    }

    /// The workspace only learns which agents to install from its environment,
    /// and `docker start` cannot change a stopped container's environment, so
    /// the set has to be there at create time or the feature does nothing.
    #[test]
    fn the_agent_set_reaches_the_container_environment() {
        let contents = env_file_contents(&spec_with_agents());
        assert!(
            contents
                .lines()
                .any(|l| l == "CITYHALL_AGENTS=claude,codex"),
            "{contents}"
        );
        // Nothing configured must not define the variable at all, so the
        // entrypoint's install loop has nothing to iterate.
        assert_eq!(env_file_contents(&spec()), "");
    }

    /// An install that has never configured this has no agents label on its
    /// containers and no configured set. Those two must compare equal, or
    /// upgrading CityHall would recreate every workspace once for nothing.
    #[test]
    fn absent_agents_label_and_empty_set_do_not_trigger_recreate() {
        let spec = spec();
        assert_eq!(spec.agents, "");
        let state = container_state("v1.0.0", None, None);
        assert!(state.agents_label.is_none());
        assert!(!needs_recreate(&state, &spec, None));
    }

    /// Adding or removing an agent has to reach existing workspaces. Without
    /// this, a stopped container would be resumed with its old environment
    /// forever and an admin's change would only ever apply to new users.
    #[test]
    fn a_differing_agents_label_triggers_recreate() {
        let spec = spec_with_agents();

        let mut stale = container_state("v1.0.0", None, None);
        stale.agents_label = Some("claude".to_string());
        assert!(needs_recreate(&stale, &spec, None));

        // Deselecting everything is a change too, not a return to "unset".
        let mut emptied = container_state("v1.0.0", None, None);
        emptied.agents_label = Some(String::new());
        assert!(needs_recreate(&emptied, &spec, None));

        let mut current = container_state("v1.0.0", None, None);
        current.agents_label = Some(spec.agents.clone());
        assert!(!needs_recreate(&current, &spec, None));
    }

    /// The label is what makes the set comparable at all, so it has to be on
    /// the create command, and empty rather than absent when nothing is set.
    #[test]
    fn run_args_record_the_agent_set_as_a_label() {
        let args = run_args(&spec_with_agents(), None, None);
        assert!(
            args.iter()
                .any(|a| a == "cityhall.workspace.agents=claude,codex"),
            "{args:?}"
        );
        let args = run_args(&spec(), None, None);
        assert!(
            args.iter().any(|a| a == "cityhall.workspace.agents="),
            "{args:?}"
        );
    }

    #[test]
    fn version_and_network_drift_still_trigger_recreate() {
        let spec = spec();
        let wrong_version = container_state("v0.9.0", None, None);
        assert!(needs_recreate(&wrong_version, &spec, None));

        let wrong_network = container_state("v1.0.0", Some("net-a"), None);
        assert!(needs_recreate(&wrong_network, &spec, Some("net-b")));
    }

    #[test]
    fn ps_output_becomes_fleet_runtime_rows() {
        // Real docker shapes: Labels joined, Names a string, State a word.
        let out = concat!(
            r#"{"ID":"a1","Names":"cityhall-workspace-u1","State":"running","Labels":"cityhall.managed=true,cityhall.user_id=1,cityhall.workspace.version=v1.2.3,cityhall.workspace.mode=full"}"#,
            "\n",
            r#"{"ID":"b2","Names":"cityhall-workspace-u2","State":"exited","Labels":"cityhall.managed=true,cityhall.user_id=2,cityhall.workspace.version=v1.0.0"}"#,
            "\n"
        );
        let rows = parse_ps(out);
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            WorkspaceRuntime {
                user_id: 1,
                running: true,
                version: Some("v1.2.3".to_string()),
                mode: Some(WorkspaceMode::Full),
                addr: None,
            }
        );
        // Anything that is not literally "running" is not running: created,
        // paused, and restarting must not read as live.
        assert!(!rows[1].running);
        assert_eq!(rows[1].mode, None);
        assert_eq!(rows[1].user_id, 2);
    }

    /// podman is a supported `CONTAINER_CLI` and disagrees with docker on both
    /// of these field shapes.
    #[test]
    fn ps_output_tolerates_podman_field_shapes() {
        let out = concat!(
            r#"{"Names":["cityhall-workspace-u7"],"State":"running","Labels":{"cityhall.managed":"true","cityhall.user_id":"7","cityhall.workspace.version":"v2.0.0"}}"#,
            "\n"
        );
        let rows = parse_ps(out);
        assert_eq!(
            rows,
            vec![WorkspaceRuntime {
                user_id: 7,
                running: true,
                version: Some("v2.0.0".to_string()),
                mode: Some(WorkspaceMode::Composer),
                addr: None,
            }]
        );
    }

    /// The label is the identity contract, but a container created before it
    /// existed still carries the id in its deterministic name.
    #[test]
    fn ps_falls_back_to_the_container_name_without_a_user_label() {
        let out = r#"{"Names":"cityhall-workspace-u42","State":"running","Labels":"cityhall.managed=true"}"#;
        let rows = parse_ps(out);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].user_id, 42);
        assert_eq!(rows[0].version, None);
    }

    /// One unreadable line must not blank the fleet: the dashboard would go
    /// from "one odd container" to "no workspaces exist".
    #[test]
    fn ps_skips_junk_and_foreign_containers_without_failing() {
        let out = concat!(
            "not json at all\n",
            r#"{"Names":"some-other-app","State":"running","Labels":"role=web"}"#,
            "\n",
            "\n",
            r#"{"Names":"cityhall-workspace-u5","State":"running","Labels":"cityhall.user_id=5"}"#,
            "\n"
        );
        let rows = parse_ps(out);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].user_id, 5);
        assert!(parse_ps("").is_empty());
    }

    #[test]
    fn workspace_names_round_trip_to_user_ids() {
        assert_eq!(user_id_from_name(&container_name(42)), Some(42));
        // podman prefixes a slash on some outputs.
        assert_eq!(user_id_from_name("/cityhall-workspace-u42"), Some(42));
        assert_eq!(user_id_from_name("cityhall-workspace-u42-data"), None);
        assert_eq!(user_id_from_name("postgres"), None);
        assert_eq!(user_id_from_name(""), None);
    }

    #[test]
    fn stats_output_becomes_usage_rows() {
        let out = concat!(
            r#"{"Name":"cityhall-workspace-u1","CPUPerc":"12.34%","MemUsage":"1.5MiB / 7.6GiB"}"#,
            "\n",
            r#"{"Name":"cityhall-workspace-u2","CPUPerc":"0.00%","MemUsage":"512B / 1KiB"}"#,
            "\n"
        );
        let rows = parse_stats(out);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].user_id, 1);
        assert!((rows[0].cpu_percent - 12.34).abs() < 0.001);
        assert_eq!(rows[0].memory_bytes, 1_572_864);
        assert_eq!(rows[0].memory_limit_bytes, Some(8_160_437_862));
        assert_eq!(rows[1].memory_bytes, 512);
        assert_eq!(rows[1].memory_limit_bytes, Some(1024));
    }

    /// A container can stop between the listing and the sample, and podman
    /// spaces its percentage differently. Neither may cost the other rows.
    #[test]
    fn stats_skips_unusable_rows_and_accepts_podman_spacing() {
        let out = concat!(
            r#"{"Name":"cityhall-workspace-u1","CPUPerc":"--","MemUsage":"-- / --"}"#,
            "\n",
            r#"{"Name":"unrelated","CPUPerc":"5.00%","MemUsage":"1MiB / 2MiB"}"#,
            "\n",
            r#"{"Name":"cityhall-workspace-u3","CPUPerc":"7.50 %","MemUsage":"10.5 MB / 1 GB"}"#,
            "\n"
        );
        let rows = parse_stats(out);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].user_id, 3);
        assert!((rows[0].cpu_percent - 7.5).abs() < 0.001);
        // SI units from podman, not silently read as IEC.
        assert_eq!(rows[0].memory_bytes, 10_500_000);
        assert_eq!(rows[0].memory_limit_bytes, Some(1_000_000_000));
    }

    /// A multi-core container legitimately exceeds 100%: clamping it here
    /// would hide the most interesting case on the page.
    #[test]
    fn cpu_percent_above_one_core_is_preserved() {
        assert_eq!(parse_cpu_percent("250.00%"), Some(250.0));
        assert_eq!(parse_cpu_percent("0.00%"), Some(0.0));
        assert_eq!(parse_cpu_percent("--"), None);
        assert_eq!(parse_cpu_percent(""), None);
    }

    #[test]
    fn sizes_distinguish_iec_from_si() {
        assert_eq!(parse_size("1KiB"), Some(1024));
        assert_eq!(parse_size("1kB"), Some(1000));
        assert_eq!(parse_size("1GiB"), Some(1_073_741_824));
        assert_eq!(parse_size("1GB"), Some(1_000_000_000));
        assert_eq!(parse_size("512B"), Some(512));
        assert_eq!(parse_size("512"), Some(512));
        assert_eq!(parse_size("0B"), Some(0));
        assert_eq!(parse_size("--"), None);
        assert_eq!(parse_size("1ZiB"), None);
        assert_eq!(parse_size(""), None);
    }

    #[test]
    fn a_missing_memory_limit_is_absent_not_zero() {
        assert_eq!(parse_mem_usage("1MiB"), Some((1_048_576, None)));
        assert_eq!(parse_mem_usage("1MiB / --"), Some((1_048_576, None)));
        assert_eq!(parse_mem_usage("-- / 1MiB"), None);
    }

    #[test]
    fn a_log_tail_keeps_whole_lines() {
        let dir = std::env::temp_dir().join(format!("cityhall-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("log");

        // Long enough that a byte-counted tail would land mid-line, which is
        // what made a real failure read as "SION build arg is required".
        let body: String = (0..80)
            .map(|i| format!("step {i}: AOE_VERSION build arg is required, and then some\n"))
            .collect();
        std::fs::write(&path, &body).unwrap();
        let tail = log_tail(&path);
        assert!(tail.lines().count() <= 12);
        assert!(tail.len() <= 2000, "unbounded: {} bytes", tail.len());
        assert!(tail.starts_with("step "), "cut mid-line: {tail}");
        assert!(tail.ends_with("some"));

        // One line that cannot fit at all. Keeping whole lines means the tail
        // comes back empty here, and reporting that as "no output" would send an
        // admin looking for a log that does exist.
        std::fs::write(&path, format!("{}\n", "x".repeat(2001))).unwrap();
        let oversized = log_tail(&path);
        assert_ne!(oversized, "command failed (no output)");
        assert!(oversized.contains("2000 bytes"), "{oversized}");

        std::fs::write(&path, "").unwrap();
        assert_eq!(log_tail(&path), "command failed (no output)");
        // Whitespace only is still nothing to show.
        std::fs::write(&path, "\n  \n").unwrap();
        assert_eq!(log_tail(&path), "command failed (no output)");
        assert_eq!(
            log_tail(&dir.join("absent")),
            "command failed (no log available)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
