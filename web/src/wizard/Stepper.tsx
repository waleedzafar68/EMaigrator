import { Link } from "react-router-dom";
import { Check } from "lucide-react";
import { STEPS, type WizardStepDef } from "./steps";
import type { MigrationMode } from "../api/types";

export function canAdvanceTo(target: number, maxReached: number): boolean {
  return target <= maxReached + 1;
}

const MODE_LABEL: Record<MigrationMode, string> = {
  migrate: "Copy",
  reconcile: "Check and repair",
};

export function Stepper({
  current,
  maxReached,
  migrationId,
  steps = STEPS,
  mode,
}: {
  current: number;
  maxReached: number;
  migrationId: string;
  steps?: WizardStepDef[];
  mode?: MigrationMode;
}) {
  return (
    <div className="isolate mb-10">
      {mode && current > 0 ? (
        <p className="mb-3 text-xs font-medium uppercase tracking-wide text-fg-muted">{MODE_LABEL[mode]}</p>
      ) : null}
      <ol className="flex" aria-label="Migration steps">
      {steps.map((s, i) => {
        const done = i < current;
        const isCurrent = i === current;
        const reachable = i <= maxReached;

        const circle = (
          <span
            aria-hidden
            className={[
              "flex h-7 w-7 shrink-0 items-center justify-center rounded-full border text-xs font-medium transition-colors max-sm:size-5 max-sm:text-[0.6875rem]",
              done
                ? "border-accent bg-accent text-accent-fg"
                : isCurrent
                  ? "border-2 border-accent bg-accent-subtle text-accent-hover"
                  : reachable
                    ? "border-border bg-surface text-fg-muted"
                    : "border-border bg-surface text-fg-subtle",
            ].join(" ")}
          >
            {done ? <Check size={14} className="max-sm:size-3" /> : i + 1}
          </span>
        );

        const label = (
          <span
            className={[
              "text-center text-xs leading-tight transition-colors max-sm:sr-only",
              isCurrent ? "font-medium text-fg" : "text-fg-muted",
            ].join(" ")}
          >
            {s.label}
          </span>
        );

        const inner = (
          <>
            {circle}
            {label}
          </>
        );

        return (
          <li key={s.key} className="relative flex flex-1 flex-col items-center">
            {i > 0 ? (
              <span
                aria-hidden
                className={`absolute top-[13px] right-[50%] max-sm:top-[11px] left-[-50%] h-0.5 ${i <= current ? "bg-accent" : "bg-border"}`}
              />
            ) : null}
            {reachable && !isCurrent ? (
              <Link
                to={`/migrations/${migrationId}/${s.path}`}
                className="relative z-10 flex flex-col items-center gap-2 rounded-md px-1 hover:underline max-sm:py-0.5"
              >
                {inner}
              </Link>
            ) : (
              <div
                aria-current={isCurrent ? "step" : undefined}
                aria-disabled={!reachable ? "true" : undefined}
                className="relative z-10 flex flex-col items-center gap-2 px-1 max-sm:py-0.5"
              >
                {inner}
              </div>
            )}
          </li>
        );
      })}
      </ol>
      <p aria-hidden className="mt-2 text-center text-xs font-medium sm:hidden">
        Step {current + 1} of {steps.length}: {steps[current].label}
      </p>
    </div>
  );
}
