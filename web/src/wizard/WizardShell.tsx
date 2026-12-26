import { useCallback, useEffect, useRef, useState } from "react";
import { Link, Outlet, useLocation, useNavigate, useParams } from "react-router-dom";
import { ArrowLeft, Lock, Trash2 } from "lucide-react";
import { ApiError } from "../api/client";
import { createMigration, deleteMigration, getMigration } from "../api/migrations";
import { listProviders } from "../api/providers";
import type { Migration, ProviderCapability } from "../api/types";
import { ErrorAlert } from "../components/ErrorAlert";
import { errorAlertProps } from "../components/states/fromApiError";
import { Skeleton } from "../components/states/Skeleton";
import { Button } from "../components/ui/button";
import { useAction } from "../lib/useAction";
import { useTitle } from "../lib/useTitle";
import { isOpen } from "./ResumeStep";
import { Stepper } from "./Stepper";
import { STEPS, stepsFor } from "./steps";
import type { Wizard } from "./useWizard";

export function NewMigrationRedirect() {
  const navigate = useNavigate();
  const { run, error } = useAction();
  useEffect(() => {
    void run(createMigration, (m) => navigate(`/migrations/${m.id}/mode`, { replace: true }));
  }, [run, navigate]);
  if (error) return <ErrorAlert {...errorAlertProps(error)} />;
  return <div role="status" aria-label="Creating migration" className="h-24 animate-pulse rounded bg-surface-2" />;
}

/** Each job has a shell of its own, so nothing of the job before is shown or clicked. */
export function WizardShell() {
  const { id = "" } = useParams();
  return <JobShell key={id} id={id} />;
}

function JobShell({ id }: { id: string }) {
  const { key: visit, pathname } = useLocation();
  const navigate = useNavigate();
  const [fetched, setFetched] = useState<{ migration: Migration; visit: string } | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [providers, setProviders] = useState<ProviderCapability[] | null>(null);
  const [providersError, setProvidersError] = useState<unknown>(null);
  const [attempt, setAttempt] = useState(0);
  /** How many jobs came from an answer to a change. */
  const changes = useRef(0);
  const [confirmReset, setConfirmReset] = useState(false);
  const discard = useAction();
  const page = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let active = true;
    const before = changes.current;
    void getMigration(id)
      .then((migration) => {
        if (!active) return;
        // An answer to a change that came during this read is newer.
        const isOld = changes.current !== before;
        setFetched((last) => ({ migration: isOld && last ? last.migration : migration, visit }));
        setError(null);
      })
      .catch((e: unknown) => { if (active) setError(e); }); // 401 redirects globally; show anything else
    return () => { active = false; };
  }, [id, visit, attempt]); // re-fetch on each step so children see fresh server state

  useEffect(() => {
    let active = true;
    void listProviders()
      .then((all) => { if (active) setProviders(all); })
      .catch((e: unknown) => { if (active) setProvidersError(e); });
    return () => { active = false; };
  }, [attempt]);

  const setMigration = useCallback((migration: Migration) => {
    changes.current += 1;
    setFetched((last) => ({ migration, visit: last?.visit ?? "" }));
  }, []);

  // Between two steps the old answer stays on the page. A step that took its first values from it would show them for good.
  const isFresh = fetched?.visit === visit;
  const needsProviders = /\/(from-to|scope)\/?$/.test(pathname);
  const isDrawn = !error && isFresh && (!needsProviders || providers !== null);
  const isLocked = isDrawn && takesNoChange(fetched.migration, pathname);

  // The button that led here is gone, or the lock closed the fields, and the focus went with them.
  useEffect(() => {
    const top = isDrawn ? page.current?.querySelector<HTMLElement>("[data-lock], h2") : null;
    if (!top) return;
    top.tabIndex = -1;
    top.focus();
  }, [isDrawn, isLocked, visit]);

  function retry() {
    page.current?.focus();
    setError(null);
    setProvidersError(null);
    setAttempt((n) => n + 1);
  }

  const here = STEPS.find((s) => pathname.endsWith(`/${s.path}`));
  // The run page names its job there. Not before the job is read: the frame around sets its own title at the start.
  useTitle(fetched && here?.key !== "run" ? here?.label : undefined);

  const failed = error ?? (needsProviders && !providers ? providersError : null);
  const isUnknown = failed instanceof ApiError && failed.status === 404;
  const step = failed ? (
    <ErrorAlert {...(isUnknown ? { message: "This migration does not exist or belongs to someone else." } : errorAlertProps(failed))}>
      {isUnknown
        ? <Link to="/" className="text-accent-hover underline">Go to your migrations</Link>
        : <Button type="button" variant="outline" size="sm" onClick={retry}>Try again</Button>}
    </ErrorAlert>
  ) : isDrawn && fetched ? (
    <Step job={fetched.migration} isLocked={isLocked} context={{ migration: fetched.migration, setMigration, providers: providers ?? [] }} />
  ) : <Skeleton label="Loading" />;

  if (error || !fetched) return <div ref={page} tabIndex={-1} className="mx-auto max-w-[760px] outline-none!">{step}</div>;

  // Mode-derived step set + label flow through the Stepper.
  const { mode, wizardStep } = fetched.migration;
  const steps = stepsFor(mode);

  // The server's wizardStep no longer maps onto step indexes (the prepended mode step shifts every
  // index, and reconcile drops Review) — highlight the step for the route the user is actually on,
  // and let wizardStep only bound how far ahead the stepper allows jumping.
  const routeIdx = steps.findIndex((s) => pathname.endsWith(`/${s.path}`));
  const current = routeIdx >= 0 ? routeIdx : 0;
  const back = current > 0 && steps[current].key !== "run" ? steps[current - 1] : null;
  const isCopied = !isOpen(fetched.migration) && fetched.migration.status !== "PreFlight";
  const maxReached = Math.max(current, Math.min(wizardStep, steps.length - 1));

  return (
    <div className="mx-auto max-w-[760px]">
      <Stepper current={current} maxReached={maxReached} migrationId={id} steps={steps} mode={mode} />
      <div ref={page} tabIndex={-1} className="outline-none! [&_h2]:outline-none! [&_[data-lock]]:outline-none!">{step}</div>
      {back || !isCopied ? (
        <div className="mt-10 border-t border-border pt-4">
          <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-sm">
            {back ? (
              <Link to={`/migrations/${id}/${back.path}`} className="inline-flex min-h-6 items-center gap-1.5 text-fg-muted hover:text-fg">
                <ArrowLeft size={14} aria-hidden />
                Back
              </Link>
            ) : null}
            {isCopied ? null : (
              <button
                type="button"
                className={`ml-auto inline-flex min-h-6 items-center gap-1.5 transition-colors ${confirmReset ? "text-error" : "text-fg-muted hover:text-fg"}`}
                aria-disabled={discard.busy}
                onKeyDown={(event) => { if (event.repeat && event.key === "Enter") event.preventDefault(); }} // a held Enter clicks again and again
                onClick={(event) => {
                  if (event.detail > 1) return; // the rest of a double click is no second decision
                  if (!confirmReset) return setConfirmReset(true);
                  void discard.run(() => deleteMigration(id), () => navigate("/"));
                }}
              >
                <Trash2 size={14} aria-hidden />
                {discard.busy ? "Discarding…" : confirmReset ? "Click again to discard" : "Discard this migration"}
              </button>
            )}
          </div>
          {discard.error ? <div className="mt-3"><ErrorAlert {...errorAlertProps(discard.error)} /></div> : null}
        </div>
      ) : null}
    </div>
  );
}

const takesNoChange = (job: Migration, pathname: string) =>
  !isOpen(job) && /\/(mode|from-to|connect\/from|connect\/to|scope)\/?$/.test(pathname);

/** A job that takes no change shows its settings, but locked. */
function Step({ job, isLocked, context }: { job: Migration; isLocked: boolean; context: Wizard }) {
  if (!isLocked) return <Outlet context={context} />;
  return (
    <div className="space-y-6">
      <p data-lock className="flex items-start gap-2 rounded-[var(--radius)] border border-border bg-surface p-3 text-sm">
        <Lock size={16} aria-hidden className="mt-0.5 shrink-0 text-fg-muted" />
        <span>
          {job.status === "PreFlight"
            ? "The folders are being scanned. You can change the settings when the scan has ended."
            : `${job.status === "Cancelled" && !job.startedAt
              ? "This migration was cancelled."
              : "This migration has started, so its settings cannot be changed."} For other settings, make a new migration.`}{" "}
          <Link to={`/migrations/${job.id}`} className="text-accent-hover underline">See where it is now</Link>
        </span>
      </p>
      <fieldset disabled className="min-w-0 [&_button]:hidden"><Outlet context={context} /></fieldset>
    </div>
  );
}
