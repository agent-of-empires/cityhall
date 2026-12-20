import { useState, type ReactNode } from "react";
import { ChevronRight, Plus } from "lucide-react";
import { ApiError } from "../lib/api";
import { Card } from "./ui";

export const message = (e: unknown) => (e instanceof ApiError ? e.message : "could not save the change");

/** A titled card whose children are its rows. */
export function Section({ title, help, children }: { title: string; help: string; children: ReactNode }) {
  return (
    <section className="mt-6" aria-label={title}>
      <h2 className="text-sm font-semibold text-text-bright max-md:text-base">{title}</h2>
      <p className="mt-1 mb-2 text-[13px] text-text-dim">{help}</p>
      <Card className="flex flex-col divide-y divide-border-soft py-1! [&>*]:py-3">{children}</Card>
    </section>
  );
}

export function RowButton({
  title,
  detail,
  disabled,
  onClick,
}: {
  title: string;
  detail: string;
  disabled?: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onClick}
      className="group flex w-full items-center gap-3 rounded-md text-left focus-visible:ring-2 focus-visible:ring-accent-hover focus-visible:outline-none"
    >
      <span className="min-w-0 flex-1">
        <span className="block text-sm wrap-anywhere text-text-bright">{title}</span>
        <span className="block text-[13px] wrap-anywhere text-text-dim">{detail}</span>
      </span>
      {!disabled && <ChevronRight size={18} className="shrink-0 text-text-hint group-hover:text-text" aria-hidden />}
    </button>
  );
}

/** The last row of a list, which adds to it. */
export function AddRow({ onClick, children }: { onClick: () => void; children: ReactNode }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="flex min-h-11 w-full items-center gap-2 rounded-md text-sm font-medium text-text-dim hover:text-text focus-visible:ring-2 focus-visible:ring-accent-hover focus-visible:outline-none"
    >
      <Plus size={16} />
      {children}
    </button>
  );
}

/** Busy and error state of a dialog whose save closes it. */
export function useDialogSave() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function run(action: () => Promise<void>, fallback?: string) {
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (e) {
      setError(fallback ?? message(e));
    } finally {
      setBusy(false);
    }
  }
  return { busy, error, run };
}
