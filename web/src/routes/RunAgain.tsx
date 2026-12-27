import { useId, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import { ApiError } from "../api/client";
import { getMailboxes, getMigration, putConnection, putScope, reconcile, rerun } from "../api/migrations";
import type { ConnectionSide, ConnectionView, MailboxProgress, Migration, ProviderId, ScopeRequest } from "../api/types";
import { CsvField } from "../components/CsvField";
import { ErrorAlert, HelpLink } from "../components/ErrorAlert";
import { AreaField, Field, Form } from "../components/Field";
import { errorAlertProps } from "../components/states/fromApiError";
import { Button } from "../components/ui/button";
import { HELP } from "../lib/help";
import { csvForm, hasOwnPasswords, isSameAddress, MOST_FIELDS, typedFor } from "../lib/passwords";
import { useAction } from "../lib/useAction";
import { count } from "../wizard/format";
import { wayOut } from "../wizard/wayOut";

const SIDES: ConnectionSide[] = ["from", "to"];

/** The sides whose secret is gone. The server starts no run without it. */
export const missing = ({ connections }: Migration) => SIDES.filter((side) => connections[side] && !connections[side].hasSecret);

const isPasswordBatch = (job: Migration) => (job.isBatch || job.mailboxCount > 1) && hasOwnPasswords(job.connections.from);

/** All that a batch with a password for each mailbox needs, as it was when its fields opened: a try that fails takes nothing away. */
interface Asked { job: Migration; sides: ConnectionSide[]; others: MailboxProgress[] }

const passwordOf = ({ id }: MailboxProgress) => `password-${id}`;

export const SECRETS: Partial<Record<ProviderId, string>> = { graph: "client secret", gmail: "service account key" };

/** "The password and the client secret" */
function secretsOf(connections: ConnectionView[]): string {
  const [first, second] = connections.map(({ provider }) => SECRETS[provider] ?? "password");
  return !second ? `The ${first}` : first === second ? `The two ${first}s` : `The ${first} and the ${second}`;
}

function secretsOfBatch({ job, sides, others }: Asked): string {
  if (!others.length) return secretsOf(sides.map((side) => job.connections[side]!));
  const secret = SECRETS[job.connections.to!.provider];
  return `The passwords of the mailboxes${!sides.includes("to") ? "" : secret ? ` and the ${secret}` : " and the password of the destination"}`;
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
  const [asked, setAsked] = useState<Asked | null>(null);
  const [file, setFile] = useState<File | null>(null);
  const isStarting = useRef(false);
  const button = useId();
  const why = useId();
  const { id } = job;

  const start = () => (action === "rerun" ? rerun : reconcile)(id).catch((refused: unknown) => {
    onRefused();
    throw refused;
  });
  const opens = () => navigate(`/migrations/${id}/run`);

  async function readAll(): Promise<Asked> {
    const { from, to } = job.connections;
    const others = (await getMailboxes(id)).filter(({ source }) => !isSameAddress(from!.settings.accountEmail, source));
    return { job, sides: to && !to.hasSecret ? SIDES : ["from"], others };
  }

  /** With the fields for `all`, or for the secrets that are gone. */
  function ask(all: Asked | null) {
    setAsked(all);
    setFile(null);
    setFilled({});
    setIsAsking(true);
  }

  /** `false`: nothing has started, because a secret was deleted since the page was read. */
  async function startNow() {
    try {
      await start();
      return true;
    } catch (refused) {
      if (!isUntested(refused)) throw refused;
      const now = await getMigration(id);
      if (!missing(now).length && !isPasswordBatch(now)) throw refused;
      onAnswer(now);
      return false;
    }
  }

  /** The passwords of the mailboxes first: the server refuses all of them or none. */
  async function startAll({ job: { connections, ...before }, sides, others }: Asked, secrets: Record<string, string>) {
    if (others.length) {
      const scope: ScopeRequest = {
        isBatch: true,
        pairs: file ? [] : others.map((box) => ({ sourceMailbox: box.source, destMailbox: box.dest, sourceSecret: secrets[passwordOf(box)] })),
        includeFolders: before.includeFolders, excludeFolders: before.excludeFolders, since: before.since, before: before.before,
        storeSubjects: before.storeSubjects, keepSecretsUntil: null, sourceConnection: typedFor(connections.from!),
      };
      await putScope(id, file ? csvForm(file, scope) : scope);
    }
    for (const side of sides) await putSecret(side, connections[side]!, secrets[side]);
    await start().catch((refused: unknown) => {
      throw isUntested(refused) ? new ApiError(409, "A password is still missing. Each mailbox of this migration needs one.") : refused;
    });
  }

  const putSecret = (side: ConnectionSide, { auth, settings }: ConnectionView, secret: string) =>
    putConnection(id, side, { auth, settings, secret }).catch((refused: unknown) => {
      if (!(refused instanceof ApiError) || !refused.fields.secret) throw refused;
      const { secret: wrong, ...others } = refused.fields; // the field has the name of its side here
      throw new ApiError(refused.status, refused.message, { ...refused, fields: { ...others, [side]: wrong } });
    });

  /** The server takes one secret at a time. What it has taken is not asked for again. */
  async function startWith(secrets: Record<string, string>) {
    let now = job;
    for (const side of missing(job)) {
      now = await putSecret(side, now.connections[side]!, secrets[side]);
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
  const sides = asked?.sides ?? open;
  const others = asked?.others ?? [];
  const onlyFile = others.length > MOST_FIELDS;
  const boxes = file || onlyFile ? [] : others;
  const fields = [...sides, ...boxes.map(passwordOf)];
  const needsFile = onlyFile && !file;
  const isFilled = !needsFile && fields.every((name) => filled[name]);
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
          if (isAsking) setIsAsking(false);
          else if (open.length && !isPasswordBatch(job)) ask(null);
          else if (open.length) void run(readAll, ask);
          else void run(async () => (await startNow()) || (isPasswordBatch(job) ? readAll() : null), (all) => (all === true ? opens() : ask(all)));
        }}
      >
        {!busy ? label : open.length ? "Please wait…" : "Starting…"}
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
              return (asked ? startAll(asked, secrets) : startWith(secrets)).finally(() => { isStarting.current = false; });
            }}
            done={opens}
            wayOut={out}
            onCancel={() => {
              setIsAsking(false); // the next press forgets which fields were filled
              document.getElementById(button)?.focus();
            }}
          >
            {sides.length ? (
              <p className="text-sm">
                {asked ? secretsOfBatch(asked) : secretsOf(open.map((side) => job.connections[side]!))} can no longer be used.
                {" "}Enter {sides.length + others.length === 1 ? "it" : "them"} again to start.
              </p>
            ) : null}
            {sides.includes("from") ? <SecretField side="from" isMany={!asked && job.mailboxCount > 1} connection={job.connections.from!} /> : null}
            {boxes.map((box) => (
              <Field key={box.id} name={passwordOf(box)} label={`Password for ${box.source}`} type="password" autoComplete="new-password" hint="For the old mailbox" />
            ))}
            {others.length ? (
              <CsvField
                hasPasswords required={onlyFile}
                hint={`${onlyFile ? "Its passwords are for the other mailboxes." : "It takes the place of the fields of the other mailboxes."} Up to 5 MiB and 10,000 pairs.`}
                onFile={(chosen) => {
                  setFile(chosen);
                  if (chosen) setFilled(({ from, to }) => ({ from, to })); // the other fields go away with what they hold
                }}
              />
            ) : null}
            {sides.includes("to") ? <SecretField side="to" isMany={job.mailboxCount > 1} connection={job.connections.to!} /> : null}
            {isFilled ? null : (
              <p id={why} className="text-sm text-fg-muted">
                {needsFile ? "Choose the CSV file and fill" : "Fill"} in {fields.length === 1 ? "the field" : `the ${count(fields.length, "field")}`} to start.
              </p>
            )}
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
