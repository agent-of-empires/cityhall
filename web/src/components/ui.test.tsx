import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { Modal, ValueCell } from "./ui";

// Modal reads the focused element as it renders, and these tests run without a DOM.
vi.stubGlobal("document", { activeElement: null });

describe("Modal", () => {
  it("is named by its title", () => {
    const markup = renderToStaticMarkup(<Modal title="New user">body</Modal>);
    const id = /aria-labelledby="([^"]+)"/.exec(markup)?.[1];
    expect(markup).toContain('role="dialog" aria-modal="true"');
    expect(markup).toMatch(new RegExp(`<h2 id="${id}"[^>]*>New user</h2>`));
  });

  it("offers Close only when it can be closed", () => {
    expect(renderToStaticMarkup(<Modal title="Tour">body</Modal>)).not.toContain('aria-label="Close"');
    expect(
      renderToStaticMarkup(
        <Modal title="New user" onClose={() => {}}>
          body
        </Modal>,
      ),
    ).toContain('aria-label="Close"');
  });
});

describe("ValueCell", () => {
  const cell = (value: string) => renderToStaticMarkup(<ValueCell label="Last active" value={value} />);

  it("leaves out an empty value, on a phone only", () => {
    expect(cell("-")).toMatch(/max-md:hidden.*>-<\/td>/);
  });

  it("keeps a zero, which is an answer", () => {
    expect(cell("0")).not.toContain("max-md:hidden");
  });
});
