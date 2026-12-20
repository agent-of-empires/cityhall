import { useEffect, useState, type ReactNode } from "react";
import { GitBranch, KeyRound, TriangleAlert } from "lucide-react";
import { api, type Environment, type SharedAccess, type SharedAgentKey, type StoredSecret } from "../lib/api";
import { readersWarning, sharingAdvice, shortRemote, suggestedKey } from "../lib/environments";
import { AddRow, message, Section, useDialogSave } from "./EnvironmentParts";
import { Banner, Button, Checkbox, ErrorText, Field, Input, Modal, Select } from "./ui";

type Dialog = { kind: "key"; stored: SharedAgentKey | null } | { kind: "login" };

/** The agent keys and the git login everybody in an environment shares. */
export function SharedAccessSection({ environment, canWrite }: { environment: Environment; canWrite: boolean }) {
  const { id, people, agents } = environment;
  const [access, setAccess] = useState<SharedAccess | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [dialog, setDialog] = useState<Dialog | null>(null);

  useEffect(() => {
    api
      .getSharedAccess(id)
      .then(setAccess)
      .catch((e) => setError(message(e)));
  }, [id]);

  async function apply(change: Promise<SharedAccess>) {
    setAccess(await change);
    setDialog(null);
  }

  const keys = access?.agent_keys.filter((k) => k.stored) ?? [];
  const login = access?.git_login ?? null;
  const shared = { keys: keys.length, login: login !== null };
  const nothing = keys.length === 0 && !login;
  const canAdd = canWrite && access?.secret_key_available;

  return (
    <>
      <Section
        title="Shared access"
        help="So nobody has to bring their own. A person's own key or login wins over the shared one."
      >
        {error && <ErrorText>{error}</ErrorText>}
        {access && !access.secret_key_available && (
          <Banner tone="warning" className="my-2">
            Nothing can be stored here until <code>CITYHALL_SECRET_KEY</code> is set on the server.
          </Banner>
        )}
        {keys.map((key) => (
          <SecretRow
            key={key.env_var}
            icon={<KeyRound size={15} />}
            title={key.label}
            stored={key.stored!}
            onChange={canAdd ? () => setDialog({ kind: "key", stored: key }) : undefined}
          />
        ))}
        {canAdd && keys.length < access.agent_keys.length && (
          <AddRow onClick={() => setDialog({ kind: "key", stored: null })}>Add agent key</AddRow>
        )}
        {login && (
          <SecretRow
            icon={<GitBranch size={15} />}
            title={`Git login ${login.username} at ${shortRemote(login.host)}`}
            stored={login.stored}
            onChange={canAdd ? () => setDialog({ kind: "login" }) : undefined}
          />
        )}
        {canAdd && !login && <AddRow onClick={() => setDialog({ kind: "login" })}>Add git login</AddRow>}
        {access && nothing && !canAdd && <p className="text-sm text-text-dim">Nothing is shared.</p>}
        {!nothing && (
          <div>
            <ReadersWarning people={people} shared={shared} />
          </div>
        )}
      </Section>

      {access && dialog?.kind === "key" && (
        <KeyDialog
          access={access}
          stored={dialog.stored}
          suggested={suggestedKey(access, agents)}
          people={people}
          askToConfirm={nothing}
          onClose={() => setDialog(null)}
          onSave={(envVar, value) => apply(api.putSharedAgentKey(id, envVar, value))}
          onRemove={(envVar) => apply(api.deleteSharedAgentKey(id, envVar))}
        />
      )}
      {access && dialog?.kind === "login" && (
        <LoginDialog
          login={login}
          people={people}
          askToConfirm={nothing}
          onClose={() => setDialog(null)}
          onSave={(next) => apply(api.putSharedGitLogin(id, next))}
          onRemove={() => apply(api.deleteSharedGitLogin(id))}
        />
      )}
    </>
  );
}

function ReadersWarning({ people, shared }: { people: number; shared: { keys: number; login: boolean } }) {
  return (
    <Banner tone="warning" className="flex gap-2.5 leading-relaxed">
      <TriangleAlert size={16} className="mt-0.5 shrink-0" aria-hidden />
      <span className="text-text">
        <strong className="font-semibold text-text-bright">{readersWarning(people, shared)}</strong>{" "}
        {sharingAdvice(shared)}
      </span>
    </Banner>
  );
}

function SecretRow({
  icon,
  title,
  stored,
  onChange,
}: {
  icon: ReactNode;
  title: string;
  stored: StoredSecret;
  onChange?: () => void;
}) {
  const on = new Date(stored.updated_at).toLocaleDateString(undefined, { day: "numeric", month: "short" });
  return (
    <div className="flex items-center gap-3">
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2 text-sm wrap-anywhere text-text-bright">
          <span className="shrink-0 text-text-dim">{icon}</span>
          {title}
        </div>
        <div className="text-[13px] text-text-dim">
          added by {stored.set_by} on {on}
        </div>
        {!stored.usable && <ErrorText>It can no longer be read. Enter it again.</ErrorText>}
        {stored.person_left && (
          <div className="text-[13px] text-waiting">Someone who could read it has left. Change it.</div>
        )}
      </div>
      {onChange && (
        <Button onClick={onChange} aria-label={`Change ${title}`}>
          Change
        </Button>
      )}
    </div>
  );
}

/** Frame of both dialogs: the warning, the confirmation for the first secret,
 *  and the buttons. */
function SecretDialog({
  title,
  people,
  shared,
  askToConfirm,
  exists,
  ready,
  removeNote,
  onClose,
  onSave,
  onRemove,
  children,
}: {
  title: string;
  people: number;
  shared: { keys: number; login: boolean };
  askToConfirm: boolean;
  exists: boolean;
  ready: boolean;
  removeNote: string;
  onClose: () => void;
  onSave: () => Promise<void>;
  onRemove: () => Promise<void>;
  children: ReactNode;
}) {
  const [understood, setUnderstood] = useState(false);
  const { busy, error, run } = useDialogSave();

  return (
    <Modal
      title={title}
      onClose={onClose}
      footer={
        <>
          {exists && (
            <Button
              type="button"
              variant="danger"
              className="mr-auto"
              disabled={busy}
              onClick={() => confirm(removeNote) && void run(onRemove)}
            >
              Remove
            </Button>
          )}
          <Button type="button" variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button
            type="submit"
            form="shared-secret"
            variant="primary"
            disabled={busy || !ready || (askToConfirm && !understood)}
          >
            Save
          </Button>
        </>
      }
    >
      <form
        id="shared-secret"
        className="space-y-5"
        onSubmit={(e) => {
          e.preventDefault();
          void run(onSave);
        }}
      >
        {children}
        <ReadersWarning people={people} shared={shared} />
        {askToConfirm && (
          <Checkbox checked={understood} onChange={setUnderstood} label="I understand" className="text-sm" />
        )}
        {error && <ErrorText>{error}</ErrorText>}
      </form>
    </Modal>
  );
}

function KeyDialog({
  access,
  stored,
  suggested,
  onSave,
  onRemove,
  ...frame
}: {
  access: SharedAccess;
  stored: SharedAgentKey | null; // null = add
  suggested: string;
  people: number;
  askToConfirm: boolean;
  onClose: () => void;
  onSave: (envVar: string, value: string) => Promise<void>;
  onRemove: (envVar: string) => Promise<void>;
}) {
  const [envVar, setEnvVar] = useState(stored?.env_var ?? suggested);
  const [value, setValue] = useState("");

  return (
    <SecretDialog
      {...frame}
      title={stored ? "Change agent key" : "Add agent key"}
      shared={{ keys: 1, login: false }}
      exists={stored !== null}
      ready={value.trim() !== ""}
      removeNote="Remove this key? Workspaces that run keep it until they restart. Revoke it at the provider too."
      onSave={() => onSave(envVar, value)}
      onRemove={() => onRemove(envVar)}
    >
      <Field label="Provider">
        <Select value={envVar} disabled={stored !== null} onChange={(e) => setEnvVar(e.target.value)}>
          {access.agent_keys
            .filter((k) => k.env_var === stored?.env_var || !k.stored)
            .map((k) => (
              <option key={k.env_var} value={k.env_var}>
                {k.label}
              </option>
            ))}
        </Select>
      </Field>
      <Field label={stored ? "New key" : "Key"}>
        <Input type="password" autoComplete="new-password" value={value} onChange={(e) => setValue(e.target.value)} />
      </Field>
    </SecretDialog>
  );
}

function LoginDialog({
  login,
  onSave,
  onRemove,
  ...frame
}: {
  login: SharedAccess["git_login"];
  people: number;
  askToConfirm: boolean;
  onClose: () => void;
  onSave: (login: { host: string; username: string; token: string }) => Promise<void>;
  onRemove: () => Promise<void>;
}) {
  const [host, setHost] = useState(login?.host ?? "https://github.com");
  const [username, setUsername] = useState(login?.username ?? "");
  const [token, setToken] = useState("");

  return (
    <SecretDialog
      {...frame}
      title={login ? "Change git login" : "Add git login"}
      shared={{ keys: 0, login: true }}
      exists={login !== null}
      ready={[host, username, token].every((v) => v.trim() !== "")}
      removeNote="Remove this login? Workspaces that already have it keep it. Revoke the token at the git host too."
      onSave={() => onSave({ host, username, token })}
      onRemove={onRemove}
    >
      <Field label="Host">
        <Input value={host} onChange={(e) => setHost(e.target.value)} />
      </Field>
      <Field
        label="Username"
        help="Best an account made for this. Pushes appear under it; commits keep the person's name."
      >
        <Input value={username} onChange={(e) => setUsername(e.target.value)} />
      </Field>
      <Field label={login ? "New token" : "Token"}>
        <Input type="password" autoComplete="new-password" value={token} onChange={(e) => setToken(e.target.value)} />
      </Field>
    </SecretDialog>
  );
}
