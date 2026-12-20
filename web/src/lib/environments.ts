import type { AvailableAgent, Environment } from "./api";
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
