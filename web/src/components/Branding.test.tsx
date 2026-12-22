import type { ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { MemoryRouter } from "react-router-dom";
import { describe, expect, it } from "vitest";
import type { Me } from "../lib/api";
import type { Branding } from "../lib/branding";
import { AppShell } from "./AppShell";
import { AuthCard } from "./AuthCard";
import { BrandingFooter, BrandingProvider, BrandMark } from "./Branding";

const custom: Branding = {
  name: "Odin",
  logo_url: "https://cdn.example.test/odin.svg",
  accent_color: "#0d9488",
  accent_hover_color: "#14b8a6",
  accent_bright_color: "#5eead4",
  font_family: "Mozilla Text",
  font_url: "https://cdn.example.test/text.woff2",
  heading_font_family: "Mozilla Headline",
  heading_font_url: "https://cdn.example.test/headline.woff2",
  support_url: "https://help.example.test",
  show_attribution: true,
};

function withBranding(branding: Branding, node: ReactNode) {
  return renderToStaticMarkup(<BrandingProvider initial={branding}>{node}</BrandingProvider>);
}

describe("Branding", () => {
  it("defaults to the CityHall wordmark and attribution", () => {
    const markup = withBranding(
      {
        name: "CityHall",
        logo_url: "/logo.svg",
        accent_color: "#d08609",
        accent_hover_color: "#f59e0b",
        accent_bright_color: "#f7b13c",
        font_family: "Geist Sans",
        font_url: null,
        heading_font_family: "Geist Sans",
        heading_font_url: null,
        support_url: null,
        show_attribution: true,
      },
      <BrandMark />,
    );
    expect(markup).toContain("CityHall");
    expect(markup).toContain('src="/logo.svg"');
  });

  it("renders the operator name and logo", () => {
    const markup = withBranding(custom, <BrandMark suffix=" setup" />);
    expect(markup).toContain("Odin setup");
    expect(markup).toContain('src="https://cdn.example.test/odin.svg"');
    expect(markup).toContain('crossorigin="anonymous"');
    expect(markup).toContain('referrerPolicy="no-referrer"');
    expect(markup).toContain("min-w-0 truncate");
    expect(markup).not.toContain("CityHall");
  });

  it("shows support and attribution links by default", () => {
    const markup = withBranding(custom, <BrandingFooter />);
    expect(markup).toContain('href="https://help.example.test"');
    expect(markup).toContain("Built with City Hall");
  });

  it("lets white-label deployments hide attribution while keeping support", () => {
    const markup = withBranding({ ...custom, show_attribution: false }, <BrandingFooter />);
    expect(markup).not.toContain("Built with City Hall");
    expect(markup).toContain('href="https://help.example.test"');
  });

  it("renders custom branding in the auth card", () => {
    const markup = withBranding(
      custom,
      <AuthCard>
        <p>Sign in</p>
      </AuthCard>,
    );
    expect(markup).toContain("Odin");
    expect(markup).toContain('src="https://cdn.example.test/odin.svg"');
    expect(markup).toContain("Built with City Hall");
  });

  it("renders custom branding in the app sidebar", () => {
    const me = { id: 1, username: "nina", permissions: ["users.read"] } as unknown as Me;
    const markup = withBranding(
      custom,
      <MemoryRouter initialEntries={["/users"]}>
        <AppShell me={me} onLogout={async () => {}} />
      </MemoryRouter>,
    );
    expect(markup).toContain("Odin");
    expect(markup).toContain('src="https://cdn.example.test/odin.svg"');
    expect(markup).toContain("Built with City Hall");
  });
});
