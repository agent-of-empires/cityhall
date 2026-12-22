/** Operator branding served by `GET /api/branding`. */
export interface Branding {
  name: string;
  logo_url: string;
  accent_color: string;
  accent_hover_color: string;
  accent_bright_color: string;
  support_url: string | null;
  show_attribution: boolean;
}

/** Stock CityHall branding; also the fallback if the config request fails. */
export const DEFAULT_BRANDING: Branding = {
  name: "CityHall",
  logo_url: "/logo.svg",
  accent_color: "#d08609",
  accent_hover_color: "#f59e0b",
  accent_bright_color: "#f7b13c",
  support_url: null,
  show_attribution: true,
};

export const ATTRIBUTION_URL = "https://github.com/agent-of-empires/cityhall";

/** Applies the configured title and accent palette to the live document. */
export function applyBranding(branding: Branding, doc: Document = document): void {
  doc.title = branding.name;
  const style = doc.documentElement.style;
  style.setProperty("--color-accent", branding.accent_color);
  style.setProperty("--color-accent-hover", branding.accent_hover_color);
  style.setProperty("--color-accent-bright", branding.accent_bright_color);
  style.setProperty("--color-accent-soft", `color-mix(in srgb, ${branding.accent_color} 15%, transparent)`);
  style.setProperty("--color-link", branding.accent_bright_color);
  style.setProperty("--color-on-accent", contrastText(branding.accent_color));
}

/** Picks black or white text for legible contrast on an accent-colored fill. */
export function contrastText(hex: string): "#000000" | "#ffffff" {
  const match = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(hex.trim());
  if (!match) return "#000000";
  const raw = match[1].length === 3 ? [...match[1]].map((c) => c + c).join("") : match[1];
  const channels = [0, 2, 4].map((i) => {
    const value = parseInt(raw.slice(i, i + 2), 16) / 255;
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  });
  const luminance = 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2];
  // WCAG crossover: above ~0.179 luminance, black has the higher contrast.
  return luminance > 0.179 ? "#000000" : "#ffffff";
}
