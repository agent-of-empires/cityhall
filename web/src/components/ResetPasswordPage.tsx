import { useState } from "react";
import { Link, useNavigate, useSearchParams } from "react-router-dom";
import { api, ApiError } from "../lib/api";
import { AuthCard } from "./AuthCard";
import { useBranding } from "./Branding";
import { Button, ErrorText, Field, Input } from "./ui";

/** Sets a password from the link in a reset mail or, with `welcome`, an invite. */
export function ResetPasswordPage({ onAuthed }: { onAuthed: () => Promise<void> }) {
  const branding = useBranding();
  const navigate = useNavigate();
  const [params] = useSearchParams();
  const welcome = params.has("welcome");
  const token = params.get("token") ?? "";

  const [next, setNext] = useState("");
  const [confirm, setConfirm] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState(false);

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    setError(null);
    if (next !== confirm) {
      setError("passwords do not match");
      return;
    }
    setBusy(true);
    try {
      const { signed_in } = await api.resetPassword(token, next);
      if (signed_in) {
        await onAuthed();
        navigate("/", { replace: true });
        return;
      }
      setDone(true);
    } catch (err) {
      setError(err instanceof ApiError ? err.message : "could not reset password");
    } finally {
      setBusy(false);
    }
  }

  return (
    <AuthCard>
      <h1 className="text-[26px] font-semibold tracking-[-0.02em] text-text-bright">
        {welcome ? `Welcome to ${branding.name}` : "Set a new password"}
      </h1>
      {done ? (
        <>
          <p className="text-sm text-text-dim">Your password has been set. You can now sign in.</p>
          <Link to="/login" className="text-sm text-accent hover:text-accent-bright">
            Go to sign in
          </Link>
        </>
      ) : !token ? (
        <>
          <ErrorText>This reset link is missing its token. Request a new one.</ErrorText>
          <Link to="/forgot-password" className="text-sm text-accent hover:text-accent-bright">
            Request a reset link
          </Link>
        </>
      ) : (
        <form onSubmit={submit} className="flex flex-col gap-3">
          {welcome && (
            <p className="text-sm text-text-dim">
              Choose a password. Next time you sign in with it and the username from your invite.
            </p>
          )}
          <Field label={welcome ? "Password" : "New password"} help="At least 8 characters.">
            <Input
              type="password"
              value={next}
              onChange={(e) => setNext(e.target.value)}
              autoFocus
              autoComplete="new-password"
            />
          </Field>
          <Field label={welcome ? "Password again" : "Confirm new password"}>
            <Input
              type="password"
              value={confirm}
              onChange={(e) => setConfirm(e.target.value)}
              autoComplete="new-password"
            />
          </Field>
          {error && <ErrorText>{error}</ErrorText>}
          <Button type="submit" variant="primary" className="mt-1 w-full" disabled={busy}>
            {busy ? "Saving..." : welcome ? "Start" : "Set password"}
          </Button>
        </form>
      )}
    </AuthCard>
  );
}
