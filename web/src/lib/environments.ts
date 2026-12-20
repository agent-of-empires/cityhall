import type { AvailableAgent, Environment, EnvironmentChoice, SharedAccess, WorkspaceContents } from "./api";
import { DEFAULT_AGENT, readSetting, writeSetting, type Doc } from "./bundleForm";

/// The agent aoe starts a new session with when the document names none.
const AOE_DEFAULT_AGENT = "claude";

/// Tick or untick one agent, keeping the selection in the catalog's order, which
/// is also the order the server stores it in.
export function toggleAgent(selected: string[], catalog: AvailableAgent[], name: string, on: boolean): string[] {
  const next = new Set(selected);
  if (on) next.add(name);
  else next.delete(name);
  return catalog.filter((a) => next.has(a.name)).map((a) => a.name);
}

/// The document after a change of the ticked agents: new sessions must not start
/// with an agent that is no longer installed. A default outside the catalog is
/// someone's own agent and stays.
export function docForAgents(doc: Doc, ticked: string[], catalog: AvailableAgent[]): Doc {
  const current = readSetting(doc, DEFAULT_AGENT) ?? AOE_DEFAULT_AGENT;
  const known = catalog.some((a) => a.name === current);
  if (ticked.length === 0 || !known || ticked.includes(String(current))) return doc;
  return writeSetting(doc, DEFAULT_AGENT, ticked[0]);
}

export function agentLabel(name: string, catalog: AvailableAgent[]): string {
  return catalog.find((a) => a.name === name)?.label ?? name;
}

const count = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

export function peopleLabel(people: number): string {
  return people === 0 ? "nobody yet" : count(people, "person", "people");
}

/// One line on what a person finds in it.
export function environmentSummary(env: Environment, catalog: AvailableAgent[]): string {
  const projects = env.projects.length === 0 ? "no projects" : count(env.projects.length, "project", "projects");
  const agents = env.agents.map((a) => agentLabel(a, catalog)).join(", ") || "no agents";
  return `${projects} · ${agents}`;
}

/// The address without what every address has, for a list.
export function shortRemote(remote: string): string {
  return remote.replace(/^https?:\/\//, "").replace(/\.git$/, "");
}

/// The name aoe gives a checkout of `remote`, offered so it need not be typed.
export function nameFromRemote(remote: string): string {
  return /([^/:]+?)(\.git)?\/*$/.exec(remote.trim())?.[1] ?? "";
}

/// Who can read the shared access, in the words of the plan's warning.
export function readersWarning(people: number, shared: { keys: number; login: boolean }): string {
  const who =
    people === 0
      ? "Everyone who gets this environment"
      : people === 1
        ? "The one person here"
        : `All ${people} people here`;
  const parts = [shared.keys === 1 && "this key", shared.keys > 1 && "these keys", shared.login && "this login"];
  return `${who} can read ${parts.filter(Boolean).join(" and ")}.`;
}

/// How to limit the damage of a shared secret. CityHall can only advise it.
export function sharingAdvice(shared: { keys: number; login: boolean }): string {
  const advice = [];
  if (shared.keys > 0) advice.push("Set a spending limit at the provider.");
  if (shared.login) advice.push("Give the git login access to these projects only.");
  const them = ["it", "both"][shared.keys + Number(shared.login) - 1] ?? "all of them";
  advice.push(`When someone leaves, change ${them}.`);
  return advice.join(" ");
}

/// The key each agent signs in with, for the choice offered first.
const AGENT_KEYS: Record<string, string> = {
  claude: "ANTHROPIC_API_KEY",
  codex: "OPENAI_API_KEY",
  gemini: "GEMINI_API_KEY",
  opencode: "OPENROUTER_API_KEY",
};

/// The variable to offer first for a new key: that of a ticked agent without one.
export function suggestedKey(access: SharedAccess, agents: string[]): string {
  const free = access.agent_keys.filter((k) => !k.stored).map((k) => k.env_var);
  return agents.map((a) => AGENT_KEYS[a]).find((name) => free.includes(name)) ?? free[0] ?? "";
}

/// "a", "a and b", "a, b and c"
function listed(items: string[]): string {
  return items.length < 2 ? items.join("") : `${items.slice(0, -1).join(", ")} and ${items[items.length - 1]}`;
}

/// What `who` will find in the environment, and what they still have to bring.
export function arrival(who: string, env: EnvironmentChoice): string {
  const shown =
    env.projects.length > 4 ? [...env.projects.slice(0, 3), `${env.projects.length - 3} more`] : env.projects;
  const needs = [
    env.agent_installed && env.agent_ready === false && `their own key for ${env.agent}`,
    !env.has_git_login && "a git login for private projects",
  ].filter((n) => n !== false);
  const clauses = [
    `finds ${listed(shown) || "no projects yet"}`,
    env.agent_installed ? `starts with ${env.agent}` : `has to install ${env.agent} first`,
  ];
  if (needs.length > 0) clauses.push(`needs ${listed(needs)}`);
  else if (env.agent_installed && env.agent_ready) clauses.push("needs no key or login of their own");
  return `${who} ${clauses.length === 3 ? `${clauses[0]}, ${clauses[1]}, and ${clauses[2]}` : listed(clauses)}.`;
}

/// What the owner of a workspace reads first about it.
export function workLine({ projects, agent }: WorkspaceContents): string {
  return projects.length === 0 ? `You work with ${agent}.` : `You work on ${listed(projects)} with ${agent}.`;
}
