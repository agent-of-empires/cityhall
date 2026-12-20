import { describe, expect, it } from "vitest";
import type { AvailableAgent, Environment, EnvironmentChoice, SharedAccess, StoredSecret } from "./api";
import {
  arrival,
  docForAgents,
  environmentSummary,
  nameFromRemote,
  readersWarning,
  sharingAdvice,
  shortRemote,
  suggestedKey,
  toggleAgent,
  workLine,
} from "./environments";

const CATALOG: AvailableAgent[] = [
  { name: "claude", label: "Claude" },
  { name: "codex", label: "Codex" },
  { name: "gemini", label: "Gemini" },
  { name: "opencode", label: "OpenCode" },
];

describe("toggleAgent", () => {
  it("adds and removes an agent", () => {
    expect(toggleAgent([], CATALOG, "codex", true)).toEqual(["codex"]);
    expect(toggleAgent(["claude", "codex"], CATALOG, "claude", false)).toEqual(["codex"]);
    expect(toggleAgent(["claude"], CATALOG, "claude", false)).toEqual([]);
  });

  // The server stores a canonical set, so a selection sent in a different order
  // would read as a change and recreate every workspace for nothing.
  it("keeps the selection in catalog order however it was built", () => {
    let selected = toggleAgent([], CATALOG, "opencode", true);
    selected = toggleAgent(selected, CATALOG, "claude", true);
    selected = toggleAgent(selected, CATALOG, "claude", true);
    expect(selected).toEqual(["claude", "opencode"]);
  });
});

describe("docForAgents", () => {
  const withDefault = (default_tool: string) => ({ settings: { session: { default_tool } } });

  // aoe starts with Claude unless told otherwise, so without this a person in an
  // environment with only Codex could not start a first session.
  it("picks a ticked agent when Claude is not among them", () => {
    expect(docForAgents({}, ["codex", "opencode"], CATALOG)).toEqual(withDefault("codex"));
  });

  it("replaces a default that was just unticked", () => {
    expect(docForAgents(withDefault("codex"), ["claude"], CATALOG)).toEqual(withDefault("claude"));
  });

  // The same object means nothing to save, which keeps a document's comments.
  it("leaves the document alone when the default still works", () => {
    for (const [doc, ticked] of [
      [{}, ["claude", "codex"]],
      [withDefault("codex"), ["codex"]],
      [withDefault("codex"), []],
      [withDefault("our-own-agent"), ["claude"]],
    ] as const) {
      expect(docForAgents(doc, [...ticked], CATALOG)).toBe(doc);
    }
  });
});

describe("environmentSummary", () => {
  const env = { projects: ["web"], agents: ["claude", "codex"] } as Partial<Environment> as Environment;

  it("counts the projects and names the agents", () => {
    expect(environmentSummary(env, CATALOG)).toBe("1 project · Claude, Codex");
    expect(environmentSummary({ ...env, projects: [], agents: [] }, CATALOG)).toBe("no projects · no agents");
  });
});

describe("remotes", () => {
  it("shortens an address and takes the name from it", () => {
    expect(shortRemote("https://github.com/acme/api.git")).toBe("github.com/acme/api");
    expect(nameFromRemote("https://github.com/acme/api.git")).toBe("api");
    expect(nameFromRemote("git@github.com:acme/my.site.git")).toBe("my.site");
    expect(nameFromRemote("https://github.com/acme/api/")).toBe("api");
    expect(nameFromRemote("")).toBe("");
  });
});

describe("shared access", () => {
  it("names the real number of readers and what they can read", () => {
    expect(readersWarning(8, { keys: 1, login: true })).toBe("All 8 people here can read this key and this login.");
    expect(readersWarning(1, { keys: 2, login: false })).toBe("The one person here can read these keys.");
    expect(readersWarning(0, { keys: 0, login: true })).toBe("Everyone who gets this environment can read this login.");
  });

  it("advises only on what is shared", () => {
    expect(sharingAdvice({ keys: 1, login: false })).toBe(
      "Set a spending limit at the provider. When someone leaves, change it.",
    );
    expect(sharingAdvice({ keys: 0, login: true })).not.toContain("spending");
    expect(sharingAdvice({ keys: 1, login: true })).toContain("change both.");
    expect(sharingAdvice({ keys: 2, login: true })).toContain("change all of them.");
  });

  it("offers the key of a ticked agent that has none yet", () => {
    const stored = {} as StoredSecret;
    const access = (taken: string[]) =>
      ({
        agent_keys: ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"].map((env_var) => ({
          env_var,
          label: env_var,
          stored: taken.includes(env_var) ? stored : null,
        })),
      }) as SharedAccess;
    expect(suggestedKey(access([]), ["codex"])).toBe("OPENAI_API_KEY");
    expect(suggestedKey(access(["ANTHROPIC_API_KEY"]), ["claude", "gemini"])).toBe("GEMINI_API_KEY");
    expect(suggestedKey(access(["ANTHROPIC_API_KEY"]), [])).toBe("OPENAI_API_KEY");
  });
});

describe("arrival", () => {
  const ready: EnvironmentChoice = {
    id: 1,
    name: "Backend team",
    is_default: false,
    projects: ["api", "web", "infra"],
    agent: "Claude",
    agent_installed: true,
    agent_ready: true,
    has_git_login: true,
  };

  it("says when nothing is left to bring", () => {
    expect(arrival("Lee", ready)).toBe(
      "Lee finds api, web and infra, starts with Claude, and needs no key or login of their own.",
    );
  });

  it("names everything that is missing", () => {
    expect(arrival("Lee", { ...ready, projects: ["api"], agent_ready: false, has_git_login: false })).toBe(
      "Lee finds api, starts with Claude, and needs their own key for Claude and a git login for private projects.",
    );
    expect(arrival("Lee", { ...ready, projects: [], agent_installed: false })).toBe(
      "Lee finds no projects yet and has to install Claude first.",
    );
  });

  it("claims nothing about the key of an unknown agent", () => {
    expect(arrival("Lee", { ...ready, projects: ["api"], agent: "our-own", agent_ready: null })).toBe(
      "Lee finds api and starts with our-own.",
    );
  });

  it("shortens a long list of projects", () => {
    expect(arrival("Lee", { ...ready, projects: ["a", "b", "c", "d", "e"] })).toContain("finds a, b, c and 2 more,");
  });
});

describe("workLine", () => {
  const contents = {
    projects: ["webshop"],
    agent: "OpenCode",
    agent_installed: true,
    agent_ready: true,
  };

  it("names the projects and the agent", () => {
    expect(workLine(contents)).toBe("You work on webshop with OpenCode.");
    expect(workLine({ ...contents, projects: ["api", "web"] })).toBe("You work on api and web with OpenCode.");
  });

  it("claims no project when there is none", () => {
    expect(workLine({ ...contents, projects: [] })).toBe("You work with OpenCode.");
  });
});
