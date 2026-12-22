import clsx from "clsx";
import { Check, ChevronDown, X } from "lucide-react";
import { useEffect, useId, useRef } from "react";
import type {
  ButtonHTMLAttributes,
  InputHTMLAttributes,
  ReactNode,
  RefObject,
  SelectHTMLAttributes,
  TextareaHTMLAttributes,
} from "react";

/* The controls, cards and dialogs below follow aoe's surfaces (web/src/lib/surfaces.ts
   there). On a phone they grow to 44px tap targets and 16px inputs; iOS zooms the
   page into any field with smaller text. */

type ButtonVariant = "default" | "primary" | "danger" | "ghost" | "text";

/** A button's look, for a link that acts as one. */
export function buttonClass(variant: ButtonVariant = "default") {
  return clsx(
    "inline-flex h-9 items-center justify-center gap-1.5 rounded-lg border px-4 text-sm font-medium transition-colors max-md:h-11 max-md:text-[15px]",
    "focus-visible:ring-2 focus-visible:ring-accent-hover focus-visible:outline-none",
    "disabled:cursor-not-allowed disabled:opacity-40",
    {
      "border-border/70 bg-surface-raised text-text hover:bg-surface-hover": variant === "default",
      "border-transparent bg-accent font-semibold text-on-accent hover:bg-accent-hover hover:text-on-accent-hover":
        variant === "primary",
      "border-error/30 bg-error/10 text-error hover:bg-error/20": variant === "danger",
      "border-transparent bg-transparent text-text-dim hover:bg-surface-hover hover:text-text": variant === "ghost",
      "h-auto border-none bg-transparent px-1 text-link hover:text-accent-hover": variant === "text",
    },
  );
}

export function Button({
  className,
  variant,
  ...props
}: ButtonHTMLAttributes<HTMLButtonElement> & { variant?: ButtonVariant }) {
  return <button className={clsx(buttonClass(variant), className)} {...props} />;
}

/** Square, borderless button for a lone icon (close, chevron, inline action). */
export function IconButton({ className, ...props }: ButtonHTMLAttributes<HTMLButtonElement>) {
  return (
    <button
      className={clsx(
        "inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-lg text-text-dim transition-colors max-md:h-11 max-md:w-11",
        "hover:bg-surface-hover hover:text-text",
        "focus-visible:ring-2 focus-visible:ring-accent/40 focus-visible:outline-none",
        "disabled:cursor-not-allowed disabled:opacity-50",
        className,
      )}
      {...props}
    />
  );
}

const fieldClass =
  "w-full rounded-lg border border-border-soft bg-surface-elevated px-3 py-2 text-sm text-text max-md:min-h-11 max-md:text-base placeholder:text-text-hint focus:border-accent focus:ring-2 focus:ring-accent-soft focus:outline-none disabled:cursor-not-allowed disabled:opacity-50";

export function Input({ className, ...props }: InputHTMLAttributes<HTMLInputElement>) {
  return <input className={clsx(fieldClass, className)} {...props} />;
}

export function Textarea({ className, ...props }: TextareaHTMLAttributes<HTMLTextAreaElement>) {
  return <textarea className={clsx(fieldClass, "resize-y", className)} {...props} />;
}

export function Select({ className, ...props }: SelectHTMLAttributes<HTMLSelectElement>) {
  return (
    <div className="relative">
      <select className={clsx(fieldClass, "appearance-none pr-8", className)} {...props} />
      <ChevronDown
        size={14}
        className="pointer-events-none absolute top-1/2 right-2.5 -translate-y-1/2 text-text-dim"
      />
    </div>
  );
}

export function Field({ label, help, children }: { label: string; help?: ReactNode; children: ReactNode }) {
  return (
    <label className="block space-y-1.5">
      <span className="block text-sm text-text max-md:text-[15px]">{label}</span>
      {children}
      {help && <p className="text-[13px] leading-relaxed text-text-hint">{help}</p>}
    </label>
  );
}

export function ErrorText({ children }: { children: ReactNode }) {
  return <p className="text-sm text-error">{children}</p>;
}

/** All-caps caption: card titles, table headers, groups in the menu. */
export function SectionLabel({ className, children }: { className?: string; children: ReactNode }) {
  return (
    <span className={clsx("block text-xs font-semibold tracking-[0.06em] text-text-hint uppercase", className)}>
      {children}
    </span>
  );
}

export function Card({ className, children }: { className?: string; children: ReactNode }) {
  return (
    <div className={clsx("rounded-card border border-border-soft bg-surface px-4 py-4 shadow-md md:px-5", className)}>
      {children}
    </div>
  );
}

export function Banner({
  className,
  tone = "neutral",
  children,
}: {
  className?: string;
  tone?: "neutral" | "warning" | "error";
  children: ReactNode;
}) {
  return (
    <div
      className={clsx(
        "rounded-lg border px-3.5 py-2.5 text-[13px]",
        {
          "border-border-soft bg-surface-elevated text-text-dim": tone === "neutral",
          "border-waiting/30 bg-waiting/10 text-waiting": tone === "warning",
          "border-error/30 bg-error/10 text-error": tone === "error",
        },
        className,
      )}
    >
      {children}
    </div>
  );
}

export function Tag({ className, accent, children }: { className?: string; accent?: boolean; children: ReactNode }) {
  return (
    <span
      className={clsx(
        "inline-block rounded-[3px] px-1.5 py-px font-mono text-[10px]",
        accent ? "bg-accent-soft text-accent-bright" : "bg-surface-elevated text-text-dim",
        className,
      )}
    >
      {children}
    </span>
  );
}

export function Kbd({ children }: { children: ReactNode }) {
  return (
    <kbd className="rounded-[3px] border border-border-soft bg-surface px-1.5 py-px font-mono text-[10.5px] text-text-dim">
      {children}
    </kbd>
  );
}

export type StatusTone = "running" | "waiting" | "idle" | "error";

export const STATUS_TONE_CLASS: Record<StatusTone, string> = {
  running: "text-running",
  waiting: "text-waiting",
  idle: "text-idle",
  error: "text-error",
};

/** Mono status line with a leading glyph, matching the TUI's status vocabulary. */
export function StatusText({
  tone,
  glyph,
  className,
  title,
  children,
}: {
  tone: StatusTone;
  glyph: string;
  className?: string;
  title?: string;
  children: ReactNode;
}) {
  return (
    <span
      title={title}
      className={clsx("inline-flex items-center gap-1.5 font-mono text-[12.5px]", STATUS_TONE_CLASS[tone], className)}
    >
      <span aria-hidden>{glyph}</span>
      {children}
    </span>
  );
}

export function Toggle({
  checked,
  onChange,
  label,
  disabled,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  label: string;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={clsx(
        "relative h-[22px] w-[38px] shrink-0 rounded-full transition-colors max-md:before:absolute max-md:before:-inset-[11px]",
        "focus-visible:ring-2 focus-visible:ring-accent/40 focus-visible:outline-none",
        "disabled:cursor-not-allowed disabled:opacity-50",
        checked ? "bg-accent" : "bg-border",
      )}
    >
      <span
        className={clsx(
          "absolute top-0.5 h-[18px] w-[18px] rounded-full bg-text-bright transition-[left]",
          checked ? "left-[18px]" : "left-0.5",
        )}
      />
    </button>
  );
}

export function Segmented<T extends string>({
  value,
  options,
  onChange,
  className,
}: {
  value: T;
  options: { value: T; label: string }[];
  onChange: (next: T) => void;
  className?: string;
}) {
  return (
    <div
      className={clsx("inline-flex gap-0.5 rounded-lg border border-border-soft bg-surface-elevated p-0.5", className)}
    >
      {options.map((option) => (
        <button
          key={option.value}
          type="button"
          aria-pressed={value === option.value}
          onClick={() => onChange(option.value)}
          className={clsx(
            "rounded-md px-3 py-[5px] text-[13px] transition-colors max-md:min-h-11 max-md:text-[15px]",
            "focus-visible:ring-2 focus-visible:ring-accent/40 focus-visible:outline-none",
            value === option.value ? "bg-accent font-medium text-on-accent" : "text-text-dim hover:text-text",
          )}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

export function Checkbox({
  checked,
  onChange,
  label,
  disabled,
  className,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  label?: ReactNode;
  disabled?: boolean;
  className?: string;
}) {
  return (
    <label
      className={clsx(
        "inline-flex cursor-pointer items-center gap-2 text-[13px] text-text max-md:min-h-11 max-md:text-[15px]",
        className,
      )}
    >
      <input
        type="checkbox"
        className="peer sr-only"
        checked={checked}
        disabled={disabled}
        onChange={(e) => onChange(e.target.checked)}
      />
      <span
        className={clsx(
          "inline-flex h-3.5 w-3.5 shrink-0 items-center max-md:h-5 max-md:w-5 justify-center rounded-[3px] border-[1.5px] text-accent transition-colors",
          "peer-focus-visible:ring-2 peer-focus-visible:ring-accent/40",
          checked ? "border-accent" : "border-border",
        )}
      >
        {checked && <Check size={11} strokeWidth={3} />}
      </span>
      {label}
    </label>
  );
}

/** Thin horizontal usage bar. `percent` is clamped, so callers can pass raw ratios. */
export function Meter({ percent, danger }: { percent: number; danger?: boolean }) {
  const clamped = Math.max(0, Math.min(100, percent));
  return (
    <div className="h-1.5 overflow-hidden rounded-full bg-surface-elevated">
      <div
        className={clsx("h-full rounded-full", danger && clamped > 90 ? "bg-error" : "bg-accent")}
        style={{ width: `${clamped}%` }}
      />
    </div>
  );
}

/**
 * Keyboard behaviour of everything that covers the page (dialogs, the phone
 * menu). `aria-modal` promises the rest of the page is inert, so focus has to
 * move in, stay in, and go back where it came from, and Escape dismisses when
 * there is an `onClose`. Without this, Tab walks the page behind an overlay
 * that already swallows the pointer.
 */
export function useModalFocus(panel: RefObject<HTMLElement | null>, onClose?: () => void) {
  /** Captured during render, which is the last moment the trigger still holds
   *  focus: React applies a child's `autoFocus` while committing, so reading
   *  this from an effect would return a field inside the dialog and restore
   *  focus to a node that no longer exists. */
  const trigger = useRef<HTMLElement | null>(null);
  if (trigger.current === null) trigger.current = document.activeElement as HTMLElement | null;

  useEffect(() => {
    if (!onClose) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  useEffect(() => {
    const previous = trigger.current;
    // Only when nothing inside has claimed it already, so a field with
    // `autoFocus` keeps the focus it asked for.
    if (panel.current && !panel.current.contains(document.activeElement)) {
      panel.current.focus();
    }

    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Tab" || !panel.current) return;
      const focusable = panel.current.querySelectorAll<HTMLElement>(
        'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])',
      );
      if (focusable.length === 0) {
        e.preventDefault();
        return;
      }
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      const active = document.activeElement;
      if (!e.shiftKey && (active === last || active === panel.current)) {
        e.preventDefault();
        first.focus();
      } else if (e.shiftKey && (active === first || active === panel.current)) {
        e.preventDefault();
        last.focus();
      }
    };

    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("keydown", onKey);
      // Restored a frame later: this cleanup runs after React has already
      // removed the panel, which resets focus to the body, and a focus() call
      // in the same flush does not survive that.
      requestAnimationFrame(() => {
        if (previous?.isConnected) previous.focus();
      });
    };
  }, [panel]);
}

/** The dim behind a dialog or the phone menu. */
export const backdropClass = "animate-fade-in fixed inset-0 z-50 flex bg-black/60";

export function Modal({
  title,
  onClose,
  footer,
  className,
  children,
}: {
  title: ReactNode;
  onClose?: () => void;
  footer?: ReactNode;
  className?: string;
  children: ReactNode;
}) {
  const panel = useRef<HTMLDivElement>(null);
  /** Only a press that started on the backdrop may dismiss: a `click` fires on
   *  the nearest ancestor of its press and release, so releasing a text
   *  selection outside the panel would otherwise discard a filled-in form. */
  const pressedBackdrop = useRef(false);
  const titleId = useId();
  useModalFocus(panel, onClose);

  return (
    <div
      className={clsx(backdropClass, "items-end md:items-center md:justify-center md:p-6")}
      onMouseDown={(e) => (pressedBackdrop.current = e.target === e.currentTarget)}
      onClick={(e) => {
        if (onClose && pressedBackdrop.current && e.target === e.currentTarget) onClose();
      }}
    >
      {/* Centered from md up, a bottom sheet on a phone. */}
      <div
        ref={panel}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        className={clsx(
          "animate-slide-up flex w-full flex-col overflow-hidden border-border-soft bg-surface shadow-2xl focus:outline-none",
          "max-md:max-h-[calc(100dvh-24px)] max-md:rounded-t-[28px] max-md:border-t max-md:pb-[env(safe-area-inset-bottom)]",
          "md:max-h-[calc(100dvh-48px)] md:max-w-[520px] md:rounded-2xl md:border",
          className,
        )}
      >
        <div className="mx-auto mt-2 h-1 w-9 shrink-0 rounded-full bg-border md:hidden" aria-hidden />
        <div className="flex min-h-12 shrink-0 items-center gap-2 px-4 pt-1 pb-1 md:px-5 md:pt-3">
          <h2 id={titleId} className="min-w-0 flex-1 text-base font-semibold text-text-bright md:text-[15px]">
            {title}
          </h2>
          {onClose && (
            <IconButton onClick={onClose} aria-label="Close">
              <X size={16} />
            </IconButton>
          )}
        </div>
        <div className="relative min-h-0 flex-1 overflow-y-auto px-4 py-4 md:px-5">{children}</div>
        {footer && (
          <div className="flex shrink-0 items-center justify-end gap-2 border-t border-border-soft px-4 py-3 max-md:[&_button]:flex-1 md:px-5">
            {footer}
          </div>
        )}
      </div>
    </div>
  );
}

/* Tables are plain markup plus these classes: one card shell, one header row,
   one body row. Cheaper than a component per cell, and pages keep their own
   column layout. On a phone each row becomes a block of wrapping cells with no
   header, so a cell whose value needs its column's name carries `data-label`. */
export const tableCardClass = "shrink-0 overflow-x-auto rounded-card border border-border-soft bg-surface shadow-md";
export const tableClass =
  "w-full text-sm max-md:block max-md:text-[15px] max-md:[&>tbody]:block max-md:[&>thead]:sr-only";
export const tableHeadClass =
  "border-b border-border-soft text-left text-xs font-semibold tracking-[0.06em] text-text-hint uppercase";
export const thClass = "px-3 first:pl-4 last:pr-4 py-2.5 font-semibold";
export const trClass =
  "border-b border-border-soft/60 transition-colors last:border-0 hover:bg-surface-hover max-md:flex max-md:flex-wrap max-md:items-center max-md:gap-x-4 max-md:gap-y-2 max-md:px-4 max-md:py-3";
export const tdClass =
  "max-w-full md:px-3 md:py-3 md:first:pl-4 md:last:pr-4 max-md:wrap-anywhere max-md:data-label:before:mr-1.5 max-md:data-label:before:text-text-hint max-md:data-label:before:content-[attr(data-label)]";
/** One plain value of a row, "-" when there is none. On a phone, where no column
 *  needs filling, an empty one is left out. */
export function ValueCell({
  label,
  value,
  title,
  className,
}: {
  label: string;
  value: string;
  title?: string;
  className?: string;
}) {
  return (
    <td
      data-label={label}
      title={title}
      className={clsx(tdClass, "text-text-dim", value === "-" && "max-md:hidden", className)}
    >
      {value}
    </td>
  );
}

/** A row's small text actions, tap-sized on a phone. */
export const rowActionClass = "max-md:min-h-11 max-md:min-w-11 max-md:text-[15px]";
