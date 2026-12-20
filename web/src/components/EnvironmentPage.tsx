import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { ChevronLeft, ChevronRight, Plus } from "lucide-react";
import { Link, useNavigate, useParams } from "react-router-dom";
import { api, ApiError, can, type AvailableAgent, type Environment, type EnvironmentUpdate, type Me } from "../lib/api";
import {
  agentOptions,
  DEFAULT_AGENT,
  FIELDS,
  parseBundle,
  readProjects,
  readSetting,
  stringifyBundle,
  writeProjects,
  writeSetting,
  type Doc,
  type FormField,
  type ProjectRow,
  type SettingKey,
} from "../lib/bundleForm";
import { docForAgents, nameFromRemote, peopleLabel, shortRemote, toggleAgent } from "../lib/environments";
import { PageBody, PageHeader } from "./AppShell";
import { NameDialog } from "./EnvironmentsPage";
import { Banner, Button, Card, Checkbox, ErrorText, Field, Input, Modal, Select } from "./ui";

type Change = (current: Environment) => EnvironmentUpdate;
type Dialog = { kind: "name" } | { kind: "text" } | { kind: "project"; index: number | null };

const message = (e: unknown) => (e instanceof ApiError ? e.message : "could not save the change");

/** The document of a stored environment, or an empty one to show beside the
 *  notice that it cannot be read. */
function docOf(env: Environment): Doc {
  const parsed = parseBundle(env.bundle);
  return "doc" in parsed ? parsed.doc : {};
}

/** One environment. Every change is saved as it is made. */
export function EnvironmentPage({ me }: { me: Me }) {
  const { id } = useParams();
  const navigate = useNavigate();
  const canWrite = can(me, "settings.write");
  const [env, setEnv] = useState<Environment | null>(null);
  const [catalog, setCatalog] = useState<AvailableAgent[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [notice, setNotice] = useState<{ ok: boolean; text: string } | null>(null);
  const [dialog, setDialog] = useState<Dialog | null>(null);

  // Changes run one after another, each on the result of the one before, so two
  // quick clicks cannot undo each other.
  const latest = useRef<Environment | null>(null);
  const queue = useRef<Promise<unknown>>(Promise.resolve());

  const show = useCallback((next: Environment) => {
    latest.current = next;
    setEnv(next);
  }, []);

  useEffect(() => {
    Promise.all([api.listEnvironments(), api.getWorkspaceSettings()])
      .then(([all, settings]) => {
        const found = all.find((e) => (id === "default" ? e.is_default : String(e.id) === id));
        if (!found) return setLoadError("This environment does not exist.");
        setCatalog(settings.available_agents);
        show(found);
      })
      .catch((e) => setLoadError(e instanceof ApiError ? e.message : "could not load the environment"));
  }, [id, show]);

  useEffect(() => {
    if (!notice?.ok) return;
    const timer = setTimeout(() => setNotice(null), 4000);
    return () => clearTimeout(timer);
  }, [notice]);

  /** Save a change; rejects when the server refuses it. */
  const save = useCallback(
    (change: Change): Promise<void> => {
      const run = queue.current.then(async () => {
        const current = latest.current;
        if (!current) return;
        show(await api.updateEnvironment(current.id, change(current)));
        setNotice({ ok: true, text: "Saved. Workspaces get it at their next start." });
      });
      queue.current = run.catch(() => {});
      return run;
    },
    [show],
  );

  /** [`save`] for a control on the page, which has no place for an error. */
  const saveInline = (change: Change) =>
    void save(change).catch((e: unknown) => setNotice({ ok: false, text: message(e) }));

  const setSetting = (field: SettingKey, value: unknown) =>
    saveInline((current) => ({ bundle: stringifyBundle(writeSetting(docOf(current), field, value)) }));

  function setAgent(name: string, on: boolean) {
    saveInline((current) => {
      const agents = toggleAgent(current.agents, catalog, name, on);
      const doc = docOf(current);
      const next = docForAgents(doc, agents, catalog);
      return next === doc ? { agents } : { agents, bundle: stringifyBundle(next) };
    });
  }

  async function remove(target: Environment) {
    if (!confirm(`Delete the environment "${target.name}"?`)) return;
    try {
      await api.deleteEnvironment(target.id);
      navigate("/environments");
    } catch (e) {
      setNotice({ ok: false, text: message(e) });
    }
  }

  if (!env) {
    return (
      <>
        <PageHeader title="Environment" />
        <PageBody>
          {loadError && <ErrorText>{loadError}</ErrorText>}
          <BackLink />
        </PageBody>
      </>
    );
  }

  const parsed = parseBundle(env.bundle);
  const parseError = "error" in parsed ? parsed.error : null;
  const doc = docOf(env);
  const projects = readProjects(doc);
  const locked = !canWrite || parseError !== null;

  return (
    <>
      <PageHeader
        title={env.name}
        meta={env.people === 0 ? "nobody uses it yet" : `used by ${peopleLabel(env.people)}`}
        actions={canWrite && <Button onClick={() => setDialog({ kind: "name" })}>Rename</Button>}
      />
      <PageBody className="max-w-[812px]">
        <BackLink />

        {parseError && (
          <Banner tone="error" className="mt-3">
            The text of this environment cannot be read: {parseError}. Correct it under "Edit as text" below.
          </Banner>
        )}
        {!parseError && canWrite && /^\s*#/m.test(env.bundle) && (
          <Banner className="mt-3">
            The text of this environment has comments, which a change on this page removes. To keep them, use "Edit as
            text" below.
          </Banner>
        )}

        <Section
          title="Projects"
          help="Copied into every workspace when it starts. A copy that is there already stays."
        >
          {projects.map((row, i) => (
            <RowButton
              key={i}
              disabled={locked}
              onClick={() => setDialog({ kind: "project", index: i })}
              title={row.name}
              detail={shortRemote(row.remote) + (row.default_base_branch ? ` · ${row.default_base_branch}` : "")}
            />
          ))}
          {projects.length === 0 && <Row>No projects yet, so there is nothing to start a session in.</Row>}
          {!locked && (
            <button
              type="button"
              onClick={() => setDialog({ kind: "project", index: null })}
              className="flex min-h-11 w-full items-center gap-2 rounded-md text-sm font-medium text-text-dim hover:text-text focus-visible:ring-2 focus-visible:ring-accent-hover focus-visible:outline-none"
            >
              <Plus size={16} />
              Add project
            </button>
          )}
        </Section>

        <Section
          title="Agents"
          help="Installed when a workspace starts. People can still install others, and an agent they removed stays removed."
        >
          {catalog.map((agent) => (
            <Checkbox
              key={agent.name}
              className="flex! min-h-11 w-full text-sm"
              checked={env.agents.includes(agent.name)}
              disabled={locked}
              onChange={(on) => setAgent(agent.name, on)}
              label={agent.label}
            />
          ))}
          <SettingRow label="New sessions start with">
            <Select
              value={String(readSetting(doc, DEFAULT_AGENT) ?? "")}
              disabled={locked}
              onChange={(e) => setSetting(DEFAULT_AGENT, e.target.value || undefined)}
            >
              <option value="">aoe default</option>
              {agentOptions(env.agents, catalog, readSetting(doc, DEFAULT_AGENT)).map((o) => (
                <option key={o.value} value={o.value}>
                  {o.label}
                </option>
              ))}
            </Select>
          </SettingRow>
        </Section>

        <Section title="Settings" help="How aoe behaves in these workspaces.">
          {FIELDS.map((field) => (
            <SettingRow key={`${field.section}.${field.field}`} label={field.label} help={field.description}>
              <SettingControl
                field={field}
                value={readSetting(doc, field)}
                disabled={locked}
                onChange={(value) => setSetting(field, value)}
              />
            </SettingRow>
          ))}
          <RowButton
            onClick={() => setDialog({ kind: "text" })}
            title={canWrite ? "Edit as text" : "Show as text"}
            detail="Every other aoe setting, and the import from an aoe install"
          />
        </Section>

        {canWrite && !env.is_default && (
          <div className="mt-8 flex flex-wrap items-center gap-3">
            <Button variant="danger" disabled={env.people > 0} onClick={() => void remove(env)}>
              Delete environment
            </Button>
            {env.people > 0 && <span className="text-[13px] text-text-hint">Not while people use it.</span>}
          </div>
        )}

        <div role="status" className="sticky bottom-0 mt-6 flex justify-center empty:hidden">
          {notice && (
            <span
              className={`rounded-lg border bg-surface-raised px-4 py-2 text-sm shadow-md ${notice.ok ? "border-border-soft text-text" : "border-error/40 text-error"}`}
            >
              {notice.text}
            </span>
          )}
        </div>
      </PageBody>

      {dialog?.kind === "name" && (
        <NameDialog
          title="Rename environment"
          action="Save"
          initial={env.name}
          onClose={() => setDialog(null)}
          onSubmit={async (name) => {
            await save(() => ({ name }));
            setDialog(null);
          }}
        />
      )}
      {dialog?.kind === "project" && (
        <ProjectDialog
          project={dialog.index === null ? null : projects[dialog.index]}
          onClose={() => setDialog(null)}
          onSave={async (row) => {
            await save((current) => {
              const rows = readProjects(docOf(current));
              if (dialog.index === null) rows.push(row!);
              else rows.splice(dialog.index, 1, ...(row ? [row] : []));
              return { bundle: stringifyBundle(writeProjects(docOf(current), rows)) };
            });
            setDialog(null);
          }}
        />
      )}
      {dialog?.kind === "text" && (
        <TextDialog
          bundle={env.bundle}
          readOnly={!canWrite}
          onClose={() => setDialog(null)}
          onSave={async (bundle) => {
            await save(() => ({ bundle }));
            setDialog(null);
          }}
        />
      )}
    </>
  );
}

function BackLink() {
  return (
    <Link
      to="/environments"
      className="inline-flex items-center gap-1 rounded-sm text-sm text-text-dim hover:text-text focus-visible:ring-2 focus-visible:ring-accent-hover focus-visible:outline-none max-md:min-h-11"
    >
      <ChevronLeft size={16} />
      All environments
    </Link>
  );
}

/** A titled card whose children are its rows. */
function Section({ title, help, children }: { title: string; help: string; children: ReactNode }) {
  return (
    <section className="mt-6" aria-label={title}>
      <h2 className="text-sm font-semibold text-text-bright max-md:text-base">{title}</h2>
      <p className="mt-1 mb-2 text-[13px] text-text-dim">{help}</p>
      <Card className="flex flex-col divide-y divide-border-soft py-1! [&>*]:py-3">{children}</Card>
    </section>
  );
}

function Row({ children }: { children: ReactNode }) {
  return <p className="text-sm text-text-dim">{children}</p>;
}

function RowButton({
  title,
  detail,
  disabled,
  onClick,
}: {
  title: string;
  detail: string;
  disabled?: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onClick}
      className="group flex w-full items-center gap-3 rounded-md text-left focus-visible:ring-2 focus-visible:ring-accent-hover focus-visible:outline-none"
    >
      <span className="min-w-0 flex-1">
        <span className="block text-sm wrap-anywhere text-text-bright">{title}</span>
        <span className="block text-[13px] wrap-anywhere text-text-dim">{detail}</span>
      </span>
      {!disabled && <ChevronRight size={18} className="shrink-0 text-text-hint group-hover:text-text" aria-hidden />}
    </button>
  );
}

function SettingRow({ label, help, children }: { label: string; help?: string; children: ReactNode }) {
  return (
    <label className="flex items-center justify-between gap-4">
      <span className="min-w-0 flex-1">
        <span className="block text-sm text-text-bright">{label}</span>
        {help && <span className="mt-0.5 block text-[13px] leading-relaxed text-text-dim">{help}</span>}
      </span>
      <span className="w-[150px] shrink-0">{children}</span>
    </label>
  );
}

/** One settings leaf. Every control has an explicit "aoe default" state, because
 *  an absent key and a key set to the default are not the same thing: the first
 *  follows whatever the workspace's aoe build does, the second pins it. */
function SettingControl({
  field,
  value,
  disabled,
  onChange,
}: {
  field: FormField;
  value: unknown;
  disabled: boolean;
  onChange: (value: unknown) => void;
}) {
  if (field.kind === "number") {
    return (
      <Input
        // Saved on leaving the field rather than per keystroke, and reset when
        // the stored value changes.
        key={String(value)}
        type="number"
        min={field.min}
        defaultValue={value === undefined ? "" : String(value)}
        disabled={disabled}
        placeholder="aoe default"
        onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()}
        onBlur={(e) => {
          if (!e.target.reportValidity()) return;
          const next = e.target.value === "" ? undefined : Number(e.target.value);
          if (next !== value) onChange(next);
        }}
      />
    );
  }
  const options =
    field.kind === "select"
      ? field.options
      : [
          { value: "true", label: "On" },
          { value: "false", label: "Off" },
        ];
  return (
    <Select
      value={value === undefined ? "" : String(value)}
      disabled={disabled}
      onChange={(e) => {
        const next = e.target.value;
        onChange(next === "" ? undefined : field.kind === "toggle" ? next === "true" : next);
      }}
    >
      <option value="">aoe default</option>
      {options.map((o) => (
        <option key={o.value} value={o.value}>
          {o.label}
        </option>
      ))}
    </Select>
  );
}

function ProjectDialog({
  project,
  onClose,
  onSave,
}: {
  project: ProjectRow | null; // null = add
  onClose: () => void;
  onSave: (row: ProjectRow | null) => Promise<void>; // null = remove
}) {
  const [remote, setRemote] = useState(project?.remote ?? "");
  const [name, setName] = useState(project?.name ?? "");
  const [branch, setBranch] = useState(project?.default_base_branch ?? "");
  const { busy, error, run } = useDialogSave();
  const suggested = nameFromRemote(remote);

  function submit(e: React.FormEvent) {
    e.preventDefault();
    void run(() =>
      onSave({
        name: name.trim() || suggested,
        remote: remote.trim(),
        default_base_branch: branch.trim(),
        extra: project?.extra ?? {},
      }),
    );
  }

  return (
    <Modal
      title={project ? "Edit project" : "Add project"}
      onClose={onClose}
      footer={
        <>
          {project && (
            <Button
              type="button"
              variant="danger"
              className="mr-auto"
              disabled={busy}
              onClick={() => void run(() => onSave(null))}
            >
              Remove
            </Button>
          )}
          <Button type="button" variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button
            type="submit"
            form="environment-project"
            variant="primary"
            disabled={busy || !remote.trim() || !(name.trim() || suggested)}
          >
            {project ? "Save" : "Add"}
          </Button>
        </>
      }
    >
      <form id="environment-project" onSubmit={submit} className="space-y-5">
        <Field label="Git address">
          <Input
            value={remote}
            onChange={(e) => setRemote(e.target.value)}
            placeholder="https://github.com/org/my-repo.git"
            autoFocus
          />
        </Field>
        <Field label="Name">
          <Input value={name} onChange={(e) => setName(e.target.value)} placeholder={suggested || "my-repo"} />
        </Field>
        <Field label="Base branch">
          <Input value={branch} onChange={(e) => setBranch(e.target.value)} placeholder="the repository's default" />
        </Field>
        {error && <ErrorText>{error}</ErrorText>}
      </form>
    </Modal>
  );
}

/** The document itself: how an export gets in, and how a setting CityHall has no
 *  control for gets set. */
function TextDialog({
  bundle,
  readOnly,
  onClose,
  onSave,
}: {
  bundle: string;
  readOnly: boolean;
  onClose: () => void;
  onSave: (bundle: string) => Promise<void>;
}) {
  const [text, setText] = useState(bundle);
  const { busy, error, run } = useDialogSave();

  return (
    <Modal
      title={readOnly ? "Environment as text" : "Edit as text"}
      onClose={onClose}
      className="md:max-w-[760px]"
      footer={
        readOnly ? undefined : (
          <>
            <Button type="button" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button variant="primary" disabled={busy} onClick={() => void run(() => onSave(text))}>
              Save
            </Button>
          </>
        )
      }
    >
      <div className="space-y-3">
        <p className="text-[13px] leading-relaxed text-text-dim">
          aoe writes this text for you: run <code className="text-text">aoe cityhall export</code>, or open Settings
          &rarr; CityHall in an aoe install. Git logins do not belong here; each person sets their own under Account.
        </p>
        {!readOnly && (
          // sr-only, not hidden: display:none takes the input out of the tab
          // order, and the label is not focusable, so it would be pointer-only.
          <label className="inline-flex cursor-pointer items-center rounded-sm text-sm text-link underline focus-within:ring-2 focus-within:ring-accent-hover max-md:min-h-11">
            Upload cityhall.toml
            <input
              type="file"
              accept=".toml,text/plain"
              className="sr-only"
              onChange={(e) => {
                const file = e.target.files?.[0];
                // Clear the input so re-picking the same file still fires.
                e.target.value = "";
                if (file) void run(async () => setText(await file.text()), "could not read the selected file");
              }}
            />
          </label>
        )}
        <textarea
          aria-label="Environment as text"
          readOnly={readOnly}
          value={text}
          onChange={(e) => setText(e.target.value)}
          spellCheck={false}
          rows={16}
          placeholder={
            'schema_version = 1\n\n[[projects]]\nname = "my-repo"\nremote = "https://github.com/org/my-repo.git"'
          }
          className="w-full rounded-lg border border-border-soft bg-code-bg px-3 py-2.5 font-mono text-xs leading-relaxed text-text placeholder:text-text-hint focus:border-accent focus:ring-2 focus:ring-accent-soft focus:outline-none max-md:text-base"
        />
        {error && <ErrorText>{error}</ErrorText>}
      </div>
    </Modal>
  );
}

/** Busy and error state of a dialog whose save closes it. */
function useDialogSave() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function run(action: () => Promise<void>, fallback?: string) {
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(fallback ?? message(e));
    } finally {
      setBusy(false);
    }
  }
  return { busy, error, run };
}
