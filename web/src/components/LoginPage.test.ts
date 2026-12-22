import { describe, expect, it } from "vitest";
import { ssoButtonLabel } from "./LoginPage";

describe("ssoButtonLabel", () => {
  it("uses a generic label for the stock product name", () => {
    expect(ssoButtonLabel("CityHall")).toBe("Continue with SSO");
  });

  it("names a white-label provider", () => {
    expect(ssoButtonLabel("Odin")).toBe("Continue with Odin SSO");
  });
});
