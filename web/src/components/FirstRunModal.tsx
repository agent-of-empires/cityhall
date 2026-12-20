import clsx from "clsx";
import { useState } from "react";
import { Link } from "react-router-dom";
import { api, type WorkspaceContents } from "../lib/api";
import { workLine } from "../lib/environments";
import { Button, Modal } from "./ui";
import { WorkspaceContentsList } from "./WorkspaceContentsList";

/** What a person still has to bring before an agent can work for them. */
export interface Missing {
  git: boolean;
  agent: boolean;
}

/// A member's guided tour of their workspace, shown once until dismissed (#61
/// design pass): what is in it, how to start, and only then what is missing. Both "skip" and the final "Open workspace" persist the
/// dismissal server side, so the tour never nags a member who has already seen
/// it or chosen to move on.
export function FirstRunModal({
  proxyOrigin,
  contents,
  missing,
  fullMode,
  onFinish,
}: {
  proxyOrigin: string | null;
  /** null when the server could not tell. */
  contents: WorkspaceContents | null;
  missing: Missing;
  /** Whether the workspace has a terminal. */
  fullMode: boolean;
  onFinish: () => void;
}) {
  const agent = contents?.agent ?? "";
  const login = TERMINAL_LOGIN[agent];
  const steps = [
    ...(contents ? [<ContentsStep key="contents" contents={contents} />] : []),
    <StartStep key="start" />,
    ...(missing.git || missing.agent ? [<ConnectAccountsStep key="connect" missing={missing} agent={agent} />] : []),
    ...(missing.agent && fullMode && login ? [<TerminalLoginStep key="terminal" agent={agent} command={login} />] : []),
  ];
  const [step, setStep] = useState(0);
  const [busy, setBusy] = useState(false);

  async function finish(openWorkspace: boolean) {
    // Opened before the await, inside the task the click started: a popup opened
    // after an await has lost the user gesture and most browsers block it, so
    // the primary button would appear to do nothing.
    if (openWorkspace && proxyOrigin) {
      window.open(`${proxyOrigin}/?cityhall_ws_exit=1`, "_blank", "noopener");
    }
    setBusy(true);
    try {
      await api.dismissOnboarding();
    } catch {
      // A failed dismiss must not trap a member behind the modal; it just
      // means the tour may reappear next visit.
    } finally {
      setBusy(false);
    }
    onFinish();
  }

  function next() {
    if (step >= steps.length - 1) void finish(true);
    else setStep(step + 1);
  }

  return (
    <Modal
      title={`Getting started · step ${step + 1} of ${steps.length}`}
      footer={
        <div className="flex w-full flex-wrap items-center justify-between gap-x-3 gap-y-2">
          <Button variant="ghost" disabled={busy} onClick={() => void finish(false)}>
            {step === 0 ? "Skip" : "Close"}
          </Button>
          <div className="flex gap-2 max-md:w-full">
            <Button disabled={step === 0 || busy} onClick={() => setStep(step - 1)}>
              Back
            </Button>
            <Button variant="primary" disabled={busy} onClick={next} className="min-w-[104px]">
              {step === steps.length - 1 ? "Open workspace" : "Next"}
            </Button>
          </div>
        </div>
      }
    >
      <div className="space-y-4">
        <div className="flex gap-1.5">
          {Array.from({ length: steps.length }, (_, i) => (
            <span key={i} className={clsx("h-[3px] flex-1 rounded-full", i <= step ? "bg-accent" : "bg-border-soft")} />
          ))}
        </div>
        {steps[step]}
      </div>
    </Modal>
  );
}

function StepHeading({ title, subcopy }: { title: string; subcopy: string }) {
  return (
    <div>
      <h2 className="text-xl font-semibold tracking-[-0.02em] text-text-bright">{title}</h2>
      <p className="mt-1.5 text-[13.5px] leading-relaxed text-text-dim">{subcopy}</p>
    </div>
  );
}

function ContentsStep({ contents }: { contents: WorkspaceContents }) {
  return (
    <div className="space-y-3.5">
      <StepHeading title="What is in your workspace" subcopy={workLine(contents)} />
      <WorkspaceContentsList contents={contents} />
    </div>
  );
}

function StartStep() {
  return (
    <div className="space-y-3.5">
      <StepHeading
        title="How to start"
        subcopy="Open your workspace and press New session. Then write in plain words."
      />
      <dl className="space-y-3 text-[13.5px] leading-relaxed">
        <div>
          <dt className="text-text-dim">A good first question</dt>
          <dd className="m-0 text-text">“What is this project, and what can you do for me here?”</dd>
        </div>
        <div>
          <dt className="text-text-dim">Skills: tasks the agent already knows how to do</dt>
          <dd className="m-0 text-text">
            Type <code className="font-mono text-text-bright">/</code> in the message box and pick one.
          </dd>
        </div>
      </dl>
      <p className="text-[12.5px] leading-relaxed text-text-hint">
        The workspace stops when nobody uses it. Your files and sessions are kept.
      </p>
    </div>
  );
}

function AccountLinkCard({ title, body }: { title: string; body: string }) {
  return (
    <div className="flex flex-col gap-2 rounded-md border border-border-soft p-3.5">
      <span className="text-[13.5px] font-medium text-text-bright">{title}</span>
      <p className="text-[12.5px] leading-relaxed text-text-dim">{body}</p>
      <Link to="/account" className="font-mono text-[12.5px] text-link hover:text-accent-bright">
        Set up in Account →
      </Link>
    </div>
  );
}

function ConnectAccountsStep({ missing, agent }: { missing: Missing; agent: string }) {
  return (
    <div className="space-y-3">
      <StepHeading
        title={missing.agent ? `Add your key for ${agent}` : "Private projects"}
        subcopy={
          missing.agent ? `${agent} cannot answer without one.` : "Only if you work on a project that is not public."
        }
      />
      {missing.agent && (
        <AccountLinkCard
          title="Agent key"
          body={
            agent === "Claude"
              ? "An API key. Or, with a subscription, the token from claude setup-token, run on your own computer."
              : "An API key from the provider."
          }
        />
      )}
      {missing.git && (
        <AccountLinkCard
          title="Git login"
          body="For private projects only: a token for https:// addresses, or an SSH key for git@ ones. Your commits then carry your name."
        />
      )}
    </div>
  );
}

/// How each agent signs in with a subscription, by its label. One that is not
/// here has no such step.
const TERMINAL_LOGIN: Record<string, string> = {
  Claude: "claude auth login",
  Codex: "codex login --device-auth",
  Gemini: "gemini",
};

function TerminalLoginStep({ agent, command }: { agent: string; command: string }) {
  return (
    <div className="space-y-3">
      <StepHeading
        title={`Or use your ${agent} subscription`}
        subcopy="Instead of a key: open a terminal in your workspace and run this once. The login is kept."
      />
      <pre className="m-0 overflow-x-auto rounded-md border border-border-soft bg-code-bg p-3.5 font-mono text-[12.5px] text-text">
        <span className="text-text-faint">$</span> {command}
      </pre>
    </div>
  );
}
