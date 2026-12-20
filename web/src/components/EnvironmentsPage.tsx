import { useEffect, useState } from "react";
import { ChevronRight, Plus } from "lucide-react";
import { Link, useNavigate } from "react-router-dom";
import { api, ApiError, can, type AvailableAgent, type Environment, type Me } from "../lib/api";
import { environmentSummary, peopleLabel } from "../lib/environments";
import { PageBody, PageHeader } from "./AppShell";
import { Button, ErrorText, Field, Input, Modal } from "./ui";

/** Environments: the named sets a person's workspace is provisioned with. */
export function EnvironmentsPage({ me }: { me: Me }) {
  const [environments, setEnvironments] = useState<Environment[] | null>(null);
  const [catalog, setCatalog] = useState<AvailableAgent[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const navigate = useNavigate();

  useEffect(() => {
    api
      .listEnvironments()
      .then(setEnvironments)
      .catch((e) => setError(e instanceof ApiError ? e.message : "could not load the environments"));
    // Labels only; without them the list shows the agents' plain names.
    api
      .getWorkspaceSettings()
      .then((s) => setCatalog(s.available_agents))
      .catch(() => {});
  }, []);

  return (
    <>
      <PageHeader
        title="Environments"
        actions={
          can(me, "settings.write") && (
            <Button variant="primary" onClick={() => setCreating(true)} aria-label="New environment">
              <Plus size={16} />
              New<span className="max-md:hidden"> environment</span>
            </Button>
          )
        }
      />
      <PageBody className="max-w-[812px]">
        <p className="mb-4 text-sm text-text-dim">What a person finds when they open their workspace.</p>
        {error && <ErrorText>{error}</ErrorText>}
        <ul className="flex flex-col gap-3">
          {environments?.map((env) => (
            <li key={env.id}>
              <Link
                to={`/environments/${env.id}`}
                className="flex items-center gap-3 rounded-card border border-border-soft bg-surface px-4 py-4 shadow-md transition-colors hover:bg-surface-hover focus-visible:ring-2 focus-visible:ring-accent-hover focus-visible:outline-none"
              >
                <span className="min-w-0 flex-1 space-y-1">
                  <span className="block text-[15px] font-semibold wrap-anywhere text-text-bright">{env.name}</span>
                  <span className="block text-[13px] text-text">{environmentSummary(env, catalog)}</span>
                  <span className="block text-[13px] text-text-hint">
                    {peopleLabel(env.people)}
                    {env.is_default && " · new people start here"}
                  </span>
                </span>
                <ChevronRight size={18} className="shrink-0 text-text-hint" aria-hidden />
              </Link>
            </li>
          ))}
        </ul>
      </PageBody>
      {creating && (
        <NameDialog
          title="New environment"
          action="Create"
          initial=""
          onClose={() => setCreating(false)}
          onSubmit={async (name) => {
            const created = await api.createEnvironment(name);
            navigate(`/environments/${created.id}`);
          }}
        />
      )}
    </>
  );
}

/** Asks for an environment's name, to create or to rename one. */
export function NameDialog({
  title,
  action,
  initial,
  onClose,
  onSubmit,
}: {
  title: string;
  action: string;
  initial: string;
  onClose: () => void;
  onSubmit: (name: string) => Promise<void>;
}) {
  const [name, setName] = useState(initial);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError(null);
    try {
      await onSubmit(name);
    } catch (err) {
      setError(err instanceof ApiError ? err.message : "could not save the name");
      setBusy(false);
    }
  }

  return (
    <Modal
      title={title}
      onClose={onClose}
      footer={
        <>
          <Button type="button" variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" form="environment-name" variant="primary" disabled={busy || !name.trim()}>
            {action}
          </Button>
        </>
      }
    >
      <form id="environment-name" onSubmit={submit} className="space-y-3">
        <Field label="Name" help="For example the team it is for.">
          <Input value={name} onChange={(e) => setName(e.target.value)} maxLength={60} autoFocus />
        </Field>
        {error && <ErrorText>{error}</ErrorText>}
      </form>
    </Modal>
  );
}
