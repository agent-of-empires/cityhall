import { describe, expect, it } from "vitest";
import { applyBranding, contrastText, type Branding } from "./branding";

describe("applyBranding", () => {
  const branding: Branding = {
    name: "Odin",
    logo_url: "/odin.svg",
    accent_color: "#0d9488",
    accent_hover_color: "#14b8a6",
    accent_bright_color: "#5eead4",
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
  });

  it("picks a legible text color for accent fills", () => {
    expect(contrastText("#d08609")).toBe("#000000");
    expect(contrastText("#0d1b2a")).toBe("#ffffff");
  });
});
