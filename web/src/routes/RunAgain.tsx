import { useId, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import { ApiError } from "../api/client";
import { getMigration, putConnection, reconcile, rerun } from "../api/migrations";
import type { ConnectionSide, ConnectionView, Migration, ProviderId } from "../api/types";
import { ErrorAlert, HelpLink } from "../components/ErrorAlert";
import { AreaField, Field, Form } from "../components/Field";
import { errorAlertProps } from "../components/states/fromApiError";
import { Button } from "../components/ui/button";
import { HELP } from "../lib/help";
import { useAction } from "../lib/useAction";
import { count } from "../wizard/format";
import { wayOut } from "../wizard/wayOut";

const SIDES: ConnectionSide[] = ["from", "to"];

/** The sides whose secret is gone. The server starts no run without it. */
export const missing = ({ connections }: Migration) => SIDES.filter((side) => connections[side] && !connections[side].hasSecret);

/** Each mailbox had a password of its own, and this page can ask for one only. */
export const needsNewJob = (job: Migration) =>
  (job.isBatch || job.mailboxCount > 1) && job.connections.from?.auth === "ImapBasic" && !job.connections.from.hasSecret;

export const SECRETS: Partial<Record<ProviderId, string>> = { graph: "client secret", gmail: "service account key" };

/** "The password and the client secret were" */
function secretsOf(connections: ConnectionView[]): string {
  const [first, second] = connections.map(({ provider }) => SECRETS[provider] ?? "password");
  return !second ? `The ${first} was` : first === second ? `The two ${first}s were` : `The ${first} and the ${second} were`;
}

const isUntested = (refused: unknown) => refused instanceof ApiError && refused.code === "CONNECTION_NOT_TESTED";

export interface RunAgainProps {
  job: Migration;
  action: "rerun" | "reconcile";
  label: string;
  /** The button that a person needs now. */
  isMain: boolean;
  /** The id of the sentence that says what the button does. */
  describedBy: string;
  /** The job as the server answered it here, newer than what the page has read. */
  onAnswer: (job: Migration) => void;
  /** The job is not as the page shows it. */
  onRefused: () => void;
}

/** One button that starts a new run of a job that has ended. It asks for the secrets that were deleted. */
export function RunAgain({ job, action, label, isMain, describedBy, onAnswer, onRefused }: RunAgainProps) {
  const navigate = useNavigate();
  const { run, busy, error } = useAction();
  const [isAsking, setIsAsking] = useState(false);
  const [filled, setFilled] = useState<Record<string, boolean>>({});
  const isStarting = useRef(false);
  const button = useId();
  const why = useId();
  const { id } = job;

  const start = () => (action === "rerun" ? rerun : reconcile)(id).catch((refused: unknown) => {
    onRefused();
    throw refused;
  });
  const opens = () => navigate(`/migrations/${id}/run`);

  /** `false`: nothing has started, because a secret was deleted since the page was read. */
  async function startNow() {
    try {
      await start();
      return true;
    } catch (refused) {
      if (!isUntested(refused)) throw refused;
      const now = await getMigration(id);
      if (!missing(now).length) throw refused;
      onAnswer(now);
      return false;
    }
  }

  /** The server takes one secret at a time. What it has taken is not asked for again. */
  async function startWith(secrets: Record<string, string>) {
    let now = job;
    for (const side of missing(job)) {
      const { auth, settings } = now.connections[side]!;
      try {
        now = await putConnection(id, side, { auth, settings, secret: secrets[side] });
      } catch (refused) {
        if (!(refused instanceof ApiError) || !refused.fields.secret) throw refused;
        const { secret, ...others } = refused.fields; // the field has the name of its side here
        throw new ApiError(refused.status, refused.message, { ...refused, fields: { ...others, [side]: secret } });
      }
      onAnswer(now);
    }
    try {
      await start();
    } catch (refused) {
      if (isUntested(refused)) {
        onAnswer(await getMigration(id)); // with a field for each secret that is gone again
        setFilled({});
      }
      throw refused;
    }
  }

  const open = missing(job);
  const isFilled = open.every((side) => filled[side]);
  const out = (refused: ApiError) => (refused.code === "CONNECTION_NOT_TESTED" ? null : wayOut(refused, job));
  return (
    <div className="space-y-3">
      <Button
        type="button"
        id={button}
        aria-describedby={describedBy}
        variant={isMain && !isAsking ? "default" : "outline"}
        aria-disabled={busy}
        aria-expanded={open.length || isAsking ? isAsking : undefined}
        // A held Enter clicks again and again.
        onKeyDown={(event) => { if (event.repeat && event.key === "Enter") event.preventDefault(); }}
        onClick={(event) => {
          // The rest of a double click, or a form at work, whose end would lead nowhere without it.
          if (event.detail > 1 || isStarting.current) return;
          if (open.length || isAsking) {
            setIsAsking(!isAsking);
            setFilled({});
          } else void run(startNow, (hasStarted) => (hasStarted ? opens() : setIsAsking(true)));
        }}
      >
        {busy ? "Starting…" : label}
      </Button>
      {error ? <ErrorAlert {...errorAlertProps(error)}>{out(error)}</ErrorAlert> : null}
      {isAsking ? (
        <div
          className="max-w-md space-y-3 [overflow-wrap:anywhere] rounded-[var(--radius)] border border-border bg-surface-raised p-[var(--card-pad)]"
          onInput={({ target }) => {
            const { name, value } = target as HTMLInputElement;
            setFilled((last) => ({ ...last, [name]: value !== "" }));
          }}
        >
          <Form
            submit="Start"
            waiting="Starting…"
            button={{ className: "w-auto", "aria-describedby": isFilled ? button : `${button} ${why}`, ...(isFilled ? {} : { "aria-disabled": true }) }}
            work={(secrets) => {
              isStarting.current = true;
              return startWith(secrets).finally(() => { isStarting.current = false; });
            }}
            done={opens}
            wayOut={out}
            onCancel={() => {
              setIsAsking(false); // the next press forgets which fields were filled
              document.getElementById(button)?.focus();
            }}
          >
            {open.length ? (
              <p className="text-sm">
                {secretsOf(open.map((side) => job.connections[side]!))} deleted when the run ended. Enter {open.length === 1 ? "it" : "them"} again to start.
              </p>
            ) : null}
            {open.map((side) => <SecretField key={side} side={side} isMany={job.mailboxCount > 1} connection={job.connections[side]!} />)}
            {isFilled ? null : <p id={why} className="text-sm text-fg-muted">Fill in {open.length === 1 ? "the field" : `the ${count(open.length, "field")}`} to start.</p>}
          </Form>
        </div>
      ) : null}
    </div>
  );
}

function SecretField({ side, isMany, connection: { provider, settings } }: { side: ConnectionSide; isMany: boolean; connection: ConnectionView }) {
  const hint = `For the ${side === "from" ? "old" : "new"} ${isMany ? "mailboxes" : "mailbox"}`;
  if (provider === "gmail") return <AreaField name={side} label="Service account JSON" hint={hint} rows={6} required autoComplete="off" />;
  const { accountEmail } = settings;
  const field = { name: side, type: "password", autoComplete: "new-password" };
  if (provider !== "graph") return <Field {...field} hint={hint} label={accountEmail ? `Password for ${accountEmail}` : "Password"} />;
  return (
    <div>
      <Field {...field} hint={`${hint}. This is the secret that you entered when you set up the connection.`} label="Client secret of the Microsoft 365 app" />
      <HelpLink href={HELP.graph}>How to get a client secret</HelpLink>
    </div>
  );
}
