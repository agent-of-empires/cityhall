import clsx from "clsx";
import { useState } from "react";
import { Link } from "react-router-dom";
import { api } from "../lib/api";
import { Button, Modal, SectionLabel } from "./ui";

/** What a person still has to bring before an agent can work for them. */
export interface Missing {
  git: boolean;
  agent: boolean;
}

/// A member's guided tour of their workspace, shown once until dismissed (#61
/// design pass). Both "skip" and the final "Open workspace" persist the
/// dismissal server side, so the tour never nags a member who has already seen
/// it or chosen to move on.
export function FirstRunModal({
  proxyOrigin,
  missing,
  onFinish,
}: {
  proxyOrigin: string | null;
  missing: Missing;
  onFinish: () => void;
}) {
  const steps = [
    <HowItWorksStep key="how" />,
    <ConnectAccountsStep key="connect" missing={missing} />,
    ...(missing.agent ? [<TerminalLoginStep key="terminal" />] : []),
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
            {step === 0 ? "Skip" : "I'll do this later"}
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

function InfoTile({ eyebrow, body }: { eyebrow: string; body: string }) {
  return (
    <div className="rounded-md border border-border-soft p-3.5">
      <SectionLabel className="text-accent">{eyebrow}</SectionLabel>
      <p className="mt-1.5 text-[12.5px] leading-relaxed text-text-dim">{body}</p>
    </div>
  );
}

function HowItWorksStep() {
  return (
    <div className="space-y-3.5">
      <StepHeading
        title="How your workspace works"
        subcopy="One long-lived aoe instance, yours alone, with its own persistent volume."
      />
      <div className="grid gap-2.5 md:grid-cols-3">
        <InfoTile eyebrow="YOU OPEN IT" body="Starts on the first request. No start button." />
        <InfoTile eyebrow="IDLE TIMEOUT" body="Stops. Everything on the volume is kept." />
        <InfoTile eyebrow="YOU RETURN" body="Resumes exactly where you left it." />
      </div>
      <p className="text-[12.5px] leading-relaxed text-text-hint">
        You get the message composer and the structured view. Terminal and diff panes, project management and advanced
        settings are managed by your admin.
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

function ConnectAccountsStep({ missing }: { missing: Missing }) {
  return (
    <div className="space-y-3">
      <StepHeading
        title="Connect your accounts"
        subcopy="This is optional. Set it up on the Account page, then come back here whenever you like."
      />
      {missing.git && (
        <AccountLinkCard
          title="Git credential"
          body="A personal access token for https:// clones, or an SSH key for git@ remotes. Commits made in your workspace are attributed to you."
        />
      )}
      {missing.agent && (
        <AccountLinkCard
          title="Agent credential"
          body="An API key or subscription token for the coding agent you use, so it can authenticate inside your workspace."
        />
      )}
    </div>
  );
}

function TerminalLoginStep() {
  return (
    <div className="space-y-3">
      <StepHeading
        title="Subscriptions"
        subcopy="If your workspace has a terminal (Full mode), open a terminal session and run the one you use. The login is written to the agent's own config directory, which lives on your volume, so it survives a restart. Without a terminal (Composer mode), use an API key from Account."
      />
      <pre className="overflow-x-auto rounded-md border border-border-soft bg-code-bg p-3.5 font-mono text-[12.5px] leading-[1.9] text-text">
        <span className="text-text-faint">$</span> codex login --device-auth{" "}
        <span className="text-text-hint"># ChatGPT subscription</span>
        {"\n"}
        <span className="text-text-faint">$</span> gemini <span className="text-text-hint"># prompts on first run</span>
        {"\n"}
        <span className="text-text-faint">$</span> opencode auth login{" "}
        <span className="text-text-hint"># per provider</span>
        {"\n"}
        <span className="text-text-faint">$</span> claude auth login{" "}
        <span className="text-text-hint"># Pro/Max subscription</span>
      </pre>
      <p className="text-[12.5px] leading-relaxed text-text-hint">
        In Composer mode, Claude alone also works with a subscription: run{" "}
        <code className="font-mono text-text">claude setup-token</code> anywhere you are logged in and store the result
        in Account. If an agent is missing entirely, aoe prints the exact{" "}
        <code className="font-mono text-text">npm install -g</code> command when you pick it.
      </p>
    </div>
  );
}
