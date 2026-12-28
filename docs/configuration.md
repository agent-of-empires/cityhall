# Configuration

CityHall is configured entirely through environment variables, so it fits a
Docker, Compose, or Kubernetes deployment without a config file.

| Variable        | Default                          | Purpose                                             |
| --------------- | -------------------------------- | --------------------------------------------------- |
| `DATABASE_URL`  | `sqlite://cityhall.db?mode=rwc`  | Database connection string (SQLite/Postgres/MySQL). |
| `BIND_ADDR`     | `127.0.0.1:3000`                 | Address the server listens on.                      |
| `STATIC_DIR`    | `web/dist`                       | Directory of the built frontend to serve.           |
| `CITYHALL_LOG`  | _(unset)_                        | Single log level for the app and its dependencies.  |
| `RUST_LOG`      | _(unset)_                        | Per-target log filter (overrides the default).      |
| `CITYHALL_SECRET_KEY` | _(unset)_                  | Base64 32-byte key; encrypts stored secrets at rest. |
| `CITYHALL_SECRET_KEY_PREVIOUS` | _(unset)_       | Comma-separated former keys, used to decrypt only (see [Rotating the key](#rotating-the-key)). |
| `CITYHALL_BASE_URL` | _(request host)_             | Public base URL used to build links in emails (e.g. password reset). Also the only `Origin` accepted on non-GET `/api` requests (403 otherwise); a request without `Origin` passes only when `Sec-Fetch-Site` is absent, `same-origin` or `none`. |
| `CITYHALL_COOKIE_DOMAIN` | _(empty: host-only)_      | `Domain` of the session cookie, e.g. `cityhall.example.com`, so it reaches the workspace proxy host. Keep the parent dedicated to CityHall. The cookie is `Secure` when `CITYHALL_BASE_URL` is https. |
| `SMTP_HOST`     | _(unset)_                        | SMTP host. Setting it makes SMTP env-managed (see below). |
| `SMTP_PORT`     | _(per encryption)_               | SMTP port; defaults to 25/587/465 for none/starttls/tls. |
| `SMTP_ENCRYPTION` | `starttls`                     | `none`, `starttls`, or `tls`.                       |
| `SMTP_USERNAME` | _(unset)_                        | SMTP auth username (optional).                      |
| `SMTP_PASSWORD` | _(unset)_                        | SMTP auth password (optional).                      |
| `SMTP_FROM_ADDRESS` | _(username)_                 | From address for outgoing mail.                     |
| `SMTP_FROM_NAME` | _(unset)_                       | Display name for the from address (optional).       |
| `AUTH_PASSWORD_LOGIN` | `true`                    | Set to `false` to hide and reject username/password login for [SSO-only deployments](#sso-only-deployments). |
| `CITYHALL_OPEN_ACCESS` | `true`                | Set to `false` to restrict OIDC sign-in and existing OIDC sessions to local administrators ([admin-only OIDC mode](#administrator-only-oidc-mode)). Leave unset or `true` across an upgrade to keep member access and first-login provisioning. |
| `OIDC_ISSUER`   | _(unset)_                        | OIDC issuer URL. Setting it makes SSO env-managed (see below). |
| `OIDC_CLIENT_ID` | _(unset)_                      | OIDC client id (required when `OIDC_ISSUER` is set). |
| `OIDC_CLIENT_SECRET` | _(unset)_                  | OIDC client secret (omit for public clients).       |
| `OIDC_SCOPES`   | `openid email profile`           | Space-separated scopes to request.                  |
| `OIDC_ALLOWED_DOMAINS` | _(any)_                   | Comma-separated email domains allowed to auto-provision. |
| `CITYHALL_OIDC_ADMIN_ROLE` | _(disabled)_         | Role required from the ID token `roles` claim in admin-only mode. Set to `admin` for Odin (the 0DIN chart does this); override for another provider's admin role. Unset or empty disables the claim check and relies on the local City Hall admin role. |
| `WORKSPACE_PROXY_BIND_ADDR` | `127.0.0.1:3001`     | Workspace proxy listener (see [Workspaces](workspaces.md)). |
| `WORKSPACE_PROXY_PUBLIC_ORIGIN` | _(derived)_      | Public origin of the workspace proxy behind a reverse proxy. |
| `WORKSPACE_BACKEND` | `docker`                     | Workspace backend: `docker`, `kubernetes`, or `process`. |
| `CONTAINER_CLI` | `docker`                         | Container CLI used by the docker backend (e.g. `podman`). |
| `WORKSPACE_DOCKER_NETWORK` | _(unset)_             | Docker network workspaces join (no published ports); for CityHall-in-compose. |
| `WORKSPACE_BUNDLE_ORIGIN` | _(unset)_              | Origin a *workspace* uses to reach CityHall, for fetching its config bundle (see [Workspaces](workspaces.md#workspace-configuration)). Unset means workspaces start unconfigured. |
| `WORKSPACE_TELEMETRY_POLICY` | _(the stored setting)_ | Pins aoe telemetry for every workspace: `user_choice`, `force_on`, or `force_off` (see [Workspaces](workspaces.md#telemetry)). Any other value fails startup. |
| `WORKSPACE_ENV_FILE` | _(unset)_ | `KEY=VALUE` file whose entries are added to every workspace's environment, overriding an agent credential of the same name. Lets an operator supply a gateway pair (e.g. `OPENAI_BASE_URL` beside `OPENAI_API_KEY`) that the credential catalog cannot express. Read at each reconcile; a changed file recreates workspaces through the existing env fingerprint. An unreadable configured file blocks reconciliation rather than removing a running workspace's environment. |
| `WORKSPACE_K8S_NAMESPACE` | _(pod namespace)_      | Namespace workspace objects are created in. |
| `WORKSPACE_K8S_VOLUME_SIZE` | `20Gi`               | PVC size per workspace; it holds the whole `$HOME`. Raising it grows existing PVCs if the StorageClass has `allowVolumeExpansion` (see [Workspaces](workspaces.md#the-home-volume)). |
| `WORKSPACE_K8S_STORAGE_CLASS` | _(cluster default)_ | Storage class for workspace PVCs. |
| `WORKSPACE_K8S_CPU_REQUEST` | _(unset)_ | CPU request applied to every workspace container (workspace and init), e.g. `250m`. Set independently when the namespace's ResourceQuota tracks CPU requests and no LimitRange default supplies one. |
| `WORKSPACE_K8S_CPU_LIMIT` | _(unset)_ | CPU limit applied to every workspace container (workspace and init), e.g. `1`. Set independently when the namespace's ResourceQuota tracks CPU limits and no LimitRange default supplies one. |
| `WORKSPACE_K8S_MEMORY_REQUEST` | _(unset)_ | Memory request applied to every workspace container (workspace and init), e.g. `512Mi`. Set independently when the namespace's ResourceQuota tracks memory requests and no LimitRange default supplies one. |
| `WORKSPACE_K8S_MEMORY_LIMIT` | _(unset)_ | Memory limit applied to every workspace container (workspace and init), e.g. `2Gi`. Set independently when the namespace's ResourceQuota tracks memory limits and no LimitRange default supplies one. |
| `WORKSPACE_PROCESS_DIR` | `/var/lib/cityhall/workspaces` | Data root of the process backend (per-user HOMEs, version binaries). |
| `GITHUB_TOKEN`  | _(unset)_                        | Authenticates aoe release discovery (higher GitHub rate limit). |
| `CITYHALL_BRAND_NAME` | `CityHall`                | Product name shown in the title, sidebar, auth cards, and setup wizard. |
| `CITYHALL_BRAND_LOGO_URL` | `/logo.svg`             | Logo path (starting with `/`) or http(s) URL.       |
| `CITYHALL_BRAND_ACCENT` | `#d08609`                 | Primary accent color (`#rgb` or `#rrggbb`).         |
| `CITYHALL_BRAND_ACCENT_HOVER` | `#f59e0b` (stock) or derived | Optional accent hover color; stock amber when no primary accent is set, otherwise derived from the custom primary accent when unset. |
| `CITYHALL_BRAND_ACCENT_BRIGHT` | `#f7b13c` (stock) or derived | Optional bright accent/link color; stock amber when no primary accent is set, otherwise derived from the custom primary accent when unset. |
| `CITYHALL_BRAND_FONT_FAMILY` | `Geist Sans`             | Body/UI CSS font family name.                       |
| `CITYHALL_BRAND_FONT_URL` | _(unset)_                  | Optional web font URL (site path or http(s)) to load for the body font family. |
| `CITYHALL_BRAND_HEADING_FONT_FAMILY` | _(body font)_     | Optional heading CSS font family name (defaults to the body font). |
| `CITYHALL_BRAND_HEADING_FONT_URL` | _(unset)_          | Optional web font URL to load for the heading font family. |
| `CITYHALL_BRAND_SUPPORT_URL` | _(unset)_           | Optional http(s) support link shown in the footer.  |
| `CITYHALL_BRAND_SHOW_ATTRIBUTION` | `true`        | Set to `false` to hide the default "Built with City Hall" footer link for a fully white-labeled deployment. |

Changing any of the four `WORKSPACE_K8S_*` resource values recreates running workspaces on their next request after a City Hall restart (the endpoint cache is empty, so `ensure_started` applies the new pod template under `Recreate`), stopping live agent sessions.

## Database

CityHall uses SeaORM and supports any of its relational backends. The backend is
chosen at runtime from the URL scheme; no rebuild is needed.

```sh
# SQLite (default) -- a file in the working directory, created on demand.
DATABASE_URL=sqlite://cityhall.db?mode=rwc

# Postgres
DATABASE_URL=postgres://user:pass@host:5432/cityhall

# MySQL
DATABASE_URL=mysql://user:pass@host:3306/cityhall
```

Migrations run automatically on startup and before every CLI command, so the
schema is always current. On an empty database, the initial `admin` user is
seeded (see [Quick start](quick-start.md)).

`mode=rwc` on the SQLite URL means "read-write, create if missing". In a
container, point it at a mounted volume, e.g.
`sqlite:///data/cityhall.db?mode=rwc`.

## Binding and static files

`BIND_ADDR` controls the listen address; use `0.0.0.0:3000` to accept
connections from outside the container. `STATIC_DIR` is where the server looks
for the built frontend (`index.html` plus assets); requests that do not match
`/api/*` fall back to `index.html` so client-side routes resolve on refresh.

## Branding and theme (white-labeling)

CityHall can be white-labeled per deployment without rebuilding the frontend.
The server exposes the effective configuration at `GET /api/branding` (public,
no authentication), and the web bundle applies the product name, logo, accent
palette, support link, and attribution at runtime.

Defaults reproduce the stock CityHall appearance. Set any of the
`CITYHALL_BRAND_*` variables from the [configuration table](#configuration) to
override them:

```sh
CITYHALL_BRAND_NAME="Odin"
CITYHALL_BRAND_LOGO_URL="https://cdn.example.com/odin.svg"
CITYHALL_BRAND_ACCENT="#0d9488"
CITYHALL_BRAND_FONT_FAMILY="Mozilla Text"
CITYHALL_BRAND_FONT_URL="https://static.example.com/MozillaText-Variable.woff2"
CITYHALL_BRAND_HEADING_FONT_FAMILY="Mozilla Headline"
CITYHALL_BRAND_HEADING_FONT_URL="https://static.example.com/MozillaHeadline-Variable.woff2"
CITYHALL_BRAND_SUPPORT_URL="https://support.example.com"
CITYHALL_BRAND_SHOW_ATTRIBUTION=false
```

Custom web fonts are registered with `@font-face` at runtime from the configured
URL. Font URLs may be site-local paths (served from `STATIC_DIR`) or http(s)
URLs; cross-origin font hosts must send CORS headers. A heading font URL is
ignored unless `CITYHALL_BRAND_HEADING_FONT_FAMILY` names a family distinct
from the body font; an identical body and heading URL is registered once. The
logo URL accepts a site-local path or an http(s) URL, and its aspect ratio is
preserved when wide wordmarks are used. Logo requests use anonymous
credentials (`crossOrigin="anonymous"`) so CityHall session cookies are never
sent to an external asset host; cross-origin logo hosts must send CORS headers.

The accent palette is `CITYHALL_BRAND_ACCENT` plus optional
`CITYHALL_BRAND_ACCENT_HOVER` and `CITYHALL_BRAND_ACCENT_BRIGHT`. Leaving the
primary accent unset keeps the hand-tuned stock shades (`#f59e0b` and
`#f7b13c`); setting a primary accent, even to the stock value `#d08609`,
derives the hover and bright shades from it when those overrides are unset. The
shipped theme is dark-only, so there is no separate light-theme accent. Invalid
colors or unsafe URLs are ignored with a startup warning in the server log and
fall back to their defaults. Branding is resolved once at startup.

The `Built with City Hall` link is shown by default; set
`CITYHALL_BRAND_SHOW_ATTRIBUTION=false` to remove it. A configured support link
still appears when attribution is hidden.

## Dashboard system metrics

The Dashboard's system card reports the machine as the CityHall process sees it.
When CityHall runs in a container that is usually the host's CPU and memory
rather than its own, so the card is labelled with what it is showing.

`SYSTEM_METRICS_SCOPE` overrides that label with `host` or `container`.
CityHall detects it from `/.dockerenv` and PID 1's cgroup, which covers docker,
compose, podman, containerd, and kubernetes; set it when the guess is wrong.

`SYSTEM_METRICS_DISK_PATH` names a filesystem to report, for example
`/var/lib/docker`. There is deliberately no default and the disk figure is
omitted when it is unset: under an overlay filesystem the obvious choice, `/`,
measures CityHall's own image layers rather than the storage workspaces use, so
a default would put a confidently wrong number on the page. The mount point
actually holding the path is shown beside it. Measuring a docker volume's
backing storage from inside a container requires mounting that host path into
CityHall.

## Logging

CityHall logs with [`tracing`](https://docs.rs/tracing). There are two ways to
control verbosity, in order of precedence:

1. **`CITYHALL_LOG` (or `--log-level`)** sets **one** level for the app and every
   dependency. Because it cascades, raising it also raises noisy sub-crates:

   ```sh
   CITYHALL_LOG=trace cargo run        # app AND sqlx queries at trace
   cargo run -- --log-level debug user list
   ```

   Accepts `error`, `warn`, `info`, `debug`, `trace`.

2. **`RUST_LOG`** gives full per-target control when you want the app verbose but
   a dependency quiet (standard [`EnvFilter`](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html)
   syntax):

   ```sh
   RUST_LOG=info,sqlx::query=debug cargo run
   ```

3. **Default** (neither set): `info,sqlx::query=warn`, which keeps SeaORM's
   per-query logging out of normal output.

## Email (SMTP)

CityHall can send email (for future flows such as password reset). SMTP is
configured in one of two ways, resolved at send time:

1. **Environment variables.** If `SMTP_HOST` is set, the whole SMTP
   configuration comes from the `SMTP_*` variables and the settings page is
   read-only. This is the recommended path for containerized deployments.
2. **Settings page.** If `SMTP_HOST` is unset, SMTP is configured in the web UI
   under **Settings**, and stored in the database.

Environment variables win as a block: it is env-managed or database-managed, not
a mix.

### Encryption

`SMTP_ENCRYPTION` (or the settings-page selector) chooses the transport
security, which also determines the default port:

- `none`: no transport security, port 25. Development only.
- `starttls`: upgrade a plaintext connection with STARTTLS, port 587.
- `tls`: implicit TLS from the first byte, port 465.

### Secret key

Five kinds of secret are stored in the database: the SMTP password, the OIDC
client secret, each user's git credential and git SSH key, and each user's agent
credentials.
All of them are encrypted with AES-256-GCM using `CITYHALL_SECRET_KEY`, a
base64-encoded 32-byte key. Generate one with:

```sh
openssl rand -base64 32
```

Without the key set, saving any of them is rejected. Values supplied through the
environment instead (`SMTP_PASSWORD`, `OIDC_CLIENT_SECRET`) are read straight
from it and do not need the key.

Each value written with the authenticated envelope is bound to the row that holds
it, so a value copied to another row, or to another user, no longer decrypts.
Without that binding, anyone who could write to the database could move one user's
encrypted provider key into another user's row and CityHall would hand it over.
Values written by a CityHall older than the envelope are not bound until
`cityhall secrets rotate` rewrites them; see
[Upgrading secrets stored by an older CityHall](#upgrading-secrets-stored-by-an-older-cityhall).

Check what the current key can read at any time:

```sh
cityhall secrets status
```

### Rotating the key

Changing `CITYHALL_SECRET_KEY` does not re-encrypt anything by itself, so on its
own it makes every stored secret unreadable. `CITYHALL_SECRET_KEY_PREVIOUS` holds
former keys, used only to decrypt, which is what makes a change survivable.

1. **Back up the new key first.** Once secrets are re-encrypted under it, losing
   it destroys values the old key could still have recovered.
2. Set `CITYHALL_SECRET_KEY` to the new key and `CITYHALL_SECRET_KEY_PREVIOUS` to
   the old one, then restart **every** replica. This matters: a process still
   running with the old key keeps writing secrets that the next step will not
   find.
3. Re-encrypt everything under the new key:

   ```sh
   cityhall secrets rotate
   ```

4. Confirm it finished:

   ```sh
   cityhall secrets status
   ```

   Continue only when `NEEDS-PREVIOUS` and `LEGACY` are both zero. A non-zero
   `NEEDS-PREVIOUS` means a writer was missed in step 2; fix that and rotate
   again.

5. Remove `CITYHALL_SECRET_KEY_PREVIOUS` and restart.

`CITYHALL_SECRET_KEY_PREVIOUS` accepts several keys separated by commas, so more
than one old key can be kept readable at once.

A secret nothing in the ring can read is reported as `UNREADABLE` and named by
`cityhall secrets rotate`. Its plaintext is gone, so the only fix is to enter it
again.

### Upgrading secrets stored by an older CityHall

Secrets written before CityHall bound values to their rows are still readable, so
upgrading changes nothing on its own. They are **not** protected against being
moved between rows until they are rewritten, which the same command does with no
key change:

```sh
cityhall secrets rotate
```

CityHall warns at startup while any remain, and `cityhall secrets status` counts
them under `LEGACY`. Saving a secret through the UI also rewrites it, so the count
falls on its own over time.

One caveat: rotating an old value that had **already** been copied into the wrong
row binds it to where it now sits. The old format records no owner, so nothing can
tell where it came from. Rotation protects ownership from that point on; it cannot
establish it retroactively.

### Reset links

Password-reset and invite emails contain a link back to CityHall. Its
base URL is `CITYHALL_BASE_URL` when set (e.g. `https://cityhall.example.com`),
otherwise it is derived from the incoming request (honoring `X-Forwarded-Proto`
behind a reverse proxy). Set `CITYHALL_BASE_URL` explicitly for deployments
behind a proxy so links point at the public address.

## Single sign-on (OIDC)

CityHall supports single sign-on with any OpenID Connect provider (Google,
Microsoft/Entra, Okta, Auth0, Keycloak, GitLab, Authentik, and so on) through
one generic configuration. The flow is authorization code with PKCE.

Like SMTP, OIDC is configured either through `OIDC_*` environment variables
(env-managed, settings page read-only) or through the settings page (stored in
the database). Setting `OIDC_ISSUER` switches it to env-managed. The client
secret set through the settings page is encrypted at rest with
`CITYHALL_SECRET_KEY` (see [Secret key](#secret-key)).

### SSO-only deployments

Set `AUTH_PASSWORD_LOGIN=false` and restart CityHall to require SSO. The login
page then shows only the SSO button, and `POST /api/auth/login` returns `403`
even for valid credentials. `GET /api/auth/providers` reports this as
`"password": false`. The default is `true`, so existing deployments keep their
current behavior.

There is deliberately no password exception for the seeded `admin` account.
For break-glass recovery, use the CLI with the same `DATABASE_URL` to set a new
local password, temporarily set `AUTH_PASSWORD_LOGIN=true`, and restart:

```sh
cityhall user passwd --username admin --password 'a-new-strong-password'
```

Re-enabling password login restores it for every local account, not only
`admin`. Disable it again after recovery. Changing this variable does not
revoke sessions that already exist.

For a session authenticated through SSO, a stored `must_change_password`
requirement is suspended while password login is disabled, so SSO is not
followed by an unusable forced password-change screen. The requirement is not
erased and applies again if password login is re-enabled before the password is
changed. Password-authenticated sessions still have to complete their forced
change, even when the account is linked to SSO. Sessions created before
authentication provenance was recorded are treated as password-authenticated;
SSO users can sign in again to establish a new SSO session.

Password change and reset/setup endpoints remain available, and existing tokens
remain valid. This lets operators prepare recovery credentials and avoids
breaking account-setup links, but setting a password does not bypass the login
restriction. The SSO-only login page omits the local registration and
forgot-password links. The self-signup setting itself is unchanged because it
also controls first-login SSO provisioning.

### Administrator-only OIDC mode

`CITYHALL_OPEN_ACCESS` defaults to `true`, so new and upgraded deployments keep
ordinary role-based OIDC access. To run an admin-only pilot, set
`CITYHALL_OPEN_ACCESS=false` before deploying that release; leave the variable
unset (or `true`) on an upgrade that should preserve member access.

While it is `false`:

- OIDC sign-in requires the local account's role to hold the `*` wildcard
  (`admin`, or a custom role that still has it), and existing non-admin OIDC
  sessions are refused with `403` on API and workspace proxy requests. Sessions
  are not deleted, so setting the flag back to `true` makes them usable again.
- First-login SSO provisioning is refused while the configured signup default
  role lacks the wildcard; no account is created. The role is rechecked inside
  the insert transaction, so a concurrent role edit cannot leave an ineligible
  account behind.
- Password login is unchanged. Set [`CITYHALL_OIDC_ADMIN_ROLE`](#configuration)
  as well to also require that role from the ID token's `roles` claim.

### Redirect URI

Register `{base_url}/api/auth/oidc/callback` with your provider, where
`base_url` is `CITYHALL_BASE_URL` (or the request host). The settings page
shows the exact URL to register.

### Provisioning

On SSO login CityHall links the identity to a local account by the OIDC `sub`
claim, or by matching email to an existing account. Creating a **new** account
on first login is gated by the [self-signup](#self-signup) toggle: when signup
is off, SSO only logs in accounts that already exist (or that an admin created
with a matching email); when on, first-time SSO login provisions the account
with the signup default role. `OIDC_ALLOWED_DOMAINS` (or the settings field)
further restricts which email domains may auto-provision; empty allows any. SSO
accounts have no usable password until they set one through the reset flow.

## Self-signup

Public registration is **off by default**. An admin enables it under
**Settings**, where they also set an optional email-domain allow-list and the
role new accounts receive (defaults to `member`). There are no environment
variables for signup; it is entirely a settings-page toggle. Because the
password path emails a verification link, **SMTP must be configured before
signup can be enabled** (enabling it otherwise returns `400`).

When enabled, `POST /api/auth/register` creates an unverified account and emails
a verification link. The account cannot log in until the link is opened
(`POST /api/auth/verify-email`). This toggle is also the master switch for new
external accounts in general: it governs whether first-time SSO login may create
an account (see [Single sign-on](#single-sign-on-oidc)). Accounts created by an
admin or already linked are considered verified and are unaffected.
