import { useId, useRef, useState } from "react";
import { ApiError } from "../api/client";
import { getMailboxes, getMigration, putConnection, putScope, reconcile, rerun } from "../api/migrations";
import type { ConnectionSide, ConnectionView, Explained, MailboxProgress, Migration, ProviderId, ScopeRequest } from "../api/types";
import { CsvField } from "../components/CsvField";
import { ErrorAlert, HelpLink } from "../components/ErrorAlert";
import { AreaField, Field, Form } from "../components/Field";
import { errorAlertProps } from "../components/states/fromApiError";
import { Button } from "../components/ui/button";
import { HELP } from "../lib/help";
import { csvForm, hasOwnPasswords, isSameAddress, MOST_FIELDS, sideOf, typedFor } from "../lib/passwords";
import { useAction } from "../lib/useAction";
import { count } from "../wizard/format";
import { wayOut } from "../wizard/wayOut";

const SIDES: ConnectionSide[] = ["from", "to"];

/** The sides whose secret is gone. The server starts no run without it. */
const missing = ({ connections }: Migration) => SIDES.filter((side) => connections[side] && !connections[side].hasSecret);

const isPasswordBatch = (job: Migration) => (job.isBatch || job.mailboxCount > 1) && hasOwnPasswords(job.connections.from);

/** Its own password is gone. The mailbox of the connection opens with that of the connection. */
const isPasswordGone = (box: MailboxProgress, job: Migration) => !box.hasSecret && !isSameAddress(job.connections.from!.settings.accountEmail, box.source);

export const hasEverySecret = (job: Migration, mailboxes: MailboxProgress[]) =>
  !missing(job).length && !(isPasswordBatch(job) && mailboxes.some((box) => isPasswordGone(box, job)));

/** What a batch with a password for each mailbox asks for, as it was when its fields opened: a try that fails takes nothing away. */
interface Asked {
  job: Migration; sides: ConnectionSide[]; others: MailboxProgress[];
  /** How many old mailboxes refused the sign-in of the last run. */
  refused: number;
}

export const REFUSED_BY: Partial<Record<string, ProviderId>> = { IMAP_AUTH_FAILED: "imap", GRAPH_SIGN_IN_REFUSED: "graph", GMAIL_ADDRESS_OR_KEY_REFUSED: "gmail" };

/** The sides that this refusal of a sign-in can be about. */
export const refusedSides = (error: Explained, job: Migration) => SIDES.filter((side) => {
  const connection = job.connections[side];
  return connection && connection.provider === REFUSED_BY[error.code] && (sideOf(error) ?? side) === side && connection.auth !== "WorkMailImpersonation"; // that one has no secret of its own
});

/** Why the last run was refused with the secret of this side. */
const refusalAt = (side: ConnectionSide, job: Migration, mailboxes: MailboxProgress[]) => mailboxes.find(({ source, error }) =>
  error && refusedSides(error, job).includes(side)
  && (side === "to" || !isPasswordBatch(job) || isSameAddress(job.connections.from!.settings.accountEmail, source)))?.error;

/** The same for a mailbox with a password of its own. */
const refusalOf = ({ error }: MailboxProgress, job: Migration) => (error && refusedSides(error, job).includes("from") ? error : null);

/** The sides whose secret is gone or was refused. */
const sidesToAsk = (job: Migration, mailboxes: MailboxProgress[]) => SIDES.filter((side) => missing(job).includes(side) || refusalAt(side, job, mailboxes));

/** What the field of a refused secret says. A stored one can be right by now: somebody has changed it at the mail server. */
function hintAt(error: Explained | null | undefined, job: Migration, isStored: boolean): string | undefined {
  if (!error) return undefined;
  const why = refusedSides(error, job).length > 1 ? "One of the two sign-ins was refused." : error.diagnosis;
  return `${why} Enter the right ${SECRETS[REFUSED_BY[error.code]!] ?? "password"}${isStored ? ", or leave this empty to use the stored one again" : ""}.`;
}

const passwordOf = ({ id }: MailboxProgress) => `password-${id}`;

export const SECRETS: Partial<Record<ProviderId, string>> = { graph: "client secret", gmail: "service account key" };

/** "The password and the client secret" */
function secretsOf(connections: ConnectionView[]): string {
  const [first, second] = connections.map(({ provider }) => SECRETS[provider] ?? "password");
  return !second ? `The ${first}` : first === second ? `The two ${first}s` : `The ${first} and the ${second}`;
}

/** What stands above the fields: only what is gone is called gone. */
function introOf({ job, sides: shown, others, refused }: Asked): string {
  const sides = missing(job);
  if (!others.length) return sides.length ? `${secretsOf(sides.map((side) => job.connections[side]!))} can no longer be used. Enter ${sides.length === 1 ? "it" : "them"} again to start.` : "";
  const gone = others.filter((box) => !box.hasSecret).length + (sides.includes("from") ? 1 : 0);
  const names = [
    ...(gone ? [`the ${gone === 1 ? "password" : "passwords"} of ${count(gone, "mailbox")}`] : []),
    ...(sides.includes("to") ? [`the ${SECRETS[job.connections.to!.provider] ?? "password of the destination"}`] : []),
  ];
  const isOne = others.length === 1 && !shown.includes("from");
  const isOnlyGone = gone > 0 && names.length === 1 && !refused;
  return (refused ? `The sign-in of ${count(refused, "mailbox")} was refused. ` : "")
    + (names.length ? `T${names.join(" and ").slice(1)} can no longer be used. ` : "")
    + (others.length > MOST_FIELDS
      ? `Choose a CSV file with the right passwords${others.every((box) => box.hasSecret) ? ", or start without a file to use the stored ones again" : ""}. `
      : names.length ? `Enter ${names.length > 1 || gone > 1 ? "them" : "it"} again to start. ` : "")
    + (isOne ? `${isOnlyGone ? "It is the password" : "The mailbox password is that"} of the old mailbox. `
      : `${isOnlyGone ? "They are the passwords" : "The mailbox passwords are those"} of the old mailboxes. `)
    + "Mail that is already there is not copied twice.";
}

/** The label of the field for the secret of a connection. */
const labelOf = ({ provider, settings: { accountEmail } }: ConnectionView) =>
  provider === "gmail" ? "Service account JSON"
  : provider === "graph" ? "Client secret of the Microsoft 365 app"
  : accountEmail ? passwordFor(accountEmail) : "Password";
const passwordFor = (address: string) => `Password for ${address}`;

const isUntested = (refused: unknown) => refused instanceof ApiError && refused.code === "CONNECTION_NOT_TESTED";

export interface RunAgainProps {
  job: Migration;
  /** As the last run has left them. */
  mailboxes: MailboxProgress[];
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
  /** The new run has begun. This component can be gone by then. */
  onStarted: () => void;
}

/** One button that starts a new run of a job that has ended. It asks for the secrets that are gone or were refused. */
export function RunAgain({ job, mailboxes, action, label, isMain, describedBy, onAnswer, onRefused, onStarted }: RunAgainProps) {
  const { run, busy, error } = useAction();
  const [isAsking, setIsAsking] = useState(false);
  const [filled, setFilled] = useState<Record<string, boolean>>({});
  const [asked, setAsked] = useState<Asked | null>(null);
  const [file, setFile] = useState<File | null>(null);
  const isStarting = useRef(false);
  const fileField = useRef<HTMLInputElement>(null);
  const button = useId();
  const why = useId();
  const { id } = job;

  const start = () => (action === "rerun" ? rerun : reconcile)(id).then(onStarted, (refused: unknown) => {
    onRefused();
    throw refused;
  });

  async function readAll(now: Migration): Promise<Asked> {
    const all = await getMailboxes(id);
    const { accountEmail } = now.connections.from!.settings;
    const others = all.filter((box) => !isSameAddress(accountEmail, box.source) && (!box.hasSecret || refusalOf(box, now)));
    return { job: now, sides: sidesToAsk(now, all), others, refused: all.filter((box) => refusalOf(box, now)).length };
  }

  /** The fields that stay on the page keep their text, and every other one is empty when it comes back. */
  const keep = (names: string[]) => setFilled((last) => Object.fromEntries(names.map((name) => [name, last[name] ?? false])));

  /** With the fields for `all`, or for the secrets of the connections. */
  function ask(all: Asked | null) {
    setAsked(all);
    setFile(null);
    setFilled({});
    setIsAsking(true);
  }

  /** Gives the job as it is now when nothing has started, because a secret was deleted since the page was read. */
  async function startNow() {
    try {
      await start();
      return null;
    } catch (refused) {
      if (!isUntested(refused)) throw refused;
      const now = await getMigration(id);
      const all = isPasswordBatch(now) ? await readAll(now) : null;
      if (!missing(now).length && !all?.others.length) throw refused;
      onAnswer(now);
      return { all };
    }
  }

  /** The passwords of the mailboxes first: the server refuses all of them or none. */
  async function startAll({ job: { connections, ...before }, sides, others }: Asked, secrets: Record<string, string>) {
    const typed = file ? [] : others.filter((box) => secrets[passwordOf(box)]);
    if (file || typed.length) {
      const scope: ScopeRequest = {
        isBatch: true,
        pairs: typed.map((box) => ({ sourceMailbox: box.source, destMailbox: box.dest, sourceSecret: secrets[passwordOf(box)] })),
        includeFolders: before.includeFolders, excludeFolders: before.excludeFolders, since: before.since, before: before.before,
        storeSubjects: before.storeSubjects, keepSecretsUntil: null, sourceConnection: typedFor(connections.from!),
      };
      await putScope(id, file ? csvForm(file, scope) : scope);
    }
    for (const side of sides) if (secrets[side]) await putSecret(side, connections[side]!, secrets[side]);
    await start().catch(async (refused: unknown) => {
      if (!isUntested(refused)) throw refused;
      const all = await readAll(await getMigration(id));
      const sides = missing(all.job);
      const isPair = all.others.some((box) => !box.hasSecret);
      if (!sides.length && !isPair) throw refused;
      onAnswer(all.job);
      setAsked(all);
      keep([...all.sides, ...all.others.map(passwordOf)]);
      // The server has taken its passwords. Those that are still missing get their fields back.
      setFile(null);
      if (fileField.current) fileField.current.value = "";
      throw new ApiError(409, !isPair ? `${secretsOf(sides.map((side) => all.job.connections[side]!))} ${sides.length === 1 ? "is" : "are"} still missing.`
        : file ? `The CSV file has no password for at least one mailbox. Add a row for each mailbox ${all.others.length > MOST_FIELDS ? "of this migration" : "that has a password field here"}, then choose the file again.`
        : "A password is still missing. Each mailbox of this migration needs one.");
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
    for (const side of sidesToAsk(job, mailboxes)) {
      if (!secrets[side]) continue; // the stored one is used again
      now = await putSecret(side, now.connections[side]!, secrets[side]);
      onAnswer(now);
    }
    try {
      await start();
    } catch (refused) {
      if (isUntested(refused)) {
        onAnswer(await getMigration(id)); // with a field for each secret that is gone again
        keep(SIDES.filter((side) => refusalAt(side, job, mailboxes)));
      }
      throw refused;
    }
  }

  const isBatch = isPasswordBatch(job);
  const isOpen = sidesToAsk(job, mailboxes).length > 0 || (isBatch && mailboxes.some((box) => refusalOf(box, job)));
  const all: Asked = asked ?? { job, sides: sidesToAsk(job, mailboxes), others: [], refused: 0 };
  const { sides, others } = all;
  const onlyFile = others.length > MOST_FIELDS;
  const boxes = onlyFile ? [] : others;
  const shown = sides.length + (file ? 0 : boxes.length);
  const isGone = (side: ConnectionSide) => missing(all.job).includes(side);
  const secretField = (side: ConnectionSide) => (sides.includes(side) && isGone(side) ? [[side, labelOf(job.connections[side]!)] as const] : []);
  // Those that have to be filled in, in the order of the page.
  const fields = [
    ...secretField("from"), ...(file ? [] : boxes).filter((box) => !box.hasSecret).map((box) => [passwordOf(box), passwordFor(box.source)] as const), ...secretField("to"),
  ];
  const empty = fields.filter(([name]) => !filled[name]);
  const isFileNeeded = onlyFile && others.some((box) => !box.hasSecret);
  const needsFile = isFileNeeded && !file;
  const isFilled = !needsFile && !empty.length;
  const account = job.connections.from?.settings.accountEmail;
  const intro = introOf(all);
  const csvField = (hint: string) => (
    <CsvField
      ref={fileField} hasPasswords required={isFileNeeded} onFile={setFile}
      hint={`${hint} You can use the file from the setup again if its passwords are still right. Up to 5 MiB and 10,000 pairs.`}
    />
  );
  const fieldAt = (side: ConnectionSide) => ({
    connection: job.connections[side]!, required: isGone(side), refusal: hintAt(refusalAt(side, job, mailboxes), job, !isGone(side)),
  });
  const out = (refused: ApiError) => (refused.code === "CONNECTION_NOT_TESTED" ? null : wayOut(refused, job));
  return (
    <div className="space-y-3">
      <Button
        type="button"
        id={button}
        aria-describedby={describedBy}
        variant={isMain && !isAsking ? "default" : "outline"}
        aria-disabled={busy}
        aria-expanded={isOpen || isAsking ? isAsking : undefined}
        // A held Enter clicks again and again.
        onKeyDown={(event) => { if (event.repeat && event.key === "Enter") event.preventDefault(); }}
        onClick={(event) => {
          // The rest of a double click, or a form at work, whose end would lead nowhere without it.
          if (event.detail > 1 || isStarting.current) return;
          if (isAsking) setIsAsking(false);
          else if (isOpen && !isBatch) ask(null);
          else if (isOpen) {
            void run(async () => {
              const all = await readAll(await getMigration(id));
              onAnswer(all.job);
              return all.sides.length || all.others.length ? { all } : startNow();
            }, (refused) => { if (refused) ask(refused.all); });
          }
          else void run(startNow, (refused) => { if (refused) ask(refused.all); });
        }}
      >
        {!busy ? label : isOpen ? "Please wait…" : "Starting…"}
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
            done={() => {}}
            wayOut={out}
            onCancel={() => {
              setIsAsking(false); // the next press forgets which fields were filled
              document.getElementById(button)?.focus();
            }}
          >
            {intro ? <p className="text-sm">{intro}</p> : null}
            {onlyFile ? csvField(`Its passwords are for all mailboxes except ${account}.`) : null}
            {sides.includes("from") ? <SecretField side="from" isMany={!asked && job.mailboxCount > 1} hasHint={!others.length} {...fieldAt("from")} /> : null}
            {/* Hidden, not gone: what was typed is back when the choice of the file is cancelled. */}
            {boxes.length ? (
              <div hidden={file !== null} className="space-y-4">
                {boxes.map((box) => (
                  <Field
                    key={box.id} name={passwordOf(box)} label={passwordFor(box.source)} type="password" autoComplete="new-password"
                    required={!file && !box.hasSecret} hint={hintAt(refusalOf(box, job), job, box.hasSecret === true)} isWrong={refusalOf(box, job) !== null}
                  />
                ))}
              </div>
            ) : null}
            {boxes.length ? (
              <details className="rounded-[var(--radius)] border border-border p-3">
                {/* The name of the file also when this is closed: it says why the password fields are gone. */}
                <summary className="min-h-6 cursor-pointer text-sm font-medium">{file ? `CSV file: ${file.name}` : "Use a CSV file instead"}</summary>
                <div className="mt-3">
                  {csvField(`It replaces the password fields of the old mailboxes${sides.includes("from") ? `, except that of ${account},` : ""} and needs a row for each of them. More rows of this migration do no harm.`)}
                </div>
              </details>
            ) : null}
            {sides.includes("to") ? <SecretField side="to" isMany={job.mailboxCount > 1} {...fieldAt("to")} /> : null}
            {isFilled ? null : (
              <p id={why} className="text-sm text-fg-muted">
                {needsFile ? `Choose the CSV file${empty.length ? ". " : " to start."}` : ""}
                {!empty.length ? "" : shown === 1 ? "Fill in the field to start."
                  : fields.length === 1 ? `Still empty: ${empty[0][1]}.`
                  : `${empty.length} of ${fields.length} fields ${empty.length === 1 ? "is" : "are"} empty. Next: ${empty[0][1]}.`}
              </p>
            )}
          </Form>
        </div>
      ) : null}
    </div>
  );
}

function SecretField({ side, isMany, hasHint = true, connection, required, refusal }: {
  side: ConnectionSide; isMany: boolean; hasHint?: boolean; connection: ConnectionView; required: boolean;
  /** What it says after a refused sign-in. */
  refusal?: string;
}) {
  const { provider } = connection;
  const label = labelOf(connection);
  const place = hasHint || refusal ? `For the ${side === "from" ? "old" : "new"} ${isMany ? "mailboxes" : "mailbox"}` : undefined;
  const hint = refusal && place ? `${refusal} ${place}.` : refusal ?? place;
  const isWrong = refusal !== undefined;
  if (provider === "gmail") return <AreaField name={side} label={label} hint={hint} isWrong={isWrong} rows={6} required={required} autoComplete="off" />;
  const field = { name: side, label, type: "password", autoComplete: "new-password", required, isWrong };
  if (provider !== "graph") return <Field {...field} hint={hint} />;
  return (
    <div>
      <Field {...field} hint={refusal ? hint : `${place}. This is the secret that you entered when you set up the connection.`} />
      <HelpLink href={HELP.graph}>How to get a client secret</HelpLink>
    </div>
  );
}
