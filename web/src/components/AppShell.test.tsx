import { renderToStaticMarkup } from "react-dom/server";
import { MemoryRouter } from "react-router-dom";
import { describe, expect, it } from "vitest";
import type { Me } from "../lib/api";
import { AppShell } from "./AppShell";

function shell(permissions: string[], path: string) {
  const me = { id: 1, username: "nina", permissions } as unknown as Me;
  return renderToStaticMarkup(
    <MemoryRouter initialEntries={[path]}>
      <AppShell me={me} onLogout={async () => {}} />
    </MemoryRouter>,
  );
}

describe("AppShell", () => {
  it("names the phone menu button and starts with the menu closed", () => {
    const markup = shell(["users.read"], "/users");
    expect(markup).toContain('aria-label="Open menu"');
    expect(markup).toContain('aria-expanded="false"');
    expect(markup).not.toContain('role="dialog"');
  });

  it("marks the current page and opens its sub-menu", () => {
    const markup = shell(["settings.read", "users.read"], "/settings/email");
    expect(markup).toMatch(/aria-current="page"[^>]*href="\/settings\/email"/);
    expect(shell(["settings.read", "users.read"], "/users")).not.toContain("/settings/email");
  });

  it("lists only what the role may open", () => {
    const markup = shell(["workspaces.use"], "/workspaces");
    expect(markup).toContain("My workspace");
    expect(markup).not.toContain("/users");
  });
});
