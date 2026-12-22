import { useEffect, useState } from "react";
import { Link, useSearchParams } from "react-router-dom";
import { api, ApiError } from "../lib/api";
import { DEFAULT_BRANDING } from "../lib/branding";
import { AuthCard } from "./AuthCard";
import { useBranding } from "./Branding";
import { Button, ErrorText, Field, Input } from "./ui";

/** SSO button label: generic for the stock product, branded for white-label deployments. */
export function ssoButtonLabel(brandName: string): string {
  return brandName === DEFAULT_BRANDING.name ? "Continue with SSO" : `Continue with ${brandName} SSO`;
}

export function LoginPage({ onAuthed }: { onAuthed: () => Promise<void> }) {
  const branding = useBranding();
  const [params] = useSearchParams();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const initialError = params.get("error");
  const [error, setError] = useState<string | null>(
    initialError === "admin_only"
      ? "Sign-in is limited to administrators while this deployment is in pilot mode."
      : initialError,
  );
  const [busy, setBusy] = useState(false);
  const [ssoEnabled, setSsoEnabled] = useState(false);
  const [signupEnabled, setSignupEnabled] = useState(false);
  const [adminOnly, setAdminOnly] = useState(false);
  const [passwordEnabled, setPasswordEnabled] = useState(false);
  const [providersLoaded, setProvidersLoaded] = useState(false);
  const [providersFailed, setProvidersFailed] = useState(false);
  const [providersAttempt, setProvidersAttempt] = useState(0);

  useEffect(() => {
    let active = true;
    setProvidersLoaded(false);
    setProvidersFailed(false);
    api
      .providers()
      .then((p) => {
        if (!active) return;
        setSsoEnabled(p.oidc);
        setSignupEnabled(p.signup);
        setPasswordEnabled(p.password);
        setAdminOnly(!!p.admin_only);
      })
      // Keep the local form usable if discovery is unavailable, but never
      // flash it while an SSO-only deployment's providers are loading. The
      // API client's deadline ensures this fallback cannot stall forever.
      .catch(() => {
        if (!active) return;
        setSsoEnabled(false);
        setSignupEnabled(false);
        setPasswordEnabled(true);
        setProvidersFailed(true);
      })
      .finally(() => {
        if (active) setProvidersLoaded(true);
      });
    return () => {
      active = false;
    };
  }, [providersAttempt]);

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    setError(null);
    setBusy(true);
    try {
      await api.login(username, password);
      await onAuthed();
    } catch (err) {
      setError(err instanceof ApiError ? err.message : "login failed");
    } finally {
      setBusy(false);
    }
  }

  return (
    <AuthCard>
      <div className="flex flex-col gap-1.5">
        <h1 className="text-[26px] font-semibold tracking-[-0.02em] text-text-bright">Sign in</h1>
        <p className="text-sm text-text-dim">The control plane for your team's aoe workspaces.</p>
      </div>
      {adminOnly && ssoEnabled && (
        <div className="rounded border border-border-soft bg-surface-2 px-3 py-2 text-[12.5px] text-text-dim">
          Single sign-on is limited to administrators while this deployment is in pilot mode.
        </div>
      )}
      {!providersLoaded && <p className="text-sm text-text-dim">Loading sign-in options...</p>}
      {providersFailed && (
        <div className="flex flex-col gap-2">
          <ErrorText>Could not load sign-in options. You can try password login or retry SSO discovery.</ErrorText>
          <Button type="button" className="w-full" onClick={() => setProvidersAttempt((attempt) => attempt + 1)}>
            Retry sign-in options
          </Button>
        </div>
      )}
      {passwordEnabled && (
        <form onSubmit={submit} className="flex flex-col gap-3">
          <Field label="Username">
            <Input value={username} onChange={(e) => setUsername(e.target.value)} autoFocus autoComplete="username" />
          </Field>
          <Field label="Password">
            <Input
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              autoComplete="current-password"
            />
          </Field>
          {error && <ErrorText>{error}</ErrorText>}
          <Button type="submit" variant="primary" className="mt-1 w-full" disabled={busy}>
            {busy ? "Signing in..." : "Sign in"}
          </Button>
        </form>
      )}
      {passwordEnabled && ssoEnabled && (
        <div className="flex items-center gap-3">
          <span className="h-px flex-1 bg-border-soft" />
          <span className="font-mono text-[11px] text-text-faint">OR</span>
          <span className="h-px flex-1 bg-border-soft" />
        </div>
      )}
      {!passwordEnabled && error && <ErrorText>{error}</ErrorText>}
      {ssoEnabled && (
        <Button
          type="button"
          variant={passwordEnabled ? undefined : "primary"}
          className="w-full"
          onClick={() => {
            window.location.href = "/api/auth/oidc/login";
          }}
        >
          {ssoButtonLabel(branding.name)}
        </Button>
      )}
      {providersLoaded && !passwordEnabled && !ssoEnabled && (
        <ErrorText>Password login is disabled and SSO is not configured. Contact an administrator.</ErrorText>
      )}
      {passwordEnabled && (
        <p className="text-[12.5px] leading-relaxed text-text-hint">
          First launch? The seeded <span className="font-mono text-text-dim">admin</span> password is printed once in
          the server log, and you will be asked to replace it.
        </p>
      )}
      <div className="flex flex-col items-center gap-2 text-sm text-text-dim">
        {passwordEnabled && (
          <Link to="/forgot-password" className="hover:text-text-bright">
            Forgot password?
          </Link>
        )}
        {passwordEnabled && signupEnabled && (
          <Link to="/register" className="hover:text-text-bright">
            Create an account
          </Link>
        )}
      </div>
    </AuthCard>
  );
}
