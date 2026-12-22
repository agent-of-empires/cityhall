import clsx from "clsx";
import { createContext, useContext, useEffect, useState, type ReactNode } from "react";
import { api } from "../lib/api";
import { applyBranding, ATTRIBUTION_URL, DEFAULT_BRANDING, type Branding } from "../lib/branding";

const BrandingContext = createContext<Branding>(DEFAULT_BRANDING);

export function useBranding(): Branding {
  return useContext(BrandingContext);
}

/** Loads branding once per page load and applies its theme to the document.
 *  `initial` skips the fetch (and the effect's document access) in tests. */
export function BrandingProvider({ children, initial }: { children: ReactNode; initial?: Branding }) {
  const [branding, setBranding] = useState<Branding>(initial ?? DEFAULT_BRANDING);

  useEffect(() => {
    if (initial) return;
    let cancelled = false;
    api
      .branding()
      .then((next) => {
        if (!cancelled) setBranding(next);
      })
      .catch(() => {
        // Keep the stock branding when the endpoint is unreachable.
      });
    return () => {
      cancelled = true;
    };
  }, [initial]);

  useEffect(() => {
    applyBranding(branding);
  }, [branding]);

  return <BrandingContext.Provider value={branding}>{children}</BrandingContext.Provider>;
}

/** Logo + product wordmark, with an optional suffix such as " setup". */
export function BrandMark({
  suffix = "",
  className,
  imgClassName = "h-[21px] w-auto max-w-[150px] object-contain",
  textClassName = "text-base font-semibold text-text-bright",
}: {
  suffix?: string;
  className?: string;
  imgClassName?: string;
  textClassName?: string;
}) {
  const branding = useBranding();
  return (
    <div className={clsx("flex min-w-0 items-center gap-2.5", className)}>
      <img
        src={branding.logo_url}
        alt=""
        crossOrigin="anonymous"
        referrerPolicy="no-referrer"
        className={clsx("min-w-0", imgClassName)}
      />
      <span className={clsx("min-w-0 truncate", textClassName)}>{branding.name + suffix}</span>
    </div>
  );
}

/** Operator support link and the default "Built with City Hall" attribution. */
export function BrandingFooter({ className }: { className?: string }) {
  const branding = useBranding();
  if (!branding.show_attribution && !branding.support_url) return null;
  return (
    <div className={clsx("flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-text-hint", className)}>
      {branding.support_url && (
        <a href={branding.support_url} target="_blank" rel="noreferrer" className="hover:text-text">
          Support
        </a>
      )}
      {branding.show_attribution && (
        <a href={ATTRIBUTION_URL} target="_blank" rel="noreferrer" className="hover:text-text">
          Built with City Hall
        </a>
      )}
    </div>
  );
}
