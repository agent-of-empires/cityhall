//! Kubernetes workspace backend.
//!
//! Shells out to `kubectl` (mirroring the docker backend's CLI approach: no
//! API-client dependencies, only structured `-o json` output is parsed) and
//! assumes CityHall runs in-cluster with a ServiceAccount allowed to manage
//! deployments, services, and PVCs in the workspace namespace (see
//! deploy/k8s/). Per user it reconciles one PVC (the data volume), one
//! ClusterIP Service (the stable endpoint), and one scale-to-zero Deployment
//! with `strategy: Recreate` so at most one pod ever mounts the volume.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use super::{
    daemon_token, foreground_flag, http_probe, plaintext_flag, proxy_allowed_host,
    proxy_allowed_origin, refused_error, Orchestrator, OrchestratorError, Probe, TelemetryPolicy,
    WorkspaceMode, WorkspaceRuntime, WorkspaceSpec, WorkspaceStatus,
};

/// Pod template annotation recording a Full mode workspace. Absent means Composer.
const MODE_ANNOTATION: &str = "cityhall.workspace/mode";
/// Fingerprint of the bundle token on the pod template. The Secret alone
/// changing does not restart a running pod, so a rotation has to change the
/// template to reach a pod, and only on an explicit restart (see `ensure_started`).
const BUNDLE_TOKEN_ANNOTATION: &str = "cityhall.workspace/bundle-token";

/// Port aoe serves on inside the workspace pod.
const AOE_PORT: u16 = 8080;
/// The `$HOME` of the reference image's user `aoe`; the PVC is mounted here, so
/// everything under it (aoe's app dir, agent logins, installs) persists.
const HOME_DIR: &str = "/home/aoe";
const CLI_TIMEOUT: Duration = Duration::from_secs(60);
/// Pod scheduling plus a cold image pull can far exceed the shared 15s
/// readiness window, so this backend polls with its own budget.
const READY_TIMEOUT: Duration = Duration::from_secs(120);
/// kubectl apply prints multiple applied objects as a List. Project only the
/// Deployment identity and its conditions, never the accompanying Secret.
/// The condition array is parsed locally; its messages are not retained in
/// the apply receipt or included in apply diagnostics.
const APPLIED_DEPLOYMENT_OUTPUT: &str = r#"jsonpath={range .items[?(@.kind=="Deployment")]}{.metadata.name}{"\t"}{.metadata.uid}{"\t"}{.metadata.generation}{"\t"}{.status.conditions}{"\n"}{end}"#;

fn redact_apply_projection_error(args: &[&str], stderr: &str) -> bool {
    if args.first() != Some(&"apply") || !args.contains(&APPLIED_DEPLOYMENT_OUTPUT) {
        return false;
    }
    let lower = stderr.to_ascii_lowercase();
    // kubectl's JSONPath debug error may dump the entire input List,
    // including the Secret. Ordinary apply errors keep their diagnostics.
    lower.contains("error executing jsonpath")
        || lower.contains("error parsing jsonpath")
        || lower.contains("error executing template")
        || lower.contains("object given to jsonpath engine")
}

/// In-cluster namespace file mounted into every pod with a ServiceAccount.
const NAMESPACE_FILE: &str = "/var/run/secrets/kubernetes.io/serviceaccount/namespace";

pub fn object_name(user_id: i32) -> String {
    format!("cityhall-workspace-u{user_id}")
}

pub fn pvc_name(user_id: i32) -> String {
    format!("cityhall-workspace-u{user_id}-data")
}

/// Name of the per-user Secret carrying the bundle token and agent
/// credentials, when there is anything to inject.
pub fn secret_name(user_id: i32) -> String {
    format!("cityhall-workspace-u{user_id}-env")
}

pub struct KubectlOrchestrator {
    namespace: String,
    /// PVC size request, e.g. `20Gi`.
    volume_size: String,
    /// Optional PVC storage class; the cluster default when unset.
    storage_class: Option<String>,
    create_failures: Mutex<FailureHistory>,
}

impl KubectlOrchestrator {
    pub fn from_env() -> Self {
        let namespace = std::env::var("WORKSPACE_K8S_NAMESPACE")
            .ok()
            .filter(|n| !n.trim().is_empty())
            .or_else(|| {
                std::fs::read_to_string(NAMESPACE_FILE)
                    .ok()
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty())
            })
            .unwrap_or_else(|| "default".to_string());
        KubectlOrchestrator {
            namespace,
            volume_size: std::env::var("WORKSPACE_K8S_VOLUME_SIZE")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "20Gi".to_string()),
            storage_class: std::env::var("WORKSPACE_K8S_STORAGE_CLASS")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            create_failures: Mutex::new(FailureHistory::default()),
        }
    }

    /// Run kubectl (namespace pinned), returning stdout on success. NotFound
    /// is reported as `Ok(None)` so callers can treat missing objects as
    /// state, not failure.
    async fn run(
        &self,
        args: &[&str],
        stdin: Option<String>,
    ) -> Result<Option<String>, OrchestratorError> {
        let mut cmd = Command::new("kubectl");
        cmd.arg("-n")
            .arg(&self.namespace)
            .args(args)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let run = async {
            let mut child = cmd
                .spawn()
                .map_err(|e| OrchestratorError::Runtime(format!("failed to run kubectl: {e}")))?;
            if let Some(payload) = stdin {
                let mut pipe = child.stdin.take().expect("stdin piped");
                pipe.write_all(payload.as_bytes()).await.map_err(|e| {
                    OrchestratorError::Runtime(format!("failed to feed kubectl stdin: {e}"))
                })?;
                drop(pipe);
            }
            child
                .wait_with_output()
                .await
                .map_err(|e| OrchestratorError::Runtime(format!("kubectl failed: {e}")))
        };
        let output = tokio::time::timeout(CLI_TIMEOUT, run).await.map_err(|_| {
            OrchestratorError::Runtime(format!("kubectl {} timed out", args.join(" ")))
        })??;

        if output.status.success() {
            return Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if redact_apply_projection_error(args, &stderr) {
            return Err(OrchestratorError::Runtime(
                "kubectl apply failed to project the workspace deployment identity".into(),
            ));
        }
        if stderr.to_lowercase().contains("not found") {
            return Ok(None);
        }
        Err(OrchestratorError::Runtime(format!(
            "kubectl {} failed: {}",
            args.join(" "),
            stderr.trim()
        )))
    }

    /// The stable service DNS address the proxy dials from in-cluster.
    fn addr(&self, user_id: i32) -> String {
        format!("{}.{}.svc:{AOE_PORT}", object_name(user_id), self.namespace)
    }

    /// Wait for the applied revision, not an outgoing pod that can still answer
    /// the stable Service while a Recreate rollout has not started yet.
    async fn wait_ready_or_diagnose(
        &self,
        spec: &WorkspaceSpec,
        applied: &AppliedDeployment,
        attempt: Option<FailureAttempt<'_>>,
    ) -> Result<(), OrchestratorError> {
        let addr = self.addr(spec.user_id);
        wait_for_rollout_with_retry(
            spec,
            &addr,
            (applied, attempt),
            (READY_TIMEOUT, Duration::from_millis(500)),
            || self.rollout_deployment(spec.user_id),
            || self.workspace_pods(spec.user_id),
            || http_probe(&addr),
        )
        .await
    }

    async fn rollout_deployment(
        &self,
        user_id: i32,
    ) -> Result<RolloutDeployment, OrchestratorError> {
        let out = self
            .run(
                &["get", "deployment", &object_name(user_id), "-o", "json"],
                None,
            )
            .await?
            .ok_or_else(|| {
                OrchestratorError::Runtime("applied workspace deployment disappeared".into())
            })?;
        serde_json::from_str(out.trim())
            .map_err(|e| OrchestratorError::Runtime(format!("unparseable deployment: {e}")))
    }

    async fn workspace_pods(&self, user_id: i32) -> Result<PodList, OrchestratorError> {
        let selector = format!("cityhall.workspace={}", object_name(user_id));
        let out = self
            .run(&["get", "pods", "-l", &selector, "-o", "json"], None)
            .await?;
        let Some(json) = out else {
            return Ok(PodList { items: Vec::new() });
        };
        serde_json::from_str(json.trim())
            .map_err(|e| OrchestratorError::Runtime(format!("unparseable pod list: {e}")))
    }
}

#[async_trait]
impl Orchestrator for KubectlOrchestrator {
    async fn ensure_started(&self, spec: &WorkspaceSpec) -> Result<String, OrchestratorError> {
        daemon_token::require_or_stop(&spec.version, spec.user_id, || self.stop(spec.user_id))
            .await?;
        if spec.daemon_token.is_none() {
            return Err(daemon_token::missing_token());
        }
        let attempt = FailureHistory::begin(&self.create_failures, spec.user_id);
        // A running pod keeps the mode it started with on a request-driven
        // start: the mode annotation sits on the pod template, so applying a
        // different one would roll a healthy workspace. Only an explicit
        // restart, or a start from scaled to zero, applies the requested mode.
        let live_json = if spec.apply_mode_to_running {
            None
        } else {
            self.run(
                &[
                    "get",
                    "deployment",
                    &object_name(spec.user_id),
                    "-o",
                    "json",
                ],
                None,
            )
            .await?
        };
        let live = live_json.as_deref().and_then(live_mode);
        let spec = &WorkspaceSpec {
            mode: live.unwrap_or(spec.mode),
            ..spec.clone()
        };
        // Declarative reconcile: apply always renders the desired running
        // state (replicas 1, current image), so first start, resume, and
        // version drift are all the same operation.
        let mut manifests = render_manifests(
            spec,
            &self.namespace,
            &self.volume_size,
            self.storage_class.as_deref(),
        );
        // Like the mode, a running pod keeps the bundle token it started with on a
        // request-driven start, so a rotation does not roll a healthy workspace.
        if let Some(fp) = live_json.as_deref().and_then(live_bundle_fingerprint) {
            pin_bundle_fingerprint(&mut manifests, fp);
        }
        let applied = self
            .run(
                &["apply", "-f", "-", "-o", APPLIED_DEPLOYMENT_OUTPUT],
                Some(manifests.to_string()),
            )
            .await?
            .ok_or_else(|| {
                OrchestratorError::Runtime("workspace apply returned no identity".into())
            })?;
        let applied = AppliedDeployment::parse(&applied, &object_name(spec.user_id))?;
        // `apply` only reconciles the objects it is handed, so dropping the
        // Secret from the manifest does not remove it. A user who deletes their
        // last credential would otherwise leave it sitting in a live Secret,
        // unreferenced by any pod and invisible in the UI. Deleting it here is
        // what keeps the object from outliving the values it holds.
        if env_values(spec).is_empty() {
            self.run(
                &[
                    "delete",
                    "secret",
                    &secret_name(spec.user_id),
                    "--ignore-not-found=true",
                ],
                None,
            )
            .await?;
        }
        self.wait_ready_or_diagnose(spec, &applied, attempt).await?;
        Ok(self.addr(spec.user_id))
    }

    async fn stop(&self, user_id: i32) -> Result<(), OrchestratorError> {
        FailureHistory::invalidate(&self.create_failures, user_id);
        self.run(
            &["scale", "deployment", &object_name(user_id), "--replicas=0"],
            None,
        )
        .await?;
        Ok(())
    }

    async fn destroy(&self, user_id: i32) -> Result<(), OrchestratorError> {
        FailureHistory::invalidate(&self.create_failures, user_id);
        let selector = format!("cityhall.user_id={user_id}");
        // --wait=false: PVC finalizers can hold deletion for minutes; the
        // objects are already Terminating and the admin action should not
        // hang on storage teardown.
        self.run(
            &[
                "delete",
                "deployment,service,pvc,secret",
                "-l",
                &selector,
                "--ignore-not-found=true",
                "--wait=false",
            ],
            None,
        )
        .await?;
        Ok(())
    }

    async fn status(&self, user_id: i32) -> Result<WorkspaceStatus, OrchestratorError> {
        let out = self
            .run(
                &["get", "deployment", &object_name(user_id), "-o", "json"],
                None,
            )
            .await?;
        let Some(json) = out else {
            return Ok(WorkspaceStatus::NotCreated);
        };
        let deployment: Deployment = serde_json::from_str(json.trim())
            .map_err(|e| OrchestratorError::Runtime(format!("unparseable deployment: {e}")))?;
        if deployment.status.ready_replicas.unwrap_or(0) >= 1 {
            Ok(WorkspaceStatus::Running {
                addr: self.addr(user_id),
            })
        } else {
            // Scaled to zero, scheduling, or pulling: not reachable yet.
            Ok(WorkspaceStatus::Stopped)
        }
    }

    async fn running_mode(&self, user_id: i32) -> Result<Option<WorkspaceMode>, OrchestratorError> {
        let out = self
            .run(
                &["get", "deployment", &object_name(user_id), "-o", "json"],
                None,
            )
            .await?;
        let Some(json) = out else {
            return Ok(None);
        };
        let deployment: Deployment = serde_json::from_str(json.trim())
            .map_err(|e| OrchestratorError::Runtime(format!("unparseable deployment: {e}")))?;
        if deployment.status.ready_replicas.unwrap_or(0) < 1 {
            return Ok(None);
        }
        Ok(live_mode(&json))
    }

    fn statuses_carry_addr(&self) -> bool {
        true
    }

    /// One `kubectl get deployments` for the whole fleet, replacing a `get
    /// deployment` per user for status and another for the mode.
    async fn statuses(&self) -> Result<Option<Vec<WorkspaceRuntime>>, OrchestratorError> {
        let out = self
            .run(
                &[
                    "get",
                    "deployments",
                    "-l",
                    "cityhall.managed=true",
                    "-o",
                    "json",
                ],
                None,
            )
            .await?;
        let Some(json) = out else {
            return Ok(Some(Vec::new()));
        };
        parse_deployments(&json, |id| self.addr(id)).map(Some)
    }
}

/// The runtime rows of a `kubectl get deployments -o json` list. A Deployment
/// with no parseable `cityhall.user_id` label is skipped, not fatal. `addr`
/// is filled only for a ready one, the same condition `status()` reports
/// `Running` under.
fn parse_deployments(
    json: &str,
    addr: impl Fn(i32) -> String,
) -> Result<Vec<WorkspaceRuntime>, OrchestratorError> {
    let list: serde_json::Value = serde_json::from_str(json.trim())
        .map_err(|e| OrchestratorError::Runtime(format!("unparseable deployment list: {e}")))?;
    let items = list["items"]
        .as_array()
        .ok_or_else(|| OrchestratorError::Runtime("deployment list has no items array".into()))?;
    Ok(items
        .iter()
        .filter_map(|item| {
            let user_id: i32 = item["metadata"]["labels"]["cityhall.user_id"]
                .as_str()?
                .parse()
                .ok()?;
            let running = item["status"]["readyReplicas"].as_i64().unwrap_or(0) >= 1;
            Some(WorkspaceRuntime {
                user_id,
                running,
                version: item["spec"]["template"]["metadata"]["annotations"]
                    ["cityhall.workspace.version"]
                    .as_str()
                    .map(str::to_string),
                mode: running.then(|| live_mode(&item.to_string())).flatten(),
                addr: running.then(|| addr(user_id)),
            })
        })
        .collect())
}

/// The mode a Deployment is running in, or `None` when it is scaled to zero
/// (or unparseable), in which case the requested mode applies. The mode is
/// recorded only for Full, so an absent annotation on a live Deployment is
/// Composer.
fn live_mode(deployment_json: &str) -> Option<WorkspaceMode> {
    let v: serde_json::Value = serde_json::from_str(deployment_json.trim()).ok()?;
    if v["spec"]["replicas"].as_i64().unwrap_or(0) < 1 {
        return None;
    }
    Some(WorkspaceMode::from_stored(
        v["spec"]["template"]["metadata"]["annotations"][MODE_ANNOTATION].as_str(),
    ))
}

/// The bundle-token fingerprint a live Deployment's pods were created with
/// (`Some(None)` when it carries none), or `None` when it is scaled to zero or
/// unparseable, in which case the requested token applies.
fn live_bundle_fingerprint(deployment_json: &str) -> Option<Option<String>> {
    let v: serde_json::Value = serde_json::from_str(deployment_json.trim()).ok()?;
    if v["spec"]["replicas"].as_i64().unwrap_or(0) < 1 {
        return None;
    }
    Some(
        v["spec"]["template"]["metadata"]["annotations"][BUNDLE_TOKEN_ANNOTATION]
            .as_str()
            .map(str::to_string),
    )
}

/// Make the Deployment's template carry `live` (or no annotation) instead of
/// the requested fingerprint, so applying it does not roll the pod.
fn pin_bundle_fingerprint(manifests: &mut serde_json::Value, live: Option<String>) {
    let Some(items) = manifests["items"].as_array_mut() else {
        return;
    };
    for item in items.iter_mut().filter(|i| i["kind"] == "Deployment") {
        let annotations = &mut item["spec"]["template"]["metadata"]["annotations"];
        match &live {
            Some(fp) => annotations[BUNDLE_TOKEN_ANNOTATION] = json!(fp),
            None => {
                if let Some(map) = annotations.as_object_mut() {
                    map.remove(BUNDLE_TOKEN_ANNOTATION);
                }
            }
        }
    }
}

/// Every environment value the workspace needs: the bundle location and
/// token (when configured), every agent credential, and the daemon token. Empty when there is
/// nothing to inject, in which case the caller emits neither a Secret nor an
/// `envFrom` referencing one.
///
/// `BTreeMap` rather than `Vec` because this becomes a Secret's `stringData`
/// object, which has no order to preserve, and a stable key order keeps the
/// rendered manifest deterministic for tests and diffs.
fn env_values(spec: &WorkspaceSpec) -> std::collections::BTreeMap<String, String> {
    let mut values = std::collections::BTreeMap::new();
    if let Some(bundle) = &spec.bundle {
        values.insert("AOE_CITYHALL_BUNDLE_URL".to_string(), bundle.url.clone());
        values.insert(
            "AOE_CITYHALL_BUNDLE_TOKEN".to_string(),
            bundle.token.clone(),
        );
    }
    for (name, value) in spec.telemetry.env_pairs() {
        values.insert(name.to_string(), value.to_string());
    }
    for (name, value) in &spec.agent_env.pairs {
        values.insert(name.clone(), value.expose().to_string());
    }
    if let Some(token) = &spec.daemon_token {
        values.insert(
            daemon_token::ENV_VAR.to_string(),
            token.expose().to_string(),
        );
    }
    values
}

/// The desired-state manifests for one workspace: PVC + Service + Deployment,
/// as a `kind: List` JSON document `kubectl apply` consumes from stdin.
fn render_manifests(
    spec: &WorkspaceSpec,
    namespace: &str,
    volume_size: &str,
    storage_class: Option<&str>,
) -> serde_json::Value {
    let name = object_name(spec.user_id);
    let labels = json!({
        "cityhall.managed": "true",
        "cityhall.user_id": spec.user_id.to_string(),
        "cityhall.workspace": name,
    });
    let mut pvc_spec = json!({
        "accessModes": ["ReadWriteOnce"],
        "resources": { "requests": { "storage": volume_size } },
    });
    if let Some(class) = storage_class {
        pvc_spec["storageClassName"] = json!(class);
    }

    let mut container = json!({
        "name": "aoe",
        "image": spec.image,
        // No `command`: that would override the image's entrypoint, which is
        // where the reference image seeds `$HOME` on the
        // volume. Passing the whole command as `args` instead matches
        // what the docker backend does, and an image with no entrypoint runs
        // these as the command anyway. The wrapper (never the entrypoint) writes
        // the daemon token, and for force-on asserts the telemetry policy, before
        // aoe serves.
        "args": daemon_token::wrap_command(spec.telemetry, vec![
            "aoe".to_string(),
            "serve".to_string(),
            "--host".to_string(), "0.0.0.0".to_string(),
            "--port".to_string(), AOE_PORT.to_string(),
            // aoe adopts the per-workspace token the wrapper
            // writes (see `daemon_token`); the proxy presents
            // it as the bearer.
            "--auth".to_string(), "token".to_string(),
            "--behind-proxy".to_string(),
            // The proxy forwards the public Host and
            // Origin, both of which aoe's DNS-rebinding
            // gate requires on the allowlist.
            "--allowed-host".to_string(), proxy_allowed_host(),
            "--allowed-origin".to_string(), proxy_allowed_origin(),
        ]
        .into_iter()
        // Composer mode is the locked-down end-user client (composer +
        // structured view only); Full mode omits the flag.
        .chain(spec.mode.cityhall_flag().map(String::from))
        .chain(plaintext_flag(&spec.version))
        .chain(foreground_flag(&spec.version))
        .collect()),
        "ports": [{ "containerPort": AOE_PORT }],
        // No root and no sudo in a workspace: without this a setuid binary in a
        // derived image could still elevate. No read-only root filesystem, a
        // workspace writes outside $HOME (tmux sockets, /tmp, installs).
        "securityContext": {
            "allowPrivilegeEscalation": false,
            "capabilities": { "drop": ["ALL"] },
            "seccompProfile": { "type": "RuntimeDefault" },
        },
        // `subPath` keeps the volume's `lost+found` out of `$HOME`.
        "volumeMounts": [{ "name": "data", "mountPath": HOME_DIR, "subPath": "home" }],
    });

    // Which coding agents to install is not a secret, so it goes straight on the
    // container rather than into the per-user Secret the credentials use. Only
    // emitted when something is configured, so a pod template without the
    // feature in use is byte-identical to what it was before.
    if !spec.agents.is_empty() {
        container["env"] = json!([{ "name": crate::agents::ENV_VAR, "value": spec.agents }]);
    }

    let env_values = env_values(spec);
    let mut items = vec![
        json!({
            "apiVersion": "v1",
            "kind": "PersistentVolumeClaim",
            "metadata": { "name": pvc_name(spec.user_id), "namespace": namespace, "labels": labels },
            "spec": pvc_spec,
        }),
        json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": { "name": name, "namespace": namespace, "labels": labels },
            "spec": {
                "selector": { "cityhall.workspace": name },
                "ports": [{ "port": AOE_PORT, "targetPort": AOE_PORT }],
            },
        }),
    ];

    // A literal `env` array on the Deployment would put the bundle token and
    // every agent credential in plaintext anywhere `kubectl get deployment -o
    // yaml` reaches. Routing them through a dedicated Secret and `envFrom`
    // keeps the Deployment manifest itself free of the values; note that a
    // Kubernetes Secret is not encrypted at rest unless the cluster enables
    // that (e.g. a KMS-backed EncryptionConfiguration), so this is about
    // keeping literals out of the Deployment, not strong secrecy on its own.
    if !env_values.is_empty() {
        container["envFrom"] = json!([{ "secretRef": { "name": secret_name(spec.user_id) } }]);
        items.push(json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": { "name": secret_name(spec.user_id), "namespace": namespace, "labels": labels },
            "type": "Opaque",
            "stringData": env_values,
        }));
    }

    let mut annotations = json!({
        // Version drives pod recreation on apply.
        "cityhall.workspace.version": spec.version,
        // Editing the Secret alone does not restart running
        // pods; changing this annotation changes the pod
        // template, which is what makes the Deployment roll
        // to pick up a new credential set.
        "cityhall.workspace/env-fingerprint": spec.agent_env.fingerprint,
    });
    // Same reason as the fingerprint: the policy changes the pod's environment
    // and args, so the template has to change for the Deployment to roll.
    // Written only when a policy is actually forced, so deploying this feature
    // leaves an existing workspace's template byte-identical and does not roll
    // every pod in the namespace for a setting nobody has touched yet.
    // Fingerprint only, never the token. The changed args already roll pods
    // once on upgrade; this makes a future token rotation roll them too, since
    // the Secret alone changing does not restart running pods.
    if let Some(token) = &spec.daemon_token {
        annotations["cityhall.workspace/daemon-token"] =
            json!(daemon_token::fingerprint(token.expose()));
    }
    if spec.bundle.is_some() {
        annotations[BUNDLE_TOKEN_ANNOTATION] = json!(spec.bundle_token_fingerprint());
    }
    if spec.telemetry != TelemetryPolicy::UserChoice {
        annotations["cityhall.workspace/telemetry-policy"] = json!(spec.telemetry.as_str());
    }
    // The agent set already changes the pod template through the container's
    // `env` above, so this is not what makes a change roll. It is here so the
    // applied set is readable on the Deployment without diffing container
    // environments, the way the version annotation is. Written only when a set is
    // configured, for the same reason the telemetry annotation is.
    if !spec.agents.is_empty() {
        annotations["cityhall.workspace/agents"] = json!(spec.agents);
    }

    // The mode changes the container's args, so the template has to change for
    // the Deployment to roll. Written only for Full, so an existing Composer
    // workspace's template stays byte-identical and an upgrade rolls nothing.
    if spec.mode == WorkspaceMode::Full {
        annotations[MODE_ANNOTATION] = json!(spec.mode.as_str());
    }

    items.push(json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": { "name": name, "namespace": namespace, "labels": labels },
        "spec": {
            "replicas": 1,
            // Never two pods on one RWO volume during a version change.
            "strategy": { "type": "Recreate" },
            "selector": { "matchLabels": { "cityhall.workspace": name } },
            "template": {
                "metadata": {
                    "labels": labels,
                    "annotations": annotations,
                },
                "spec": {
                    // The workspace never talks to the Kubernetes API, so it
                    // gets no ServiceAccount token. The reference image runs as
                    // uid 1000; fsGroup makes the volume writable by it.
                    "automountServiceAccountToken": false,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 1000,
                        "fsGroup": 1000,
                        // The default re-applies group-write to every directory in
                        // the volume on each pod start, and aoe refuses a $HOME
                        // whose directories are writable by their group.
                        "fsGroupChangePolicy": "OnRootMismatch",
                    },
                    // The kubelet creates a `subPath` directory root-owned and
                    // world-writable, which fsGroup does not change, and aoe
                    // refuses to run under a $HOME like that. So the directory
                    // is created first, owned by uid 1000 and not writable by
                    // anyone else. Root only here, with just the two
                    // capabilities the chown and chmod need; the workspace
                    // container never runs as root. Overriding `command` skips
                    // the image entrypoint.
                    "initContainers": [{
                        "name": "init-home",
                        "image": spec.image,
                        "command": ["install", "-d", "-o", "1000", "-g", "1000", "-m", "0755", "/vol/home"],
                        "securityContext": {
                            "runAsUser": 0,
                            "runAsNonRoot": false,
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"], "add": ["CHOWN", "FOWNER"] },
                        },
                        "volumeMounts": [{ "name": "data", "mountPath": "/vol" }],
                    }],
                    "containers": [container],
                    "volumes": [{
                        "name": "data",
                        "persistentVolumeClaim": { "claimName": pvc_name(spec.user_id) },
                    }],
                },
            },
        },
    }));

    json!({
        "apiVersion": "v1",
        "kind": "List",
        "items": items,
    })
}

#[derive(Deserialize)]
struct Deployment {
    status: DeploymentStatus,
}

#[derive(Deserialize)]
struct DeploymentStatus {
    #[serde(rename = "readyReplicas")]
    ready_replicas: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CreateFailureAtApply {
    Unknown,
    Absent,
    Present(Option<String>),
}

impl CreateFailureAtApply {
    fn parse(raw: Option<&str>) -> Self {
        let Some(raw) = raw else {
            return Self::Unknown;
        };
        if raw.trim().is_empty() {
            return Self::Absent;
        }
        match serde_json::from_str::<Option<Vec<KubernetesCondition>>>(raw) {
            Ok(None) => Self::Absent,
            Ok(Some(conditions)) => Self::from_conditions(&conditions),
            // Malformed diagnostic projection must not block startup, but
            // cannot prove that a later condition is new.
            Err(_) => Self::Unknown,
        }
    }

    fn from_conditions(conditions: &[KubernetesCondition]) -> Self {
        let mut progressing = conditions.iter().filter(|c| c.kind == "Progressing");
        let Some(condition) = progressing.next() else {
            return Self::Absent;
        };
        if progressing.next().is_some()
            || !matches!(condition.status.as_str(), "True" | "False" | "Unknown")
        {
            return Self::Unknown;
        }
        if condition.is_create_failure() {
            Self::Present(
                condition
                    .last_update_time
                    .as_ref()
                    .filter(|updated| !updated.is_empty() && updated.as_str() != "null")
                    .cloned(),
            )
        } else {
            Self::Absent
        }
    }
}

// Remember the last verified absence or attributed failure at a previous timeout.
// The controller may leave the exact same condition on an unchanged retry,
// without advancing observedGeneration or refreshing lastUpdateTime.
const FAILURE_HISTORY_CAP: usize = 128;
const FAILURE_PROOF_TTL: Duration = Duration::from_secs(600);

struct FailureProof {
    uid: String,
    generation: i64,
    condition: CreateFailureAtApply,
    proved_at: Instant,
}

impl FailureProof {
    fn fresh_at(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.proved_at) < FAILURE_PROOF_TTL
    }
}

struct FailureSlot {
    ticket: u64,
    proof: Option<FailureProof>,
}

#[derive(Default)]
struct FailureHistory {
    next: u64,
    slots: BTreeMap<i32, FailureSlot>,
}

impl FailureHistory {
    fn begin(history: &Mutex<Self>, user_id: i32) -> Option<FailureAttempt<'_>> {
        Self::begin_at(history, user_id, Instant::now())
    }

    fn begin_at(history: &Mutex<Self>, user_id: i32, now: Instant) -> Option<FailureAttempt<'_>> {
        let mut state = history.lock().ok()?;
        state.next = state.next.checked_add(1)?;
        let ticket = state.next;
        state
            .slots
            .retain(|_, slot| slot.proof.as_ref().is_none_or(|proof| proof.fresh_at(now)));
        // Consume existing proof: an aborted/failed/superseded attempt must
        // not leave it available to a later retry.
        let prior = state
            .slots
            .remove(&user_id)
            .and_then(|slot| slot.proof)
            .filter(|proof| proof.fresh_at(now));
        if state.slots.len() >= FAILURE_HISTORY_CAP {
            let oldest = state
                .slots
                .iter()
                .min_by_key(|(_, slot)| slot.ticket)
                .map(|(&user, _)| user)?;
            state.slots.remove(&oldest);
        }
        state.slots.insert(
            user_id,
            FailureSlot {
                ticket,
                proof: None,
            },
        );
        Some(FailureAttempt {
            history,
            user_id,
            ticket,
            prior,
        })
    }

    fn invalidate(history: &Mutex<Self>, user_id: i32) {
        if let Ok(mut state) = history.lock() {
            state.slots.remove(&user_id);
        }
    }
}

struct FailureAttempt<'a> {
    history: &'a Mutex<FailureHistory>,
    user_id: i32,
    ticket: u64,
    prior: Option<FailureProof>,
}

impl FailureAttempt<'_> {
    fn tracker(&self, applied: &AppliedDeployment) -> CreateFailureTracker {
        self.tracker_at(applied, Instant::now())
    }

    fn tracker_at(&self, applied: &AppliedDeployment, now: Instant) -> CreateFailureTracker {
        let mut tracker = CreateFailureTracker::new(applied);
        let current = self.history.lock().ok().is_some_and(|state| {
            state
                .slots
                .get(&self.user_id)
                .is_some_and(|slot| slot.ticket == self.ticket)
        });
        if current {
            tracker.reported = self.prior.as_ref().is_some_and(|proof| {
                proof.fresh_at(now)
                    && proof.uid == applied.uid
                    && proof.generation == applied.generation
                    && matches!(
                        (&proof.condition, &applied.create_failure),
                        (
                            CreateFailureAtApply::Absent,
                            CreateFailureAtApply::Present(_)
                        ) | (
                            CreateFailureAtApply::Present(Some(_)),
                            CreateFailureAtApply::Present(Some(_))
                        )
                    )
            });
        }
        tracker
    }

    fn finish(&self, applied: &AppliedDeployment, tracker: &CreateFailureTracker) {
        self.finish_at(applied, tracker, Instant::now());
    }

    fn finish_at(&self, applied: &AppliedDeployment, tracker: &CreateFailureTracker, now: Instant) {
        if !tracker.qualified {
            return;
        }
        if !matches!(
            &tracker.latest,
            CreateFailureAtApply::Absent | CreateFailureAtApply::Present(Some(_))
        ) {
            return;
        }
        let proved_at = self
            .prior
            .as_ref()
            .filter(|proof| {
                proof.uid == applied.uid
                    && proof.generation == applied.generation
                    && matches!(&proof.condition, CreateFailureAtApply::Present(Some(_)))
                    && proof.condition == tracker.latest
            })
            .map_or(now, |proof| proof.proved_at);
        if now.saturating_duration_since(proved_at) >= FAILURE_PROOF_TTL {
            return;
        }
        let Ok(mut state) = self.history.lock() else {
            return;
        };
        let Some(slot) = state.slots.get_mut(&self.user_id) else {
            return;
        };
        if slot.ticket != self.ticket {
            return;
        }
        slot.proof = Some(FailureProof {
            uid: applied.uid.clone(),
            generation: applied.generation,
            condition: tracker.latest.clone(),
            proved_at,
        });
    }
}

impl Drop for FailureAttempt<'_> {
    fn drop(&mut self) {
        let Ok(mut state) = self.history.lock() else {
            return;
        };
        if state
            .slots
            .get(&self.user_id)
            .is_some_and(|slot| slot.ticket == self.ticket && slot.proof.is_none())
        {
            state.slots.remove(&self.user_id);
        }
    }
}

struct CreateFailureTracker {
    latest: CreateFailureAtApply,
    reported: bool,
    qualified: bool,
}

impl CreateFailureTracker {
    fn new(applied: &AppliedDeployment) -> Self {
        Self {
            latest: applied.create_failure.clone(),
            reported: false,
            qualified: false,
        }
    }

    fn observe(&mut self, conditions: &[KubernetesCondition]) -> bool {
        use CreateFailureAtApply::{Absent, Present};
        let next = CreateFailureAtApply::from_conditions(conditions);
        self.reported = match (&self.latest, &next) {
            (Absent, Present(_)) => true,
            (Present(Some(before)), Present(Some(after))) if before != after => true,
            // Kubernetes may suppress an identical Status/Reason update.
            // Keep a proved new occurrence through identical polls, but do
            // not infer one from a condition already present at apply.
            (Present(before), Present(after)) if before == after => self.reported,
            _ => false,
        };
        self.latest = next;
        self.reported
    }
}

#[derive(Debug, PartialEq, Eq)]
struct AppliedDeployment {
    uid: String,
    generation: i64,
    create_failure: CreateFailureAtApply,
}

impl AppliedDeployment {
    fn parse(output: &str, expected_name: &str) -> Result<Self, OrchestratorError> {
        let invalid = || {
            OrchestratorError::Runtime(
                "kubectl apply did not return a unique workspace deployment identity".into(),
            )
        };
        let mut lines = output.lines().filter(|line| !line.trim().is_empty());
        let Some(line) = lines.next() else {
            return Err(invalid());
        };
        let mut fields = line.splitn(4, '\t');
        let (Some(name), Some(uid), Some(generation)) =
            (fields.next(), fields.next(), fields.next())
        else {
            return Err(invalid());
        };
        if name != expected_name
            || uid.is_empty()
            || uid.chars().any(char::is_whitespace)
            || lines.next().is_some()
        {
            return Err(invalid());
        }
        let generation = generation
            .parse::<i64>()
            .ok()
            .filter(|generation| *generation > 0)
            .ok_or_else(invalid)?;
        Ok(Self {
            uid: uid.to_owned(),
            generation,
            create_failure: CreateFailureAtApply::parse(fields.next()),
        })
    }
}

/// A stricter read for readiness than `Deployment`, which is also used by
/// status and mode queries that only need the last ready-replica count.
#[derive(Deserialize)]
struct RolloutDeployment {
    metadata: RolloutMetadata,
    spec: RolloutSpec,
    #[serde(default)]
    status: RolloutStatus,
}

#[derive(Deserialize)]
struct RolloutMetadata {
    uid: String,
    generation: i64,
    #[serde(rename = "deletionTimestamp")]
    deletion_timestamp: Option<String>,
}

#[derive(Deserialize)]
struct RolloutSpec {
    replicas: i32,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RolloutStatus {
    observed_generation: Option<i64>,
    replicas: Option<i32>,
    updated_replicas: Option<i32>,
    ready_replicas: Option<i32>,
    available_replicas: Option<i32>,
    #[serde(default)]
    conditions: Vec<KubernetesCondition>,
}

#[derive(Deserialize)]
struct KubernetesCondition {
    #[serde(rename = "type")]
    kind: String,
    status: String,
    reason: Option<String>,
    message: Option<String>,
    #[serde(rename = "lastUpdateTime")]
    last_update_time: Option<String>,
}

impl KubernetesCondition {
    fn is_create_failure(&self) -> bool {
        self.kind == "Progressing"
            && self.status == "False"
            && self.reason.as_deref() == Some("ReplicaSetCreateError")
    }

    fn diagnostic(&self) -> Option<String> {
        match (&self.reason, &self.message) {
            (Some(reason), Some(message)) => Some(format!("{reason}: {message}")),
            (Some(reason), None) => Some(reason.clone()),
            (None, Some(message)) => Some(message.clone()),
            (None, None) => None,
        }
    }
}

impl RolloutDeployment {
    fn check_applied(&self, applied: &AppliedDeployment) -> Result<(), OrchestratorError> {
        if self.metadata.uid != applied.uid
            || self.metadata.generation != applied.generation
            || self.metadata.deletion_timestamp.is_some()
            || self.spec.replicas != 1
        {
            return Err(OrchestratorError::Runtime(
                "applied workspace deployment was replaced or changed while waiting".into(),
            ));
        }
        Ok(())
    }

    fn observed(&self) -> bool {
        self.status
            .observed_generation
            .is_some_and(|generation| generation >= self.metadata.generation)
    }

    /// The controller counts all replicas but updated replicas belong to the
    /// new ReplicaSet. For Recreate with one replica, equality excludes an
    /// outgoing replica even if that replica still reports Ready.
    fn only_updated_replica(&self) -> bool {
        self.observed()
            && self.status.replicas == Some(1)
            && self.status.updated_replicas == Some(1)
    }

    fn complete(&self) -> bool {
        self.only_updated_replica()
            && self.status.ready_replicas == Some(1)
            && self.status.available_replicas == Some(1)
    }

    fn diagnostic(&self, new_create_failure: bool) -> Option<String> {
        let observed = self.observed();
        // Generation one has no earlier revision of this Deployment UID.
        // Preserve first-launch diagnostics even if the failure is already
        // present in the apply receipt or that receipt has no condition data.
        let first_generation = self.metadata.generation == 1;
        let conditions = &self.status.conditions;
        // A newly attributed ReplicaSet creation failure can coexist with the
        // deleted ReplicaSet's old ReplicaFailure. Prefer it regardless of order.
        conditions
            .iter()
            .find(|condition| {
                condition.is_create_failure() && (first_generation || new_create_failure)
            })
            .or_else(|| {
                // Observation alone does not reset inherited Progressing conditions.
                conditions.iter().find(|condition| {
                    !condition.is_create_failure()
                        && observed
                        && ((condition.kind == "ReplicaFailure" && condition.status == "True")
                            || (condition.kind == "Progressing" && condition.status == "False"))
                })
            })
            .and_then(KubernetesCondition::diagnostic)
    }
}

#[derive(Deserialize)]
struct PodList {
    items: Vec<Pod>,
}

impl PodList {
    /// Completed and terminating pods may still be listed, but neither counts
    /// as an active replica. More than one active pod remains ambiguous.
    fn sole_live_pod(&self) -> Option<&Pod> {
        let mut live = self.items.iter().filter(|pod| {
            pod.metadata.deletion_timestamp.is_none()
                && !matches!(pod.status.phase.as_deref(), Some("Succeeded" | "Failed"))
        });
        let pod = live.next()?;
        if live.next().is_some() {
            return None;
        }
        Some(pod)
    }
}

#[derive(Deserialize)]
struct Pod {
    #[serde(default)]
    metadata: PodMetadata,
    status: PodStatus,
}

#[derive(Default, Deserialize)]
struct PodMetadata {
    #[serde(rename = "deletionTimestamp")]
    deletion_timestamp: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PodStatus {
    phase: Option<String>,
    container_statuses: Option<Vec<ContainerStatus>>,
    init_container_statuses: Option<Vec<ContainerStatus>>,
    #[serde(default)]
    conditions: Vec<KubernetesCondition>,
}

impl PodStatus {
    fn ready(&self) -> bool {
        self.phase.as_deref() == Some("Running")
            && self
                .conditions
                .iter()
                .any(|condition| condition.kind == "Ready" && condition.status == "True")
    }

    fn image_pull_failure(&self) -> Option<(&ContainerStatus, &str)> {
        self.init_container_statuses
            .iter()
            .chain(self.container_statuses.iter())
            .flatten()
            .filter_map(|status| {
                let reason = status.state.as_ref()?.waiting.as_ref()?.reason.as_deref()?;
                Some((status, reason))
            })
            .find(|(_, reason)| {
                matches!(
                    *reason,
                    "ErrImagePull" | "ImagePullBackOff" | "InvalidImageName"
                )
            })
    }

    fn diagnostic(&self) -> Option<String> {
        self.conditions
            .iter()
            .find(|condition| condition.kind == "PodScheduled" && condition.status == "False")
            .and_then(KubernetesCondition::diagnostic)
    }
}

#[derive(Deserialize)]
struct ContainerStatus {
    name: Option<String>,
    image: Option<String>,
    state: Option<ContainerStateK8s>,
}

#[derive(Deserialize)]
struct ContainerStateK8s {
    waiting: Option<WaitingState>,
}

#[derive(Deserialize)]
struct WaitingState {
    reason: Option<String>,
}

/// A Deployment read can invalidate a previously eligible pod, but cannot
/// refresh the pod's diagnostic. Keep the two sources separate until the
/// next completed pod read (or newer Deployment evidence) clears the pod.
fn refresh_deployment_diagnostic(
    current: &RolloutDeployment,
    create_failure: &mut CreateFailureTracker,
    pod_diagnostic: &mut Option<String>,
) -> Option<String> {
    if !current.only_updated_replica() || current.status.ready_replicas == Some(1) {
        *pod_diagnostic = None;
    }
    let reported = create_failure.observe(&current.status.conditions);
    let diagnostic = current.diagnostic(reported);
    create_failure.qualified = matches!(&create_failure.latest, CreateFailureAtApply::Absent)
        || (reported
            && matches!(
                &create_failure.latest,
                CreateFailureAtApply::Present(Some(_))
            ));
    diagnostic
}

/// Keep one deadline across all Kubernetes reads and the HTTP probe. The
/// injected readers let tests prove that an outgoing pod is never probed.
#[cfg(test)]
async fn wait_for_rollout<D, DF, P, PF, H, HF>(
    spec: &WorkspaceSpec,
    addr: &str,
    applied: &AppliedDeployment,
    timing: (Duration, Duration),
    deployment: D,
    pods: P,
    probe: H,
) -> Result<(), OrchestratorError>
where
    D: FnMut() -> DF,
    DF: std::future::Future<Output = Result<RolloutDeployment, OrchestratorError>>,
    P: FnMut() -> PF,
    PF: std::future::Future<Output = Result<PodList, OrchestratorError>>,
    H: FnMut() -> HF,
    HF: std::future::Future<Output = Probe>,
{
    wait_for_rollout_with_retry(spec, addr, (applied, None), timing, deployment, pods, probe).await
}

async fn wait_for_rollout_with_retry<D, DF, P, PF, H, HF>(
    spec: &WorkspaceSpec,
    addr: &str,
    context: (&AppliedDeployment, Option<FailureAttempt<'_>>),
    timing: (Duration, Duration),
    mut deployment: D,
    mut pods: P,
    mut probe: H,
) -> Result<(), OrchestratorError>
where
    D: FnMut() -> DF,
    DF: std::future::Future<Output = Result<RolloutDeployment, OrchestratorError>>,
    P: FnMut() -> PF,
    PF: std::future::Future<Output = Result<PodList, OrchestratorError>>,
    H: FnMut() -> HF,
    HF: std::future::Future<Output = Probe>,
{
    let (budget, interval) = timing;
    let mut deployment_diagnostic = None;
    let mut pod_diagnostic = None;
    let (applied, attempt) = context;
    let mut create_failure = attempt.as_ref().map_or_else(
        || CreateFailureTracker::new(applied),
        |attempt| attempt.tracker(applied),
    );
    let wait = async {
        loop {
            let current = deployment().await?;
            current.check_applied(applied)?;
            // Clear stale Deployment evidence immediately. Preserve eligible
            // pod evidence while the next pod read uses the timeout budget.
            deployment_diagnostic =
                refresh_deployment_diagnostic(&current, &mut create_failure, &mut pod_diagnostic);
            let current_pods = pods().await?;
            let pod = current_pods.sole_live_pod();
            // Deployment counts prove the sole live pod belongs to the applied
            // revision. Don't diagnose an old pod while the rollout replaces it.
            let updated_pod = pod.filter(|_| current.only_updated_replica());
            pod_diagnostic = updated_pod.and_then(|pod| pod.status.diagnostic());
            if let Some((container, reason)) =
                updated_pod.and_then(|pod| pod.status.image_pull_failure())
            {
                // An external rollout can replace the deployment between the
                // rollout status and pod reads. Confirm before attributing an
                // image error to the applied specification.
                let confirmed = deployment().await?;
                confirmed.check_applied(applied)?;
                deployment_diagnostic = refresh_deployment_diagnostic(
                    &confirmed,
                    &mut create_failure,
                    &mut pod_diagnostic,
                );
                if confirmed.only_updated_replica() {
                    let name = container
                        .name
                        .as_deref()
                        .filter(|name| !name.is_empty())
                        .unwrap_or("<unknown>");
                    let workspace_container = matches!(name, "aoe" | "init-home");
                    let image = match container.image.as_deref().filter(|image| !image.is_empty()) {
                        Some(image) => format!("'{image}'"),
                        None if workspace_container => {
                            format!("<unknown> (configured workspace image '{}')", spec.image)
                        }
                        None => "<unknown>".to_string(),
                    };
                    let detail =
                        format!("container '{name}' image {image} cannot be pulled ({reason})");
                    if workspace_container {
                        return Err(OrchestratorError::ArtifactMissing(format!(
                            "workspace {detail}; push it to a registry the cluster can reach \
                             or fix the image template / version in the workspace settings"
                        )));
                    }
                    return Err(OrchestratorError::Runtime(format!(
                        "{detail}; check the container image and registry access in the cluster"
                    )));
                }
                tokio::time::sleep(interval).await;
                continue;
            }
            if current.complete() && updated_pod.is_some_and(|pod| pod.status.ready()) {
                match probe().await {
                    Probe::Ready => {
                        // A concurrent replacement during the HTTP probe must
                        // not turn a response from another revision into success.
                        let confirmed = deployment().await?;
                        confirmed.check_applied(applied)?;
                        deployment_diagnostic = refresh_deployment_diagnostic(
                            &confirmed,
                            &mut create_failure,
                            &mut pod_diagnostic,
                        );
                        if confirmed.complete() {
                            return Ok(());
                        }
                    }
                    Probe::Refused(detail) => {
                        let confirmed = deployment().await?;
                        confirmed.check_applied(applied)?;
                        deployment_diagnostic = refresh_deployment_diagnostic(
                            &confirmed,
                            &mut create_failure,
                            &mut pod_diagnostic,
                        );
                        if confirmed.complete() {
                            return Err(refused_error(addr, &detail));
                        }
                    }
                    Probe::NotReady => {}
                }
            }
            tokio::time::sleep(interval).await;
        }
    };
    match tokio::time::timeout(budget, wait).await {
        Ok(result) => result,
        Err(_) => {
            if let Some(attempt) = attempt {
                attempt.finish(applied, &create_failure);
            }
            let detail = deployment_diagnostic
                .or(pod_diagnostic)
                .map_or_else(String::new, |reason| format!(": {reason}"));
            Err(OrchestratorError::Runtime(format!(
                "workspace at {addr} did not become ready within {budget:?}{detail}"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::{FOREGROUND_FLAG, PLAINTEXT_FLAG};

    fn bundle_spec(token: &str) -> WorkspaceSpec {
        WorkspaceSpec {
            bundle: Some(super::super::BundleAccess {
                url: "http://cityhall/api/workspace-bundle".to_string(),
                token: token.to_string(),
            }),
            ..spec()
        }
    }

    fn template_annotation(manifests: &serde_json::Value) -> Option<String> {
        manifests["items"]
            .as_array()?
            .iter()
            .find(|i| i["kind"] == "Deployment")?["spec"]["template"]["metadata"]["annotations"]
            [BUNDLE_TOKEN_ANNOTATION]
            .as_str()
            .map(str::to_string)
    }

    /// A rotation changes the pod template only where it is meant to: an
    /// explicit restart or a scaled-to-zero start renders the new fingerprint,
    /// a running pod is pinned to the one it has.
    #[test]
    fn a_rotated_bundle_token_rolls_the_pod_only_when_not_pinned() {
        let render = |token: &str| render_manifests(&bundle_spec(token), "ns", "1Gi", None);
        let old = render("old-token");
        let new = render("new-token");
        let (old_fp, new_fp) = (template_annotation(&old), template_annotation(&new));
        assert!(old_fp.is_some() && old_fp != new_fp);

        let live = |m: &serde_json::Value| {
            json!({ "spec": { "replicas": 1, "template": m["items"].as_array().unwrap()
                .iter().find(|i| i["kind"] == "Deployment").unwrap()["spec"]["template"].clone() } })
            .to_string()
        };
        let mut pinned = new.clone();
        pin_bundle_fingerprint(&mut pinned, live_bundle_fingerprint(&live(&old)).unwrap());
        assert_eq!(template_annotation(&pinned), old_fp);

        // A Deployment from before the annotation: pinned to "none", not rolled.
        let mut legacy = new.clone();
        pin_bundle_fingerprint(&mut legacy, None);
        assert_eq!(template_annotation(&legacy), None);

        // Scaled to zero: the requested token applies.
        let zero = json!({ "spec": { "replicas": 0 } }).to_string();
        assert_eq!(live_bundle_fingerprint(&zero), None);
    }

    fn spec() -> WorkspaceSpec {
        WorkspaceSpec {
            user_id: 42,
            image: "registry.example.com/aoe:v1.0.0".to_string(),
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

    /// A distinctive credential value: any assertion below that finds this
    /// substring outside the Secret item has found a leak into the
    /// Deployment.
    /// Distinctive bundle token: a plain substring check on it cannot be
    /// confused with the word `token` in a manifest.
    const BUNDLE_PROBE: &str = "bundle-probe-7f3a";
    const SECRET_VALUE: &str = "sk-super-secret-value";

    fn spec_with_bundle_and_agent_env() -> WorkspaceSpec {
        WorkspaceSpec {
            bundle: Some(super::super::BundleAccess {
                url: "http://cityhall.cityhall.svc:3000/api/workspace-bundle".to_string(),
                token: BUNDLE_PROBE.to_string(),
            }),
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

    #[test]
    fn env_values_collects_bundle_and_agent_pairs() {
        let values = env_values(&spec_with_bundle_and_agent_env());
        assert_eq!(
            values.get("AOE_CITYHALL_BUNDLE_URL").map(String::as_str),
            Some("http://cityhall.cityhall.svc:3000/api/workspace-bundle")
        );
        assert_eq!(
            values.get("AOE_CITYHALL_BUNDLE_TOKEN").map(String::as_str),
            Some(BUNDLE_PROBE)
        );
        assert_eq!(
            values.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some(SECRET_VALUE)
        );
    }

    /// Also the condition `ensure_started` deletes the Secret on: emptiness here
    /// is what says the object has nothing left to hold. A user who deletes their
    /// last credential lands back on exactly this spec, since `AgentEnv` with no
    /// pairs fingerprints empty, so it is indistinguishable from never having had
    /// one.
    #[test]
    fn env_values_is_empty_with_nothing_to_inject() {
        assert!(env_values(&spec()).is_empty());
    }

    /// The other side of that branch. With the config bundle configured, its URL
    /// and token alone keep the Secret populated, so reconciling a user who has
    /// no agent credentials must leave it in place. Getting this wrong would
    /// delete the bundle token on every reconcile rather than in the one case the
    /// deletion is for.
    #[test]
    fn a_bundle_with_no_agent_credentials_still_needs_a_secret() {
        let spec = WorkspaceSpec {
            bundle: Some(super::super::BundleAccess {
                url: "http://cityhall.cityhall.svc:3000/api/workspace-bundle".to_string(),
                token: BUNDLE_PROBE.to_string(),
            }),
            ..spec()
        };
        let values = env_values(&spec);
        assert!(!values.is_empty(), "the bundle alone must keep the Secret");
        assert!(!values.contains_key("ANTHROPIC_API_KEY"));

        let m = render_manifests(&spec, "cityhall", "5Gi", None);
        let items = m["items"].as_array().unwrap();
        assert!(items.iter().any(|i| i["kind"] == "Secret"));
        let dep = items.iter().find(|i| i["kind"] == "Deployment").unwrap();
        assert_eq!(
            dep["spec"]["template"]["spec"]["containers"][0]["envFrom"][0]["secretRef"]["name"],
            "cityhall-workspace-u42-env"
        );
    }

    #[test]
    fn names_are_deterministic() {
        assert_eq!(object_name(42), "cityhall-workspace-u42");
        assert_eq!(pvc_name(42), "cityhall-workspace-u42-data");
        assert_eq!(secret_name(42), "cityhall-workspace-u42-env");
    }

    #[test]
    fn manifests_render_pvc_service_and_recreate_deployment() {
        let m = render_manifests(&spec(), "cityhall", "5Gi", None);
        let items = m["items"].as_array().unwrap();
        // No credentials configured: PVC + Service + Deployment only, no Secret.
        assert_eq!(items.len(), 3);
        let (pvc, svc, dep) = (&items[0], &items[1], &items[2]);

        assert_eq!(pvc["kind"], "PersistentVolumeClaim");
        assert_eq!(pvc["metadata"]["name"], "cityhall-workspace-u42-data");
        assert_eq!(pvc["spec"]["resources"]["requests"]["storage"], "5Gi");
        // No storageClassName key unless configured: the cluster default applies.
        assert!(pvc["spec"].get("storageClassName").is_none());

        assert_eq!(
            svc["spec"]["selector"]["cityhall.workspace"],
            "cityhall-workspace-u42"
        );

        assert_eq!(dep["spec"]["strategy"]["type"], "Recreate");
        assert_eq!(dep["spec"]["replicas"], 1);
        assert_eq!(
            dep["spec"]["template"]["metadata"]["annotations"]["cityhall.workspace.version"],
            "v1.0.0"
        );
        // No credentials: an empty fingerprint annotation, not a missing key,
        // so the rendered manifest shape stays stable.
        assert_eq!(
            dep["spec"]["template"]["metadata"]["annotations"]
                ["cityhall.workspace/env-fingerprint"],
            ""
        );
        let pod = &dep["spec"]["template"]["spec"];
        assert_eq!(pod["automountServiceAccountToken"], false);
        assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
        assert_eq!(pod["securityContext"]["runAsUser"], 1000);
        assert_eq!(pod["securityContext"]["fsGroup"], 1000);
        assert_eq!(
            pod["securityContext"]["fsGroupChangePolicy"],
            "OnRootMismatch"
        );
        // The only root container creates `home` for uid 1000; the workspace
        // container sets no user of its own, so it keeps the pod's non-root one.
        let init = &pod["initContainers"][0];
        assert_eq!(init["securityContext"]["runAsUser"], 0);
        assert_eq!(init["securityContext"]["runAsNonRoot"], false);
        assert_eq!(init["securityContext"]["allowPrivilegeEscalation"], false);
        assert_eq!(init["securityContext"]["readOnlyRootFilesystem"], true);
        assert_eq!(
            init["securityContext"]["capabilities"]["drop"],
            json!(["ALL"])
        );
        assert_eq!(
            init["securityContext"]["capabilities"]["add"],
            json!(["CHOWN", "FOWNER"])
        );
        assert_eq!(
            init["command"],
            json!([
                "install",
                "-d",
                "-o",
                "1000",
                "-g",
                "1000",
                "-m",
                "0755",
                "/vol/home"
            ])
        );
        assert_eq!(init["volumeMounts"][0]["mountPath"], "/vol");
        // The workspace container keeps the pod's non-root user and is hardened
        // without a read-only root filesystem.
        let main_sc = &pod["containers"][0]["securityContext"];
        assert_eq!(main_sc["allowPrivilegeEscalation"], false);
        assert_eq!(main_sc["capabilities"]["drop"], json!(["ALL"]));
        assert_eq!(main_sc["seccompProfile"]["type"], "RuntimeDefault");
        assert!(main_sc.get("readOnlyRootFilesystem").is_none());
        assert!(main_sc.get("runAsUser").is_none());
        let container = &dep["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(container["image"], "registry.example.com/aoe:v1.0.0");
        // The whole command travels in `args`, and `command` stays absent so the
        // image entrypoint still runs. Setting `command` would override it, and
        // the reference image seeds `$HOME` from there, so a new workspace
        // would start without its shell defaults.
        assert!(container.get("command").is_none());
        // The wrapper is always present; aoe's own argv follows the script.
        assert_eq!(container["args"][0], "sh");
        assert_eq!(container["args"][3], "aoe");
        assert_eq!(container["args"][4], "serve");
        // Nothing to inject: no envFrom referencing a Secret that does not exist.
        assert!(container.get("envFrom").is_none());
        // No agents configured: neither the env nor the annotation is written, so
        // a pod template for an install not using the feature is byte-identical
        // to what it was before the feature existed and no pod rolls on upgrade.
        assert!(container.get("env").is_none());
        assert!(dep["spec"]["template"]["metadata"]["annotations"]
            .get("cityhall.workspace/agents")
            .is_none());
        assert_eq!(container["volumeMounts"][0]["mountPath"], "/home/aoe");
        assert_eq!(container["volumeMounts"][0]["subPath"], "home");
        // Workspaces are locked-down end-user clients, never full dashboards.
        let args = container["args"].as_array().unwrap();
        assert!(args.iter().any(|a| a == "--cityhall"));
        // --behind-proxy without this makes `aoe serve` refuse to start.
        assert!(args.iter().any(|a| a == "--allowed-host"));
    }

    /// The Secret carries the values; the Deployment references it through
    /// `envFrom` and must not contain any literal secret value itself.
    #[test]
    fn manifests_route_credentials_through_a_secret_not_the_deployment() {
        let spec = spec_with_bundle_and_agent_env();
        let m = render_manifests(&spec, "cityhall", "5Gi", None);
        let items = m["items"].as_array().unwrap();
        assert_eq!(items.len(), 4, "expected PVC, Service, Secret, Deployment");

        let secret = items
            .iter()
            .find(|i| i["kind"] == "Secret")
            .expect("a Secret must be emitted when there is something to inject");
        assert_eq!(secret["metadata"]["name"], "cityhall-workspace-u42-env");
        assert_eq!(secret["metadata"]["labels"]["cityhall.user_id"], "42");
        assert_eq!(secret["stringData"]["ANTHROPIC_API_KEY"], SECRET_VALUE);
        assert_eq!(
            secret["stringData"]["AOE_CITYHALL_BUNDLE_TOKEN"],
            BUNDLE_PROBE
        );

        let dep = items.iter().find(|i| i["kind"] == "Deployment").unwrap();
        let container = &dep["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(
            container["envFrom"][0]["secretRef"]["name"],
            "cityhall-workspace-u42-env"
        );
        assert!(container.get("env").is_none());

        // The Deployment's own JSON must never carry the literal value, only
        // the Secret does.
        let dep_text = dep.to_string();
        assert!(
            !dep_text.contains(SECRET_VALUE),
            "credential value leaked into the Deployment: {dep_text}"
        );
        assert!(
            !dep_text.contains(BUNDLE_PROBE),
            "bundle token leaked into the Deployment: {dep_text}"
        );

        // Changing the fingerprint changes the pod template, which is what
        // makes the Deployment roll on apply (editing the Secret alone
        // does not restart running pods).
        assert_eq!(
            dep["spec"]["template"]["metadata"]["annotations"]
                ["cityhall.workspace/env-fingerprint"],
            "abc123fingerprint"
        );
    }

    fn spec_with_telemetry(policy: TelemetryPolicy) -> WorkspaceSpec {
        WorkspaceSpec {
            telemetry: policy,
            ..spec()
        }
    }

    fn deployment(policy: TelemetryPolicy) -> serde_json::Value {
        let m = render_manifests(&spec_with_telemetry(policy), "cityhall", "5Gi", None);
        m["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["kind"] == "Deployment")
            .unwrap()
            .clone()
    }

    fn deployment_for(spec: &WorkspaceSpec) -> serde_json::Value {
        let m = render_manifests(spec, "cityhall", "5Gi", None);
        m["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["kind"] == "Deployment")
            .unwrap()
            .clone()
    }

    #[test]
    fn container_args_omit_cityhall_only_in_full_mode() {
        let args_of = |spec: &WorkspaceSpec| {
            deployment_for(spec)["spec"]["template"]["spec"]["containers"][0]["args"]
                .as_array()
                .unwrap()
                .clone()
        };
        assert!(args_of(&spec()).iter().any(|a| a == "--cityhall"));
        let full = args_of(&WorkspaceSpec {
            mode: WorkspaceMode::Full,
            ..spec()
        });
        assert!(!full.iter().any(|a| a == "--cityhall"));
        assert!(full.iter().any(|a| a == "--auth"));
    }

    #[test]
    fn a_live_deployment_reports_its_recorded_mode_and_a_stopped_one_none() {
        let dep = |replicas: i64, annotation: Option<&str>| {
            let annotations = annotation
                .map(|m| json!({ MODE_ANNOTATION: m }))
                .unwrap_or_else(|| json!({}));
            json!({"spec": {"replicas": replicas,
                "template": {"metadata": {"annotations": annotations}}}})
            .to_string()
        };
        assert_eq!(live_mode(&dep(1, None)), Some(WorkspaceMode::Composer));
        assert_eq!(live_mode(&dep(1, Some("full"))), Some(WorkspaceMode::Full));
        // Scaled to zero: the requested mode applies.
        assert_eq!(live_mode(&dep(0, Some("full"))), None);
        assert_eq!(live_mode("not json"), None);
    }

    /// Only Full is annotated, so a Composer pod's template is unchanged by
    /// this feature (an upgrade rolls nothing) and a Full pod's differs (a mode
    /// change rolls the Deployment).
    #[test]
    fn the_mode_annotation_is_written_only_for_full() {
        let composer = deployment_for(&spec());
        assert!(composer["spec"]["template"]["metadata"]["annotations"]
            .get("cityhall.workspace/mode")
            .is_none());
        let full = deployment_for(&WorkspaceSpec {
            mode: WorkspaceMode::Full,
            ..spec()
        });
        assert_eq!(
            full["spec"]["template"]["metadata"]["annotations"]["cityhall.workspace/mode"],
            "full"
        );
        assert_ne!(composer["spec"]["template"], full["spec"]["template"]);
    }

    /// The annotation is what makes the Deployment roll, so it must appear for a
    /// forced policy and must NOT appear for `user_choice`: writing it there too
    /// would change every existing workspace's pod template on upgrade and roll
    /// every pod in the namespace for a setting nobody has touched.
    #[test]
    fn only_a_forced_telemetry_policy_annotates_the_pod_template() {
        let annotations =
            |policy| deployment(policy)["spec"]["template"]["metadata"]["annotations"].clone();
        assert!(annotations(TelemetryPolicy::UserChoice)
            .get("cityhall.workspace/telemetry-policy")
            .is_none());
        assert_eq!(
            annotations(TelemetryPolicy::ForceOn)["cityhall.workspace/telemetry-policy"],
            "force_on"
        );
    }

    #[test]
    fn container_args_pass_each_gated_flag_only_to_an_aoe_that_knows_it() {
        for (version, plaintext, foreground) in [
            ("v1.21.0", false, false),
            ("v1.22.0", true, false),
            ("v1.27.0", true, false),
            ("v1.28.0", true, true),
        ] {
            let spec = WorkspaceSpec {
                version: version.to_string(),
                ..spec()
            };
            let m = render_manifests(&spec, "cityhall", "5Gi", None);
            let dep = m["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["kind"] == "Deployment")
                .unwrap();
            let args = dep["spec"]["template"]["spec"]["containers"][0]["args"]
                .as_array()
                .unwrap();
            let has = |flag: &str| args.iter().any(|a| a == flag);
            assert_eq!(has(PLAINTEXT_FLAG), plaintext, "{version}");
            assert_eq!(has(FOREGROUND_FLAG), foreground, "{version}");
        }
    }

    /// Force-on wraps the container's args, never its `command`, which would
    /// take the image's ENTRYPOINT out of the picture. Every serve argument
    /// stays its own list element.
    #[test]
    fn force_on_wraps_the_container_args() {
        let dep = deployment(TelemetryPolicy::ForceOn);
        let container = &dep["spec"]["template"]["spec"]["containers"][0];
        let args = container["args"].as_array().unwrap();
        assert_eq!(args[0], "sh");
        assert_eq!(args[1], "-c");
        assert!(args[2].as_str().unwrap().contains("aoe telemetry enable"));
        assert_eq!(args[3], "aoe");
        assert_eq!(args[4], "serve");
        assert!(container.get("command").is_none());
    }

    /// Force-off travels as `DO_NOT_TRACK`, so a deployment with no credentials
    /// and no bundle still needs the Secret that policy rides in.
    #[test]
    fn force_off_injects_do_not_track_through_the_secret() {
        let m = render_manifests(
            &spec_with_telemetry(TelemetryPolicy::ForceOff),
            "cityhall",
            "5Gi",
            None,
        );
        let items = m["items"].as_array().unwrap();
        let secret = items
            .iter()
            .find(|i| i["kind"] == "Secret")
            .expect("force-off has a variable to inject, so a Secret is emitted");
        assert_eq!(secret["stringData"]["DO_NOT_TRACK"], "1");
    }

    /// The agent set is not a credential: it belongs on the container, not in
    /// the per-user Secret. It still has to change the pod template, or an
    /// admin's change would apply to nothing that already exists.
    #[test]
    fn the_agent_set_is_plain_pod_environment_and_rolls_the_deployment() {
        let spec = WorkspaceSpec {
            agents: "claude,codex".to_string(),
            ..spec()
        };
        let m = render_manifests(&spec, "cityhall", "5Gi", None);
        let items = m["items"].as_array().unwrap();
        // Agents alone are not a reason to emit a Secret.
        assert!(!items.iter().any(|i| i["kind"] == "Secret"));

        let dep = items.iter().find(|i| i["kind"] == "Deployment").unwrap();
        let container = &dep["spec"]["template"]["spec"]["containers"][0];
        assert_eq!(container["env"][0]["name"], "CITYHALL_AGENTS");
        assert_eq!(container["env"][0]["value"], "claude,codex");
        assert!(container.get("envFrom").is_none());
        assert_eq!(
            dep["spec"]["template"]["metadata"]["annotations"]["cityhall.workspace/agents"],
            "claude,codex"
        );
    }

    const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn spec_with_token() -> WorkspaceSpec {
        WorkspaceSpec {
            daemon_token: Some(crate::crypto::Secret::new(TEST_TOKEN.to_string())),
            ..spec()
        }
    }

    /// The token rides in the per-user Secret, only its fingerprint is on the
    /// pod template, and aoe is launched under `--auth token`.
    #[test]
    fn the_daemon_token_rides_the_secret_and_only_its_fingerprint_rolls_pods() {
        let m = render_manifests(&spec_with_token(), "cityhall", "5Gi", None);
        let items = m["items"].as_array().unwrap();
        let secret = items.iter().find(|i| i["kind"] == "Secret").unwrap();
        assert_eq!(secret["stringData"]["CITYHALL_DAEMON_TOKEN"], TEST_TOKEN);

        let dep = items.iter().find(|i| i["kind"] == "Deployment").unwrap();
        let dep_text = dep.to_string();
        assert!(!dep_text.contains(TEST_TOKEN), "{dep_text}");
        let fp = daemon_token::fingerprint(TEST_TOKEN);
        assert_eq!(
            dep["spec"]["template"]["metadata"]["annotations"]["cityhall.workspace/daemon-token"],
            fp.as_str()
        );

        let args = dep["spec"]["template"]["spec"]["containers"][0]["args"]
            .as_array()
            .unwrap();
        let at = args.iter().position(|a| a == "--auth").unwrap();
        assert_eq!(args[at + 1], "token");
        assert!(!args.iter().any(|a| a == "none"), "{args:?}");

        // A different token changes the template, so the Deployment rolls.
        let other = WorkspaceSpec {
            daemon_token: Some(crate::crypto::Secret::new("f".repeat(64))),
            ..spec()
        };
        let m2 = render_manifests(&other, "cityhall", "5Gi", None);
        let dep2 = m2["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["kind"] == "Deployment")
            .unwrap();
        assert_ne!(
            dep["spec"]["template"]["metadata"]["annotations"],
            dep2["spec"]["template"]["metadata"]["annotations"]
        );
    }

    #[tokio::test]
    async fn ensure_started_refuses_old_aoe_and_a_missing_token() {
        let orch = KubectlOrchestrator::from_env();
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
    fn manifests_pin_storage_class_when_configured() {
        let m = render_manifests(&spec(), "cityhall", "10Gi", Some("fast-ssd"));
        assert_eq!(m["items"][0]["spec"]["storageClassName"], "fast-ssd");
    }

    /// A `kubectl get deployments` list item.
    fn dep_item(
        user: &str,
        ready: Option<i64>,
        replicas: i64,
        mode: Option<&str>,
    ) -> serde_json::Value {
        let annotations = match mode {
            Some(m) => json!({ MODE_ANNOTATION: m, "cityhall.workspace.version": "v1" }),
            None => json!({ "cityhall.workspace.version": "v1" }),
        };
        let mut status = json!({});
        if let Some(r) = ready {
            status["readyReplicas"] = json!(r);
        }
        json!({
            "metadata": { "labels": { "cityhall.user_id": user } },
            "spec": { "replicas": replicas,
                "template": { "metadata": { "annotations": annotations } } },
            "status": status,
        })
    }

    #[test]
    fn running_mode_needs_a_ready_pod_and_a_live_template() {
        // The same rule `running_mode()` applies to one `get deployment`.
        let mode = |item: serde_json::Value| {
            parse_deployments(&json!({ "items": [item] }).to_string(), |_| String::new()).unwrap()
                [0]
            .mode
        };
        assert_eq!(
            mode(dep_item("1", Some(1), 1, Some("full"))),
            Some(WorkspaceMode::Full)
        );
        assert_eq!(
            mode(dep_item("1", Some(1), 1, None)),
            Some(WorkspaceMode::Composer)
        );
        // Not ready (scheduling or pulling) and scaled to zero: no mode.
        assert_eq!(mode(dep_item("1", None, 1, Some("full"))), None);
        assert_eq!(mode(dep_item("1", Some(0), 0, Some("full"))), None);
    }

    #[test]
    fn one_deployment_list_answers_status_mode_and_address_for_all() {
        let list = json!({ "items": [
            dep_item("1", Some(1), 1, Some("full")),
            dep_item("2", Some(1), 1, None),
            dep_item("3", None, 0, None),
            // No usable identity: skipped, not fatal.
            dep_item("not-a-number", Some(1), 1, None),
        ]})
        .to_string();
        let rows = parse_deployments(&list, |id| format!("w{id}:{AOE_PORT}")).unwrap();
        assert_eq!(
            rows,
            vec![
                WorkspaceRuntime {
                    user_id: 1,
                    running: true,
                    version: Some("v1".to_string()),
                    mode: Some(WorkspaceMode::Full),
                    addr: Some(format!("w1:{AOE_PORT}")),
                },
                WorkspaceRuntime {
                    user_id: 2,
                    running: true,
                    version: Some("v1".to_string()),
                    mode: Some(WorkspaceMode::Composer),
                    addr: Some(format!("w2:{AOE_PORT}")),
                },
                WorkspaceRuntime {
                    user_id: 3,
                    running: false,
                    version: Some("v1".to_string()),
                    mode: None,
                    addr: None,
                },
            ]
        );
        assert!(parse_deployments("", |_| String::new()).is_err());
        assert!(parse_deployments("{}", |_| String::new()).is_err());
        assert!(parse_deployments(r#"{"items":null}"#, |_| String::new()).is_err());
        assert!(parse_deployments(r#"{"items":[]}"#, |_| String::new())
            .unwrap()
            .is_empty());
    }

    #[test]
    fn deployment_status_parses() {
        let running: Deployment =
            serde_json::from_str(r#"{"status":{"readyReplicas":1}}"#).unwrap();
        assert_eq!(running.status.ready_replicas, Some(1));
        let stopped: Deployment = serde_json::from_str(r#"{"status":{}}"#).unwrap();
        assert_eq!(stopped.status.ready_replicas, None);
    }

    #[test]
    fn pod_waiting_reason_parses() {
        let json = r#"{"items":[{"status":{"containerStatuses":[
            {"name":"aoe","image":"registry.example.com/aoe:v1.0.0","state":{"waiting":{"reason":"ImagePullBackOff","message":"..."}}}
        ]}}]}"#;
        let pods: PodList = serde_json::from_str(json).unwrap();
        let (container, reason) = pods
            .sole_live_pod()
            .unwrap()
            .status
            .image_pull_failure()
            .unwrap();
        assert_eq!(container.name.as_deref(), Some("aoe"));
        assert_eq!(
            container.image.as_deref(),
            Some("registry.example.com/aoe:v1.0.0")
        );
        assert_eq!(reason, "ImagePullBackOff");
    }

    #[test]
    fn empty_waiting_state_does_not_hide_another_container_pull_failure() {
        let pods: PodList = serde_json::from_value(json!({"items":[{"status":{
            "initContainerStatuses":[
                {"name":"init-home","image":"workspace","state":{"waiting":{}}},
                {"name":"istio-init","image":"mesh","state":{"waiting":{"reason":"ErrImagePull"}}}
            ]
        }}]}))
        .unwrap();
        let (container, reason) = pods
            .sole_live_pod()
            .unwrap()
            .status
            .image_pull_failure()
            .unwrap();
        assert_eq!(container.name.as_deref(), Some("istio-init"));
        assert_eq!(container.image.as_deref(), Some("mesh"));
        assert_eq!(reason, "ErrImagePull");
    }

    fn rollout(observed: i64, updated: i32, total: i32, ready: i32) -> RolloutDeployment {
        serde_json::from_value(json!({
            "metadata": {"uid":"deployment-uid","generation":2},
            "spec":{"replicas":1},
            "status":{"observedGeneration":observed,"updatedReplicas":updated,
                "replicas":total,"readyReplicas":ready,"availableReplicas":ready}
        }))
        .unwrap()
    }

    fn applied() -> AppliedDeployment {
        AppliedDeployment {
            uid: "deployment-uid".into(),
            generation: 2,
            create_failure: CreateFailureAtApply::Unknown,
        }
    }

    fn ready_pods() -> PodList {
        serde_json::from_value(json!({"items":[{"metadata":{},
            "status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}]}}]}))
        .unwrap()
    }

    #[test]
    fn apply_receipt_names_one_deployment_and_its_generation() {
        let expected = AppliedDeployment {
            uid: "deployment-uid".into(),
            generation: 2,
            create_failure: CreateFailureAtApply::Absent,
        };
        assert_eq!(
            AppliedDeployment::parse(
                "cityhall-workspace-u42\tdeployment-uid\t2\t\n",
                "cityhall-workspace-u42"
            )
            .unwrap(),
            expected
        );
        for bad in [
            "",
            "cityhall-workspace-u41\tdeployment-uid\t2",
            "cityhall-workspace-u42\t\t2",
            "cityhall-workspace-u42\tdeployment-uid\t0",
            "cityhall-workspace-u42\tdeployment-uid\t2\ncityhall-workspace-u42\tother\t3",
        ] {
            assert!(AppliedDeployment::parse(bad, "cityhall-workspace-u42").is_err());
        }
    }

    #[test]
    fn only_the_applied_observed_generation_can_finish() {
        assert!(!rollout(1, 1, 1, 1).complete());
        assert!(!rollout(2, 0, 1, 1).complete());
        assert!(!rollout(2, 1, 2, 1).complete());
        assert!(!rollout(2, 1, 1, 0).complete());
        assert!(rollout(2, 1, 1, 1).complete());

        let mut replaced = rollout(2, 1, 1, 1);
        replaced.metadata.uid = "other-uid".into();
        assert!(replaced.check_applied(&applied()).is_err());
        let mut changed = rollout(3, 1, 1, 1);
        changed.metadata.generation = 3;
        assert!(changed.check_applied(&applied()).is_err());
    }

    #[test]
    fn only_a_unique_non_terminating_pod_can_be_ready() {
        let terminating = json!({"metadata":{"deletionTimestamp":"2026-01-01T00:00:00Z"},
            "status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}]}});
        let ready =
            json!({"status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}]}});
        for items in [
            vec![],
            vec![terminating.clone()],
            vec![ready.clone(), ready.clone()],
            vec![terminating.clone(), ready.clone(), ready.clone()],
        ] {
            let pods: PodList = serde_json::from_value(json!({"items":items})).unwrap();
            assert!(pods.sole_live_pod().is_none());
        }
        let pods: PodList = serde_json::from_value(json!({"items":[terminating, ready,
            {"status":{"phase":"Succeeded"}}, {"status":{"phase":"Failed"}}]}))
        .unwrap();
        let pod = pods.sole_live_pod().unwrap();
        assert!(pod.metadata.deletion_timestamp.is_none());
        assert!(pod.status.ready());
    }

    fn first_create_failure(generation: i64, observed: Option<i64>) -> RolloutDeployment {
        let mut deployment = rollout(observed.unwrap_or(0), 0, 0, 0);
        deployment.metadata.generation = generation;
        deployment.status.observed_generation = observed;
        deployment.status.conditions.push(KubernetesCondition {
            kind: "Progressing".into(),
            status: "False".into(),
            reason: Some("ReplicaSetCreateError".into()),
            message: Some("exceeded quota".into()),
            last_update_time: Some("2026-01-01T00:00:02Z".into()),
        });
        deployment
    }

    fn applied_progressing(generation: i64, condition: &str) -> AppliedDeployment {
        AppliedDeployment::parse(
            &format!("cityhall-workspace-u42\tdeployment-uid\t{generation}\t{condition}\n"),
            "cityhall-workspace-u42",
        )
        .unwrap()
    }

    fn failure_snapshot(updated: Option<&str>) -> String {
        json!([{"type":"Progressing","status":"False","reason":"ReplicaSetCreateError",
            "lastUpdateTime":updated,"message":"earlier details"}])
        .to_string()
    }

    fn diagnostic_since_apply(
        deployment: &RolloutDeployment,
        applied: &AppliedDeployment,
    ) -> Option<String> {
        let mut tracker = CreateFailureTracker::new(applied);
        deployment.diagnostic(tracker.observe(&deployment.status.conditions))
    }

    #[test]
    fn replica_set_create_failure_does_not_reuse_stale_generation() {
        let prior = applied_progressing(2, &failure_snapshot(Some("2026-01-01T00:00:02Z")));
        let restored = applied_progressing(
            2,
            r#"[{"type":"Progressing","status":"True","reason":"NewReplicaSetAvailable","lastUpdateTime":"2026-01-01T00:00:02Z"}]"#,
        );
        let unknown = applied_progressing(2, &failure_snapshot(None));
        for observed in [None, Some(0), Some(1), Some(2)] {
            let mut failure = first_create_failure(2, observed);
            assert!(diagnostic_since_apply(&failure, &prior).is_none());
            assert!(diagnostic_since_apply(&failure, &unknown).is_none());
            // Different status/reason from the apply snapshot is enough, even
            // if both conditions share a timestamp.
            assert!(diagnostic_since_apply(&failure, &restored).is_some());
            assert!(!failure.complete());
            failure.status.conditions[0].last_update_time = Some("2026-01-01T00:00:03Z".into());
            assert!(diagnostic_since_apply(&failure, &prior).is_some());
            failure.status.conditions[0].last_update_time = None;
            assert!(diagnostic_since_apply(&failure, &prior).is_none());
        }
        for observed in [None, Some(0)] {
            let mut first = first_create_failure(1, observed);
            let first_at_apply = failure_snapshot(None);
            for condition in ["", "invalid", first_at_apply.as_str()] {
                let initial = applied_progressing(1, condition);
                assert!(diagnostic_since_apply(&first, &initial).is_some());
                assert!(!first.complete());
            }
            first.status.conditions[0].reason = Some("ProgressDeadlineExceeded".into());
            assert!(diagnostic_since_apply(&first, &applied_progressing(1, "")).is_none());
        }
    }

    #[test]
    fn a_new_occurrence_after_the_old_condition_clears_is_retained() {
        let applied = applied_progressing(2, &failure_snapshot(Some("2026-01-01T00:00:02Z")));
        let mut tracker = CreateFailureTracker::new(&applied);
        let failure = first_create_failure(2, Some(1));
        assert!(!tracker.observe(&failure.status.conditions));
        assert!(!tracker.observe(&[]));
        assert!(tracker.observe(&failure.status.conditions));
        assert!(tracker.observe(&failure.status.conditions));
    }

    #[test]
    fn apply_diagnostic_projection_is_conservative_when_incomplete() {
        for condition in [
            "",
            "null",
            "[]",
            r#"[{"type":"Progressing","status":"True","reason":"NewReplicaSetAvailable"}]"#,
        ] {
            assert_eq!(
                applied_progressing(2, condition).create_failure,
                CreateFailureAtApply::Absent
            );
        }
        for updated in [None, Some(""), Some("null")] {
            assert_eq!(
                applied_progressing(2, &failure_snapshot(updated)).create_failure,
                CreateFailureAtApply::Present(None)
            );
        }
        for condition in [
            "invalid",
            r#"[{"type":"Progressing","reason":"ReplicaSetCreateError"}]"#,
            r#"[{"type":"Progressing","status":"True"},{"type":"Progressing","status":"False"}]"#,
        ] {
            assert_eq!(
                applied_progressing(2, condition).create_failure,
                CreateFailureAtApply::Unknown
            );
        }
        assert!(redact_apply_projection_error(
            &["apply", "-f", "-", "-o", APPLIED_DEPLOYMENT_OUTPUT],
            "error executing jsonpath: object given to jsonpath engine was: secret"
        ));
        assert!(!redact_apply_projection_error(
            &["apply", "-f", "-", "-o", APPLIED_DEPLOYMENT_OUTPUT],
            "Error from server (Forbidden): exceeded quota"
        ));
    }

    #[tokio::test]
    async fn create_failure_timeout_reports_only_new_or_first_launch_conditions() {
        use std::future::ready;
        let old = failure_snapshot(Some("2026-01-01T00:00:02Z"));
        let changed = failure_snapshot(Some("2026-01-01T00:00:01Z"));
        for (generation, observed, condition, reports_failure) in [
            (1, None, old.as_str(), true),
            (2, Some(1), changed.as_str(), true),
            (2, Some(1), old.as_str(), false),
            (2, Some(1), "[]", true),
        ] {
            let applied = applied_progressing(generation, condition);
            let error = wait_for_rollout(
                &spec(),
                "service",
                &applied,
                (Duration::from_millis(30), Duration::from_secs(1)),
                || ready(Ok(first_create_failure(generation, observed))),
                || ready(Ok(PodList { items: Vec::new() })),
                || -> std::future::Ready<Probe> { panic!("HTTP must not be probed") },
            )
            .await
            .unwrap_err();
            assert_eq!(
                error
                    .to_string()
                    .contains("ReplicaSetCreateError: exceeded quota"),
                reports_failure
            );
        }
    }

    async fn failed_retry(
        applied: &AppliedDeployment,
        attempt: Option<FailureAttempt<'_>>,
        clear: bool,
    ) -> String {
        use std::future::ready;
        let error = wait_for_rollout_with_retry(
            &spec(),
            "service",
            (applied, attempt),
            (Duration::from_millis(30), Duration::from_secs(1)),
            || {
                let mut current =
                    first_create_failure(applied.generation, Some(applied.generation - 1));
                current.metadata.uid = applied.uid.clone();
                if clear {
                    current.status.conditions.clear();
                }
                ready(Ok(current))
            },
            || ready(Ok(PodList { items: Vec::new() })),
            || -> std::future::Ready<Probe> { panic!("HTTP must not be probed") },
        )
        .await
        .unwrap_err();
        error.to_string()
    }

    #[tokio::test]
    async fn unchanged_retry_keeps_only_the_previous_proved_rollout_failure() {
        let history = Mutex::new(FailureHistory::default());
        let user = 42;
        let initial = applied_progressing(2, "[]");
        let failure = failure_snapshot(Some("2026-01-01T00:00:02Z"));
        let inherited = applied_progressing(2, &failure);
        let same_generation = || FailureHistory::begin(&history, user);
        assert!(!failed_retry(&inherited, same_generation(), false)
            .await
            .contains("exceeded quota"));
        assert!(failed_retry(&initial, same_generation(), false)
            .await
            .contains("exceeded quota"));
        assert!(failed_retry(&inherited, same_generation(), false)
            .await
            .contains("exceeded quota"));
        assert!(!failed_retry(&inherited, same_generation(), true)
            .await
            .contains("exceeded quota"));
        // The previous timeout proved the condition cleared. A new failure
        // on this same revision is attributable even if it appeared between starts.
        assert!(failed_retry(&inherited, same_generation(), false)
            .await
            .contains("exceeded quota"));

        for replace_uid in [false, true] {
            assert!(failed_retry(&initial, same_generation(), false)
                .await
                .contains("exceeded quota"));
            let mut changed = applied_progressing(if replace_uid { 2 } else { 3 }, &failure);
            if replace_uid {
                changed.uid = "replacement".into();
            }
            assert!(!failed_retry(&changed, same_generation(), false)
                .await
                .contains("exceeded quota"));
        }
    }

    #[tokio::test]
    async fn unchanged_retry_reports_failure_first_seen_between_attempts() {
        let history = Mutex::new(FailureHistory::default());
        let initial = applied_progressing(2, "[]");
        let inherited = applied_progressing(2, &failure_snapshot(Some("2026-01-01T00:00:02Z")));
        let begin = || FailureHistory::begin(&history, 42);
        assert!(!failed_retry(&initial, begin(), true)
            .await
            .contains("exceeded quota"));
        assert!(failed_retry(&inherited, begin(), false)
            .await
            .contains("exceeded quota"));
        assert!(failed_retry(&inherited, begin(), false)
            .await
            .contains("exceeded quota"));
        // A missing apply snapshot is not evidence that the condition was absent.
        let unknown = applied_progressing(2, "invalid");
        assert_eq!(unknown.create_failure, CreateFailureAtApply::Unknown);
        assert!(!failed_retry(&unknown, begin(), false)
            .await
            .contains("exceeded quota"));
        assert!(!failed_retry(&inherited, begin(), false)
            .await
            .contains("exceeded quota"));
        // Dropping a retry before its terminal timeout consumes its baseline.
        assert!(!failed_retry(&initial, begin(), true)
            .await
            .contains("exceeded quota"));
        drop(begin());
        assert!(!failed_retry(&inherited, begin(), false)
            .await
            .contains("exceeded quota"));
        assert!(!failed_retry(&initial, begin(), true)
            .await
            .contains("exceeded quota"));
        FailureHistory::invalidate(&history, 42);
        assert!(!failed_retry(&inherited, begin(), false)
            .await
            .contains("exceeded quota"));
        for changed in [
            applied_progressing(3, &failure_snapshot(Some("2026-01-01T00:00:02Z"))),
            AppliedDeployment {
                uid: "replacement".into(),
                ..applied_progressing(2, &failure_snapshot(Some("2026-01-01T00:00:02Z")))
            },
        ] {
            assert!(!failed_retry(&initial, begin(), true)
                .await
                .contains("exceeded quota"));
            assert!(!failed_retry(&changed, begin(), false)
                .await
                .contains("exceeded quota"));
        }
    }

    // Drive the real identity check and the same tracker/diagnostic/timeout
    // settlement path as wait_for_rollout_with_retry with explicit proof times.
    fn timed_failure_timeout(
        history: &Mutex<FailureHistory>,
        applied: &AppliedDeployment,
        current: &RolloutDeployment,
        start: Instant,
        end: Instant,
    ) -> Option<String> {
        let attempt = FailureHistory::begin_at(history, 42, start).unwrap();
        let mut tracker = attempt.tracker_at(applied, start);
        current.check_applied(applied).unwrap();
        let diagnostic = refresh_deployment_diagnostic(current, &mut tracker, &mut None);
        attempt.finish_at(applied, &tracker, end);
        diagnostic
    }

    fn proof_time(history: &Mutex<FailureHistory>) -> Option<Instant> {
        history
            .lock()
            .unwrap()
            .slots
            .get(&42)?
            .proof
            .as_ref()
            .map(|proof| proof.proved_at)
    }

    #[test]
    fn independently_verified_absence_outlives_the_previous_proof() {
        let history = Mutex::new(FailureHistory::default());
        let t0 = Instant::now();
        let at = |seconds| t0 + Duration::from_secs(seconds);
        let applied = applied_progressing(2, "[]");
        let mut current = first_create_failure(2, Some(2));
        current.status.conditions.clear();
        assert!(timed_failure_timeout(&history, &applied, &current, t0, t0).is_none());
        assert_eq!(proof_time(&history), Some(t0));
        assert!(timed_failure_timeout(&history, &applied, &current, at(500), at(620)).is_none());
        assert_eq!(proof_time(&history), Some(at(620)));

        let failure = applied_progressing(2, &failure_snapshot(Some("2026-01-01T00:00:02Z")));
        let current = first_create_failure(2, Some(2));
        assert!(
            timed_failure_timeout(&history, &failure, &current, at(621), at(621))
                .is_some_and(|detail| detail.contains("exceeded quota"))
        );
    }

    #[test]
    fn a_changed_failure_timestamp_is_attributed_between_unchanged_attempts() {
        let history = Mutex::new(FailureHistory::default());
        let t0 = Instant::now();
        let at = |seconds| t0 + Duration::from_secs(seconds);
        let initial = applied_progressing(2, "[]");
        let mut current = first_create_failure(2, Some(2));
        assert!(timed_failure_timeout(&history, &initial, &current, t0, t0).is_some());
        // The same Deployment is still observed, but its condition changed
        // since the independently attributed prior failure.
        current.status.conditions[0].last_update_time = Some("2026-01-01T00:00:03Z".into());
        let changed = applied_progressing(2, &failure_snapshot(Some("2026-01-01T00:00:03Z")));
        assert!(
            timed_failure_timeout(&history, &changed, &current, at(500), at(620))
                .is_some_and(|detail| detail.contains("exceeded quota"))
        );
        assert_eq!(proof_time(&history), Some(at(620)));
    }

    #[test]
    fn prior_failure_proof_requires_fresh_matching_identity_and_does_not_refresh_on_replay() {
        let t0 = Instant::now();
        let at = |seconds| t0 + Duration::from_secs(seconds);
        let initial = applied_progressing(2, "[]");
        let timestamp = "2026-01-01T00:00:02Z";
        let failure = failure_snapshot(Some(timestamp));
        let unknown_timestamp = failure_snapshot(None);
        for (age, generation, uid, condition, reports) in [
            (599, 2, "deployment-uid", failure.as_str(), true),
            (600, 2, "deployment-uid", failure.as_str(), false),
            (601, 2, "deployment-uid", failure.as_str(), false),
            (599, 3, "deployment-uid", failure.as_str(), false),
            (599, 2, "replacement", failure.as_str(), false),
            (599, 2, "deployment-uid", "invalid", false),
            (599, 2, "deployment-uid", unknown_timestamp.as_str(), false),
        ] {
            let history = Mutex::new(FailureHistory::default());
            assert!(timed_failure_timeout(
                &history,
                &initial,
                &first_create_failure(2, Some(2)),
                t0,
                t0
            )
            .is_some());
            let mut applied = applied_progressing(generation, condition);
            applied.uid = uid.into();
            let mut current = first_create_failure(generation, Some(generation));
            current.metadata.uid = uid.into();
            assert_eq!(
                timed_failure_timeout(&history, &applied, &current, at(age), at(age)).is_some(),
                reports
            );
            // Identical positive evidence never extends its expiry. Unqualified
            // observations must leave no proof for a later retry.
            assert_eq!(proof_time(&history), reports.then_some(t0));
        }

        let history = Mutex::new(FailureHistory::default());
        let applied = applied_progressing(2, &failure);
        let current = first_create_failure(2, Some(2));
        assert!(timed_failure_timeout(&history, &initial, &current, t0, t0).is_some());
        assert!(timed_failure_timeout(&history, &applied, &current, at(599), at(600)).is_some());
        assert_eq!(proof_time(&history), None);

        assert!(timed_failure_timeout(&history, &initial, &current, at(601), at(601)).is_some());
        drop(FailureHistory::begin_at(&history, 42, at(602)));
        assert!(timed_failure_timeout(&history, &applied, &current, at(603), at(603)).is_none());
    }

    #[tokio::test]
    async fn observed_rollout_prioritizes_attributed_creation_failure_in_either_order() {
        use std::future::ready;
        let inherited = failure_snapshot(Some("2026-01-01T00:00:02Z"));
        for (at_apply, expected, rejected) in [
            (
                "[]",
                "ReplicaSetCreateError: exceeded quota",
                "FailedCreate: pod quota",
            ),
            (
                inherited.as_str(),
                "FailedCreate: pod quota",
                "ReplicaSetCreateError",
            ),
        ] {
            let applied = applied_progressing(2, at_apply);
            for reverse in [false, true] {
                let error = wait_for_rollout(
                    &spec(),
                    "service",
                    &applied,
                    (Duration::from_millis(30), Duration::from_secs(1)),
                    || {
                        let mut current = first_create_failure(2, Some(2));
                        current.status.conditions.push(KubernetesCondition {
                            kind: "ReplicaFailure".into(),
                            status: "True".into(),
                            reason: Some("FailedCreate".into()),
                            message: Some("pod quota".into()),
                            last_update_time: None,
                        });
                        if reverse {
                            current.status.conditions.reverse();
                        }
                        ready(Ok(current))
                    },
                    || ready(Ok(PodList { items: Vec::new() })),
                    || -> std::future::Ready<Probe> { panic!("HTTP must not be probed") },
                )
                .await
                .unwrap_err();
                let detail = error.to_string();
                assert!(detail.contains(expected), "{detail}");
                assert!(!detail.contains(rejected), "{detail}");
            }
        }
    }

    #[tokio::test]
    async fn cancelled_and_superseded_attempts_cannot_reinsert_failure_proof() {
        let history = Mutex::new(FailureHistory::default());
        let user = 42;
        let initial = applied_progressing(2, "[]");
        let inherited = applied_progressing(2, &failure_snapshot(Some("2026-01-01T00:00:02Z")));
        let begin = || FailureHistory::begin(&history, user);
        assert!(failed_retry(&initial, begin(), false)
            .await
            .contains("exceeded quota"));
        // A seeded attempt really enters the polling loop, then its caller
        // cancels while pods is pending, before the rollout's own timeout.
        let pod_reads = std::cell::Cell::new(0);
        let cancelled = tokio::time::timeout(
            Duration::from_millis(30),
            wait_for_rollout_with_retry(
                &spec(),
                "service",
                (&inherited, begin()),
                (Duration::from_secs(1), Duration::ZERO),
                || std::future::ready(Ok(first_create_failure(2, Some(1)))),
                || {
                    pod_reads.set(pod_reads.get() + 1);
                    std::future::pending::<Result<PodList, OrchestratorError>>()
                },
                || -> std::future::Ready<Probe> { panic!("HTTP must not be probed") },
            ),
        )
        .await;
        assert!(cancelled.is_err());
        assert_eq!(pod_reads.get(), 1);
        assert!(!failed_retry(&inherited, begin(), false)
            .await
            .contains("exceeded quota"));
        let older = begin();
        let newer = begin();
        assert!(failed_retry(&initial, older, false)
            .await
            .contains("exceeded quota"));
        drop(newer);
        assert!(!failed_retry(&inherited, begin(), false)
            .await
            .contains("exceeded quota"));
        assert!(failed_retry(&initial, begin(), false)
            .await
            .contains("exceeded quota"));
        FailureHistory::invalidate(&history, user);
        assert!(!failed_retry(&inherited, begin(), false)
            .await
            .contains("exceeded quota"));
    }

    #[tokio::test]
    async fn deployment_diagnostic_survives_a_slow_pod_read() {
        use std::future::{pending, ready};
        let applied = applied_progressing(2, "[]");
        let error = wait_for_rollout(
            &spec(),
            "service",
            &applied,
            (Duration::from_millis(30), Duration::from_secs(1)),
            || ready(Ok(first_create_failure(2, Some(1)))),
            pending::<Result<PodList, OrchestratorError>>,
            || -> std::future::Ready<Probe> { panic!("HTTP must not be probed") },
        )
        .await
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("ReplicaSetCreateError: exceeded quota"));
    }

    #[tokio::test]
    async fn cleared_or_ambiguous_deployment_diagnostic_does_not_survive_slow_pods() {
        use std::{
            cell::Cell,
            collections::VecDeque,
            future::{pending, ready},
        };
        let applied = applied_progressing(2, "[]");
        for ambiguous in [false, true] {
            let mut cleared = rollout(1, 0, 0, 0);
            if ambiguous {
                for _ in 0..2 {
                    cleared.status.conditions.push(KubernetesCondition {
                        kind: "Progressing".into(),
                        status: "False".into(),
                        reason: Some("ReplicaSetCreateError".into()),
                        message: Some("exceeded quota".into()),
                        last_update_time: None,
                    });
                }
            }
            let mut deployments = VecDeque::from([first_create_failure(2, Some(1)), cleared]);
            let reads = Cell::new(0);
            let error = wait_for_rollout(
                &spec(),
                "service",
                &applied,
                (Duration::from_millis(100), Duration::ZERO),
                || ready(Ok(deployments.pop_front().unwrap())),
                || {
                    let read = reads.get() + 1;
                    reads.set(read);
                    async move {
                        if read == 1 {
                            Ok(PodList { items: Vec::new() })
                        } else {
                            pending::<Result<PodList, OrchestratorError>>().await
                        }
                    }
                },
                || -> std::future::Ready<Probe> { panic!("HTTP must not be probed") },
            )
            .await
            .unwrap_err();
            assert_eq!(reads.get(), 2);
            assert!(deployments.is_empty());
            assert!(!error.to_string().contains("exceeded quota"));
        }
    }

    fn ready_pod_with_terminating_predecessor() -> PodList {
        serde_json::from_value(json!({"items":[
            {"metadata":{"deletionTimestamp":"2026-01-01T00:00:00Z"},
             "status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}]}},
            {"status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}]}}
        ]}))
        .unwrap()
    }

    #[tokio::test]
    async fn active_replacement_is_probed_only_after_observed_rollout() {
        use std::{cell::Cell, collections::VecDeque, future::ready};
        let mut deployments = VecDeque::from([
            rollout(1, 1, 1, 1),
            rollout(2, 1, 2, 1),
            rollout(2, 1, 1, 1),
            rollout(2, 1, 1, 1),
        ]);
        let reads = Cell::new(0);
        let probes = Cell::new(0);
        wait_for_rollout(
            &spec(),
            "service",
            &applied(),
            (Duration::from_secs(1), Duration::ZERO),
            || {
                reads.set(reads.get() + 1);
                ready(Ok(deployments.pop_front().unwrap()))
            },
            || ready(Ok(ready_pod_with_terminating_predecessor())),
            || {
                assert_eq!(reads.get(), 3);
                probes.set(probes.get() + 1);
                ready(Probe::Ready)
            },
        )
        .await
        .unwrap();
        assert_eq!(probes.get(), 1);
        assert!(deployments.is_empty());
    }

    #[tokio::test]
    async fn outgoing_ready_pod_is_never_probed_during_recreate() {
        use std::{cell::Cell, collections::VecDeque, future::ready};
        let mut deployments = VecDeque::from([
            rollout(1, 1, 1, 1), // old pod still answers
            rollout(2, 0, 1, 1), // controller saw new generation, old pod remains
            rollout(2, 1, 1, 0), // new pod is not yet ready
            rollout(2, 1, 1, 1), // new pod ready
            rollout(2, 1, 1, 1), // confirm after HTTP
        ]);
        let reads = Cell::new(0);
        let probes = Cell::new(0);
        wait_for_rollout(
            &spec(),
            "service",
            &applied(),
            (Duration::from_secs(1), Duration::ZERO),
            || {
                reads.set(reads.get() + 1);
                ready(Ok(deployments.pop_front().unwrap()))
            },
            || ready(Ok(ready_pods())),
            || {
                assert_eq!(reads.get(), 4, "outgoing or unready pod was probed");
                probes.set(probes.get() + 1);
                ready(Probe::Ready)
            },
        )
        .await
        .unwrap();
        assert_eq!(probes.get(), 1);
        assert!(deployments.is_empty());
    }

    #[tokio::test]
    async fn unchanged_ready_deployment_is_probed_without_waiting_for_a_roll() {
        use std::{cell::Cell, future::ready};
        let probes = Cell::new(0);
        wait_for_rollout(
            &spec(),
            "service",
            &applied(),
            (Duration::from_secs(1), Duration::ZERO),
            || ready(Ok(rollout(2, 1, 1, 1))),
            || ready(Ok(ready_pods())),
            || {
                probes.set(probes.get() + 1);
                ready(Probe::Ready)
            },
        )
        .await
        .unwrap();
        assert_eq!(probes.get(), 1);
    }

    #[tokio::test]
    async fn pending_init_with_empty_waiting_status_continues_to_readiness() {
        use std::{cell::Cell, collections::VecDeque, future::ready};
        let spec = spec();
        let pending = json!({"items":[{"status":{"phase":"Pending",
            "initContainerStatuses":[{"name":"init-home","image":spec.image,
                "state":{"waiting":{}}}]}}]});
        let mut deployments = VecDeque::from([
            rollout(2, 1, 1, 0),
            rollout(2, 1, 1, 1),
            rollout(2, 1, 1, 1),
        ]);
        let reads = Cell::new(0);
        let probes = Cell::new(0);
        wait_for_rollout(
            &spec,
            "service",
            &applied(),
            (Duration::from_secs(1), Duration::ZERO),
            || ready(Ok(deployments.pop_front().unwrap())),
            || {
                reads.set(reads.get() + 1);
                ready(if reads.get() == 1 {
                    serde_json::from_value(pending.clone()).map_err(|e| {
                        OrchestratorError::Runtime(format!("unparseable pod list: {e}"))
                    })
                } else {
                    Ok(ready_pods())
                })
            },
            || {
                assert_eq!(reads.get(), 2, "pending init container must not be probed");
                probes.set(probes.get() + 1);
                ready(Probe::Ready)
            },
        )
        .await
        .unwrap();
        assert_eq!(probes.get(), 1);
        assert!(deployments.is_empty());
    }

    fn image_pull_pods(
        status_key: &str,
        name: Option<&str>,
        image: Option<&str>,
        reason: &str,
    ) -> PodList {
        let mut container = json!({"state":{"waiting":{"reason":reason}}});
        if let Some(name) = name {
            container["name"] = json!(name);
        }
        if let Some(image) = image {
            container["image"] = json!(image);
        }
        let mut status = json!({"phase":"Pending"});
        status[status_key] = json!([container]);
        serde_json::from_value(json!({"items":[{"status":status}]})).unwrap()
    }

    #[tokio::test]
    async fn injected_container_image_failures_do_not_blame_workspace_image() {
        use std::future::ready;
        let spec = spec();
        for (status_key, name, image, reason) in [
            (
                "initContainerStatuses",
                "istio-init",
                "docker.io/istio/proxyv2:1.24.2",
                "ErrImagePull",
            ),
            (
                "containerStatuses",
                "istio-proxy",
                "docker.io/istio/proxyv2:1.24.2",
                "ImagePullBackOff",
            ),
        ] {
            let error = wait_for_rollout(
                &spec,
                "service",
                &applied(),
                (Duration::from_secs(1), Duration::ZERO),
                || ready(Ok(rollout(2, 1, 1, 0))),
                || {
                    ready(Ok(image_pull_pods(
                        status_key,
                        Some(name),
                        Some(image),
                        reason,
                    )))
                },
                || -> std::future::Ready<Probe> { panic!("HTTP must not be probed") },
            )
            .await
            .unwrap_err();
            assert!(matches!(&error, OrchestratorError::Runtime(_)));
            let detail = error.to_string();
            assert!(detail.contains(name));
            assert!(detail.contains(image));
            assert!(detail.contains(reason));
            assert!(!detail.contains(&spec.image));
            assert!(!detail.contains("workspace settings"));
        }
    }

    #[tokio::test]
    async fn workspace_container_image_failures_keep_guidance_and_use_actual_image() {
        use std::future::ready;
        let spec = spec();
        let actual_image = "registry.example.com/aoe:admission-rewritten";
        for (status_key, name) in [
            ("initContainerStatuses", "init-home"),
            ("containerStatuses", "aoe"),
        ] {
            let error = wait_for_rollout(
                &spec,
                "service",
                &applied(),
                (Duration::from_secs(1), Duration::ZERO),
                || ready(Ok(rollout(2, 1, 1, 0))),
                || {
                    ready(Ok(image_pull_pods(
                        status_key,
                        Some(name),
                        Some(actual_image),
                        "InvalidImageName",
                    )))
                },
                || -> std::future::Ready<Probe> { panic!("HTTP must not be probed") },
            )
            .await
            .unwrap_err();
            assert!(matches!(&error, OrchestratorError::ArtifactMissing(_)));
            let detail = error.to_string();
            assert!(detail.contains(name));
            assert!(detail.contains(actual_image));
            assert!(detail.contains("InvalidImageName"));
            assert!(detail.contains("workspace settings"));
            assert!(!detail.contains(&spec.image));
        }
    }

    #[tokio::test]
    async fn missing_container_identity_does_not_claim_workspace_image_failed() {
        use std::future::ready;
        let spec = spec();
        let error = wait_for_rollout(
            &spec,
            "service",
            &applied(),
            (Duration::from_secs(1), Duration::ZERO),
            || ready(Ok(rollout(2, 1, 1, 0))),
            || {
                ready(Ok(image_pull_pods(
                    "initContainerStatuses",
                    None,
                    None,
                    "ErrImagePull",
                )))
            },
            || -> std::future::Ready<Probe> { panic!("HTTP must not be probed") },
        )
        .await
        .unwrap_err();
        assert!(matches!(&error, OrchestratorError::Runtime(_)));
        assert!(error.to_string().contains("ErrImagePull"));
        assert!(!error.to_string().contains(&spec.image));
    }

    #[tokio::test]
    async fn applied_pod_init_image_failure_is_reported_without_probing_old_service() {
        use std::future::ready;
        let error = wait_for_rollout(
            &spec(),
            "service",
            &applied(),
            (Duration::from_secs(1), Duration::ZERO),
            || ready(Ok(rollout(2, 1, 1, 0))),
            || {
                ready(Ok(serde_json::from_value(
                    json!({"items":[{"status":{"phase":"Pending",
                "initContainerStatuses":[{"name":"init-home","image":"registry.example.com/aoe:v1.0.0","state":{"waiting":{"reason":"ErrImagePull"}}}]}}]}),
                )
                .unwrap()))
            },
            || -> std::future::Ready<Probe> {
                panic!("HTTP must not be probed for an unready pod")
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(&error, OrchestratorError::ArtifactMissing(_)));
        assert!(error.to_string().contains("ErrImagePull"));
    }

    #[tokio::test]
    async fn failed_replacement_never_probes_service_and_timeout_keeps_diagnosis() {
        use std::future::ready;
        let error = wait_for_rollout(
            &spec(),
            "service",
            &applied(),
            (Duration::from_millis(30), Duration::from_secs(1)),
            || {
                let mut deployment = rollout(2, 0, 0, 0);
                deployment.status.conditions.push(KubernetesCondition {
                    kind: "ReplicaFailure".into(),
                    status: "True".into(),
                    reason: Some("FailedCreate".into()),
                    message: Some("exceeded quota".into()),
                    last_update_time: None,
                });
                ready(Ok(deployment))
            },
            || ready(Ok(PodList { items: Vec::new() })),
            || -> std::future::Ready<Probe> {
                panic!("HTTP must not be probed for a failed replacement")
            },
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("FailedCreate: exceeded quota"));
    }

    #[tokio::test]
    async fn concurrent_replacement_during_http_cannot_report_success() {
        use std::{collections::VecDeque, future::ready};
        let mut changed = rollout(3, 1, 1, 1);
        changed.metadata.generation = 3;
        let mut deployments = VecDeque::from([rollout(2, 1, 1, 1), changed]);
        let error = wait_for_rollout(
            &spec(),
            "service",
            &applied(),
            (Duration::from_secs(1), Duration::ZERO),
            || ready(Ok(deployments.pop_front().unwrap())),
            || ready(Ok(ready_pod_with_terminating_predecessor())),
            || ready(Probe::Ready),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("replaced or changed"));
    }

    #[tokio::test]
    async fn concurrent_replacement_during_image_diagnosis_is_not_attributed_to_old_image() {
        use std::{collections::VecDeque, future::ready};
        let mut changed = rollout(2, 1, 1, 0);
        changed.metadata.uid = "other-uid".into();
        let mut deployments = VecDeque::from([rollout(2, 1, 1, 0), changed]);
        let error = wait_for_rollout(
            &spec(),
            "service",
            &applied(),
            (Duration::from_secs(1), Duration::ZERO),
            || ready(Ok(deployments.pop_front().unwrap())),
            || {
                ready(Ok(serde_json::from_value(
                    json!({"items":[{"status":{"phase":"Pending",
                    "containerStatuses":[{"name":"aoe","image":"registry.example.com/aoe:v1.0.0","state":{"waiting":{"reason":"ImagePullBackOff"}}}]}}]}),
                )
                .unwrap()))
            },
            || -> std::future::Ready<Probe> { panic!("HTTP must not be probed") },
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("replaced or changed"));
        assert!(!matches!(error, OrchestratorError::ArtifactMissing(_)));
    }

    #[tokio::test]
    async fn concurrent_replacement_during_http_refusal_is_not_attributed_to_old_deployment() {
        use std::{collections::VecDeque, future::ready};
        let mut changed = rollout(3, 1, 1, 1);
        changed.metadata.generation = 3;
        let mut deployments = VecDeque::from([rollout(2, 1, 1, 1), changed]);
        let error = wait_for_rollout(
            &spec(),
            "service",
            &applied(),
            (Duration::from_secs(1), Duration::ZERO),
            || ready(Ok(deployments.pop_front().unwrap())),
            || ready(Ok(ready_pods())),
            || ready(Probe::Refused("403 access_policy_denied".into())),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("replaced or changed"));
    }

    #[tokio::test]
    async fn current_ready_pod_http_refusal_retains_the_existing_diagnostic() {
        use std::future::ready;
        let error = wait_for_rollout(
            &spec(),
            "service",
            &applied(),
            (Duration::from_secs(1), Duration::ZERO),
            || ready(Ok(rollout(2, 1, 1, 1))),
            || ready(Ok(ready_pods())),
            || ready(Probe::Refused("403 access_policy_denied".into())),
        )
        .await
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("refused the readiness probe: 403 access_policy_denied"));
    }

    #[tokio::test]
    async fn old_pod_image_error_is_not_attributed_to_the_applied_generation() {
        use std::{cell::Cell, collections::VecDeque, future::ready};
        let mut deployments = VecDeque::from([
            rollout(1, 1, 1, 1),
            rollout(2, 1, 1, 1),
            rollout(2, 1, 1, 1),
        ]);
        let reads = Cell::new(0);
        let probes = Cell::new(0);
        wait_for_rollout(&spec(), "service", &applied(), (Duration::from_secs(1), Duration::ZERO),
            || ready(Ok(deployments.pop_front().unwrap())),
            || {
                let read = reads.get() + 1;
                reads.set(read);
                let pod = if read == 1 {
                    serde_json::from_value(json!({"items":[{"status":{"phase":"Pending",
                        "containerStatuses":[{"name":"aoe","image":"registry.example.com/aoe:v1.0.0","state":{"waiting":{"reason":"ImagePullBackOff"}}}]}}]})).unwrap()
                } else {
                    ready_pods()
                };
                ready(Ok(pod))
            },
            || { probes.set(probes.get() + 1); ready(Probe::Ready) }).await.unwrap();
        assert_eq!(reads.get(), 2);
        assert_eq!(probes.get(), 1);
    }

    #[tokio::test]
    async fn pod_diagnostic_is_kept_until_refreshed_or_ineligible() {
        use std::{cell::Cell, future::pending, future::ready};
        // A pending read preserves eligible evidence. A newer Deployment
        // making the pod ineligible, or a completed pod read with no
        // eligible pod, clears it even if the following read times out.
        for (eligible, ready_replica, refreshed, keep) in [
            (true, false, false, true),
            (false, false, false, false),
            (true, true, false, false),
            (true, false, true, false),
        ] {
            let reads = Cell::new(0);
            let deployment_reads = Cell::new(0);
            let error = wait_for_rollout(
                &spec(),
                "service",
                &applied(),
                (Duration::from_millis(100), Duration::ZERO),
                || {
                    let read = deployment_reads.get() + 1;
                    deployment_reads.set(read);
                    ready(Ok(if read == 1 {
                        rollout(2, 1, 1, 0)
                    } else if eligible {
                        rollout(2, 1, 1, if ready_replica { 1 } else { 0 })
                    } else {
                        rollout(2, 0, 1, 0)
                    }))
                },
                || {
                    let read = reads.get() + 1;
                    reads.set(read);
                    async move {
                        if read == 1 {
                            Ok(serde_json::from_value(json!({"items":[{"status":{
                                "phase":"Pending",
                                "conditions":[{"type":"PodScheduled","status":"False",
                                    "reason":"Unschedulable","message":"Insufficient memory"}]
                            }}]}))
                            .unwrap())
                        } else if read == 2 && refreshed {
                            Ok(PodList { items: Vec::new() })
                        } else {
                            pending::<Result<PodList, OrchestratorError>>().await
                        }
                    }
                },
                || -> std::future::Ready<Probe> { panic!("HTTP must not be probed") },
            )
            .await
            .unwrap_err();
            assert_eq!(reads.get(), if refreshed { 3 } else { 2 });
            assert_eq!(
                error
                    .to_string()
                    .contains("Unschedulable: Insufficient memory"),
                keep
            );
        }
    }

    #[tokio::test]
    async fn current_unschedulable_pod_waits_with_a_useful_timeout_diagnostic() {
        use std::future::ready;
        let error = wait_for_rollout(
            &spec(),
            "service",
            &applied(),
            (Duration::from_millis(30), Duration::from_secs(1)),
            || ready(Ok(rollout(2, 1, 1, 0))),
            || {
                ready(Ok(serde_json::from_value(
                    json!({"items":[{"status":{"phase":"Pending",
                "conditions":[{"type":"PodScheduled","status":"False","reason":"Unschedulable",
                    "message":"Insufficient memory"}]}}]}),
                )
                .unwrap()))
            },
            || -> std::future::Ready<Probe> {
                panic!("HTTP must not be probed for an unscheduled pod")
            },
        )
        .await
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("Unschedulable: Insufficient memory"));
    }
}
