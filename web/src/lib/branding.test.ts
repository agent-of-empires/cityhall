import { describe, expect, it } from "vitest";
import { applyBranding, contrastText, type Branding } from "./branding";

describe("applyBranding", () => {
  const branding: Branding = {
    name: "Odin",
    logo_url: "/odin.svg",
    accent_color: "#0d9488",
    accent_hover_color: "#14b8a6",
    accent_bright_color: "#5eead4",
    font_family: "Mozilla Text",
    font_url: "/fonts/text.woff2",
    heading_font_family: "Mozilla Headline",
    heading_font_url: "/fonts/headline.woff2",
    support_url: null,
    show_attribution: false,
  };

  it("sets the document title and accent CSS variables", () => {
    const props = new Map<string, string>();
    const doc = {
      title: "CityHall",
      documentElement: {
        style: {
          setProperty: (key: string, value: string) => props.set(key, value),
        },
      },
    } as unknown as Document;

    applyBranding(branding, doc);

    expect(doc.title).toBe("Odin");
    expect(props.get("--color-accent")).toBe("#0d9488");
    expect(props.get("--color-accent-hover")).toBe("#14b8a6");
    expect(props.get("--color-accent-bright")).toBe("#5eead4");
    expect(props.get("--color-link")).toBe("#5eead4");
    expect(props.get("--color-accent-soft")).toContain("#0d9488");
    expect(props.get("--color-on-accent-hover")).toBe(contrastText("#14b8a6"));
    expect(props.get("--font-sans")).toContain('"Mozilla Text"');
    expect(props.get("--font-heading")).toContain('"Mozilla Headline"');
  });

  it("picks primary-button hover text contrast separately from the normal accent", () => {
    const props = new Map<string, string>();
    const doc = {
      title: "CityHall",
      documentElement: {
        style: { setProperty: (key: string, value: string) => props.set(key, value) },
      },
    } as unknown as Document;

    applyBranding({ ...branding, accent_color: "#0d1b2a", accent_hover_color: "#f59e0b" }, doc);

    expect(props.get("--color-on-accent")).toBe("#ffffff");
    expect(props.get("--color-on-accent-hover")).toBe("#000000");
  });

  it("injects @font-face rules for configured web fonts", () => {
    const props = new Map<string, string>();
    const state: { appended: { id: string; textContent: string } | null } = { appended: null };
    const doc = {
      title: "",
      documentElement: {
        style: { setProperty: (key: string, value: string) => props.set(key, value) },
      },
      getElementById: () => null,
      createElement: () => ({ id: "", textContent: "", remove: () => {} }),
      head: {
        appendChild: (node: { id: string; textContent: string }) => {
          state.appended = node;
          return node;
        },
      },
    } as unknown as Document;

    applyBranding(branding, doc);

    expect(state.appended?.id).toBe("cityhall-brand-fonts");
    expect(state.appended?.textContent).toContain(
      '@font-face{font-family:"Mozilla Text";font-weight:100 900;font-style:normal;src:url("/fonts/text.woff2");font-display:swap;}',
    );
    expect(state.appended?.textContent).toContain(
      '@font-face{font-family:"Mozilla Headline";font-weight:100 900;font-style:normal;src:url("/fonts/headline.woff2");font-display:swap;}',
    );
  });

  it("registers only one face when heading and body share a family name", () => {
    const props = new Map<string, string>();
    const state: { appended: { id: string; textContent: string } | null } = { appended: null };
    const doc = {
      title: "",
      documentElement: {
        style: { setProperty: (key: string, value: string) => props.set(key, value) },
      },
      getElementById: () => null,
      createElement: () => ({ id: "", textContent: "", remove: () => {} }),
      head: {
        appendChild: (node: { id: string; textContent: string }) => {
          state.appended = node;
          return node;
        },
      },
    } as unknown as Document;

    applyBranding({ ...branding, heading_font_family: branding.font_family }, doc);

    expect(state.appended?.textContent).toContain('src:url("/fonts/text.woff2")');
    expect(state.appended?.textContent).not.toContain("/fonts/headline.woff2");
  });

  it("picks a legible text color for accent fills", () => {
    expect(contrastText("#d08609")).toBe("#000000");
    expect(contrastText("#0d1b2a")).toBe("#ffffff");
  });
});
