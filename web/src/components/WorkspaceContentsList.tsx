import type { ReactNode } from "react";
import type { WorkspaceContents } from "../lib/api";

/** What a person has in their workspace, in the order they need it. */
export function WorkspaceContentsList({ contents }: { contents: WorkspaceContents }) {
  return (
    <dl className="m-0 divide-y divide-border-soft rounded-lg border border-border-soft text-[13.5px]">
      <Row name={contents.projects.length === 1 ? "Project" : "Projects"}>
        {contents.projects.join(", ") || "None yet. Ask your admin for one."}
      </Row>
      <Row name="Agent">
        {contents.agent}
        {!contents.agent_installed && ", not installed yet. Ask your admin."}
      </Row>
      <Row name="Skills">
        Type <code className="font-mono text-text-bright">/</code> in a session to see them
      </Row>
    </dl>
  );
}

function Row({ name, children }: { name: string; children: ReactNode }) {
  return (
    <div className="flex gap-4 px-[17px] py-3">
      <dt className="w-16 shrink-0 text-text-dim">{name}</dt>
      <dd className="m-0 min-w-0 break-words text-text">{children}</dd>
    </div>
  );
}
