import { AlertTriangle, ChevronRight } from "lucide-react";
import { useState, type ReactNode } from "react";
import type { Explained } from "../api/types";

export interface ErrorAlertProps {
  message: ReactNode;
  /** What is wrong with each field that the page does not mark itself, by its name in the request. */
  fields?: Record<string, string[]>;
  technicalDetail?: string | null;
  traceId?: string | null;
  /** What to do next, below the message. */
  children?: ReactNode;
  /** It was there from the start, so nobody has to be interrupted for it. */
  isQuiet?: boolean;
}

/** A part that is closed at first. */
export function Disclosure({ label, children }: { label: string; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  return (
    <div>
      <button
        type="button"
        onClick={() => setOpen((o) => !o)}
        className="inline-flex min-h-6 items-center gap-1 text-fg-muted hover:text-fg"
        aria-expanded={open}
      >
        <ChevronRight size={13} aria-hidden className={`transition-transform ${open ? "rotate-90" : ""}`} />
        {label}
      </button>
      {open ? children : null}
    </div>
  );
}

export function ErrorAlert({ message, fields = {}, technicalDetail, traceId, children, isQuiet }: ErrorAlertProps) {
  const reasons = Object.entries(fields).flatMap(([name, texts]) => {
    if (name === "pairs") return texts; // each says itself which row it is about
    const words = name.replace(/^.*\./, "").replace(/[A-Z]/g, " $&").toLowerCase();
    return texts.map((text) => `${words}: ${text}`);
  });
  const hasTech = Boolean(technicalDetail || traceId);
  return (
    <div role={isQuiet ? undefined : "alert"} tabIndex={-1} className="rounded-[6px] border border-[color:var(--throttled-line)] bg-[color:var(--throttled-bg)] p-3 text-sm">
      <div className="flex items-start gap-2">
        <AlertTriangle size={16} className="mt-0.5 shrink-0 text-throttled" aria-hidden />
        <div className="min-w-0 space-y-1 [overflow-wrap:anywhere]">
          <p className="text-fg">{message}</p>
          {reasons.length ? (
            <ul className="list-disc space-y-0.5 pl-4 text-fg">
              {reasons.map((reason, i) => <li key={i} className="first-letter:uppercase">{reason}</li>)}
            </ul>
          ) : null}
          {children}
          {hasTech ? (
            <Disclosure label="Technical details">
              <pre className="mono mt-1 whitespace-pre-wrap rounded bg-surface-2 p-2 text-fg">
                {technicalDetail}
                {traceId ? `\ntrace: ${traceId}` : ""}
              </pre>
            </Disclosure>
          ) : null}
        </div>
      </div>
    </div>
  );
}

export const HelpLink = ({ href, children }: { href: string; children: ReactNode }) => (
  <a href={href} target="_blank" rel="noreferrer" className="inline-block py-0.5 text-sm text-accent-hover underline">{children} (new tab)</a>
);

/** What a mail server refused, and what to do about it. `guide` when the server names no page for it. `advice`: what the page itself adds to the advice. */
export function ExplainedAlert({ error, guide, advice, children, isQuiet }: { error: Explained; guide?: string; advice?: ReactNode } & Pick<ErrorAlertProps, "children" | "isQuiet">) {
  const href = error.helpUrl ?? guide;
  return (
    <ErrorAlert message={error.diagnosis} technicalDetail={`${error.code} ${error.detail}`} isQuiet={isQuiet}>
      {error.suggestion ? <p>{error.suggestion}</p> : null}
      {advice}
      {href ? <HelpLink href={href}>Read the guide</HelpLink> : null}
      {children}
    </ErrorAlert>
  );
}
