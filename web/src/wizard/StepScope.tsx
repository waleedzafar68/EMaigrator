import { useCallback, useEffect, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import { Trash2 } from "lucide-react";
import { ApiError } from "../api/client";
import { getMailboxes, getMigration, putScope, reconcile } from "../api/migrations";
import type { Explained, FolderPath, MailboxPair, MailboxProgress, Migration, ScopeRequest } from "../api/types";
import { CsvField } from "../components/CsvField";
import { ErrorAlert } from "../components/ErrorAlert";
import { AreaField, Choices, Field, Form } from "../components/Field";
import { errorAlertProps } from "../components/states/fromApiError";
import { Skeleton } from "../components/states/Skeleton";
import { Button } from "../components/ui/button";
import { csvForm, folded, hasOwnPasswords, isSameAddress, MOST_FIELDS, sideOf, typedFor } from "../lib/passwords";
import { useAction } from "../lib/useAction";
import { count, day } from "./format";
import { Address } from "./MailboxTable";
import { isOpen } from "./ResumeStep";
import { useWizard } from "./useWizard";
import { wayOut } from "./wayOut";

/** Its key goes with it: a password must never move to the pair that takes its place in the list. */
interface Row {
  key: number; sourceMailbox: string; destMailbox: string;
  /** Why the scan could not open it. */
  error?: Explained | null;
}

const passwordOf = ({ key }: Row) => `password-${key}`;

/** The start of what the server says when the passwords were typed for another server than the one that it has now. */
const OTHER_SOURCE = "The source connection has changed.";

/** The source mailboxes whose own password the server has. */
const withPassword = (all: MailboxProgress[]) => all.filter((box) => box.hasSecret).map((box) => folded(box.source));

/** The server names a pair without a password by its place. Here it has a field of its own. */
function atItsField(refused: unknown, rows: Row[]) {
  if (!(refused instanceof ApiError) || !refused.fields.pairs) return refused;
  const { pairs, ...fields } = refused.fields;
  const others = pairs.filter((text) => {
    const row = rows.slice(0, MOST_FIELDS)[Number(/^No password for .* at row (\d+)\.$/.exec(text)?.[1]) - 1];
    if (row) fields[passwordOf(row)] = ["Type the password of this mailbox."];
    return !row;
  });
  return new ApiError(refused.status, refused.message, { ...refused, fields: others.length ? { ...fields, pairs: others } : fields });
}

/** The password of the new mailbox has no field here. */
const isRefused = (error: Explained) => error.code === "IMAP_AUTH_FAILED" && sideOf(error) !== "to";

const lines = (folders: FolderPath[]) => folders.map((path) => path.join("/")).join("\n");

/** A line that stands for a saved folder is that folder: its names can have a / or a blank at an end. */
function paths(text: string, saved: FolderPath[]): FolderPath[] {
  const left = [...saved];
  return text.split(/\r?\n/).flatMap((line) => {
    const at = left.findIndex((path) => path.join("/") === line);
    if (at >= 0) return left.splice(at, 1);
    const path = line.trim().split("/").filter(Boolean);
    return path.length ? [path] : [];
  });
}

const accounts = ({ connections: { from, to } }: Migration) =>
  JSON.stringify([from?.settings.accountEmail, to?.settings.accountEmail]);

/** The day of a date field as a time. A saved time that the person left alone keeps its hour. */
const instant = (day: string, saved: string | null) =>
  day === (saved?.slice(0, 10) ?? "") ? saved : day ? `${day}T00:00:00Z` : null;

/** The day in UTC, so many days from now, as a date field has it. */
const inDays = (days: number) => new Date(Date.now() + days * 86_400_000).toISOString().slice(0, 10);

export function StepScope() {
  const { migration, setMigration } = useWizard();
  const { id, connections } = migration;
  // The server refuses a time that has passed.
  const kept = migration.keepSecretsUntil && Date.parse(migration.keepSecretsUntil) > Date.now() ? migration.keepSecretsUntil : null;
  const keptDay = kept?.slice(0, 10) ?? "";
  const [until, setUntil] = useState(keptDay);
  const navigate = useNavigate();
  const isRepair = migration.mode === "reconcile";
  const unchecked = isRepair ? " A wrong name is not reported before the start." : "";
  // As the page got it, not from a later answer: what is typed here is for this server.
  const [source, setSource] = useState(connections.from);
  const needsPasswords = hasOwnPasswords(source);
  const [isBatch, setIsBatch] = useState(migration.isBatch);
  /** null: the saved ones are not read yet. */
  const [pairs, setPairs] = useState<Row[] | null>(migration.isBatch ? null : []);
  const [saved, setSaved] = useState<string[]>([]);
  const lastKey = useRef(0);
  const [file, setFile] = useState<File | null>(null);
  const [notice, setNotice] = useState<string>();
  /** The pair that was removed last, and how many fields are marked. */
  const [removed, setRemoved] = useState("");
  const [marked, setMarked] = useState(0);
  const [typed, setTyped] = useState({ sourceMailbox: "", destMailbox: "" });
  const [isPart] = useState(Boolean(
    migration.since || migration.before || migration.includeFolders.length || migration.excludeFolders.length || migration.storeSubjects,
  ));
  const { run, error } = useAction();
  const page = useRef<HTMLDivElement>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const firstInput = useRef<HTMLInputElement>(null);

  const readPairs = useCallback(
    () => run(() => getMailboxes(id), (all) => {
      // First what has to be corrected, or it could have no field.
      const rank = ({ error }: MailboxProgress) => (!error ? 2 : isRefused(error) ? 0 : 1);
      const sorted = [...all].sort((a, b) => rank(a) - rank(b));
      setPairs(sorted.map(({ source, dest, error }) => ({ key: ++lastKey.current, sourceMailbox: source, destMailbox: dest, error })));
      setSaved(withPassword(all));
    }),
    [run, id],
  );
  useEffect(() => { if (!pairs) void readPairs(); }, [pairs, readPairs]);

  const upload = isBatch ? file : null;
  const listed = pairs?.length ?? (migration.isBatch ? migration.mailboxCount : 0);
  const refused = (pairs ?? []).filter((pair) => pair.error && isRefused(pair.error)).length;
  const isHalfTyped = Boolean(typed.sourceMailbox.trim() || typed.destMailbox.trim());
  const missing = !isBatch || upload ? null
    : !pairs ? "The saved pairs are not read yet."
    : isHalfTyped ? "Add the pair that you typed, or clear it."
    : pairs.length === 0 ? "Choose a CSV file or add a pair to continue."
    : null;

  function addPair() {
    if (!pairs) return;
    const pair = { key: ++lastKey.current, sourceMailbox: typed.sourceMailbox.trim(), destMailbox: typed.destMailbox.trim() };
    if (!pair.sourceMailbox || !pair.destMailbox) return;
    setPairs([...pairs, pair]);
    setRemoved("");
    setTyped({ sourceMailbox: "", destMailbox: "" });
    firstInput.current?.focus();
  }

  /** Takes the connection that the server has now. What was typed or chosen for the old one goes. */
  async function takeSource() {
    const [job, all] = await Promise.all([getMigration(id), getMailboxes(id)]);
    setMigration(job);
    setSource(job.connections.from);
    setSaved(withPassword(all));
    setPairs((pairs ?? []).map((row) => ({ ...row, key: ++lastKey.current }))); // a new key is a new, empty field
    forgetFile();
  }

  function forgetFile() {
    setFile(null);
    if (fileInput.current) fileInput.current.value = "";
  }

  async function save(values: Record<string, string>) {
    setMarked(0);
    setRemoved("");
    const rows = isBatch && !upload ? (pairs ?? []) : [];
    const sent: MailboxPair[] = rows.map((row) => {
      const { sourceMailbox, destMailbox } = row;
      const password = values[passwordOf(row)];
      return { sourceMailbox, destMailbox, ...(password ? { sourceSecret: password } : {}) };
    });
    const hasPasswords = needsPasswords && (upload !== null || sent.some((pair) => pair.sourceSecret));
    const scope: ScopeRequest = {
      isBatch,
      pairs: sent,
      includeFolders: paths(values.includeFolders, migration.includeFolders),
      excludeFolders: paths(values.excludeFolders, migration.excludeFolders),
      since: instant(values.since, migration.since),
      before: instant(values.before, migration.before),
      storeSubjects: "storeSubjects" in values,
      keepSecretsUntil: until === keptDay ? kept : until ? `${until}T23:59:59Z` : null,
      ...(source && hasPasswords ? { sourceConnection: typedFor(source) } : {}),
    };
    const job = await putScope(id, upload ? csvForm(upload, scope) : scope).catch(async (refused: unknown) => {
      if (refused instanceof ApiError && refused.fields.pairs?.some((text) => text.startsWith(OTHER_SOURCE))) await takeSource();
      const shown = atItsField(refused, rows);
      if (shown instanceof ApiError) setMarked(rows.filter((row) => shown.fields[passwordOf(row)]).length);
      throw shown;
    });
    if (upload) return job;
    if (!isRepair) return job;
    if (job.mode !== migration.mode || accounts(job) !== accounts(migration)) {
      setMigration(job);
      throw new ApiError(409, "This migration was changed in another window. Check it again, then start.");
    }
    const started = await reconcile(id);
    if (!page.current) setMigration(started); // the person is at another step, which must not stay open
    return started;
  }

  /** What the scan found stands at the mailbox that it is about. */
  const reasonAt = (side: "from" | "to", { error }: Row) => {
    const to = connections.to?.provider;
    if (!error || (needsPasswords && isRefused(error))) return null; // that one stands at the password
    const isOfDest = to !== undefined && to !== source?.provider && error.code.startsWith(`${to.toUpperCase()}_`);
    return (sideOf(error) ?? (isOfDest ? "to" : "from")) === side ? <p className="text-error">{error.diagnosis}</p> : null;
  };

  /** What an empty field says about itself. */
  function stateOf({ sourceMailbox, error }: Row): { hint?: string; placeholder?: string; isWrong?: boolean } {
    if (error && isRefused(error)) return { hint: `${error.diagnosis} Type the right password.`, isWrong: true };
    if (saved.includes(folded(sourceMailbox))) return { hint: "Password saved. Type only to change it.", placeholder: "Saved" };
    const isOfStep3 = connections.from?.hasSecret && isSameAddress(source?.settings.accountEmail, sourceMailbox);
    return isOfStep3 ? { hint: "Leave it empty to use the password that you typed in step 3, Source." } : {};
  }

  const pairInput = (side: keyof typeof typed, label: string) => (
    <Field
      // No key for the server: only the list below is sent.
      name="" label={label} required={false} autoComplete="off" value={typed[side]}
      ref={side === "sourceMailbox" ? firstInput : undefined}
      onChange={(e) => setTyped((t) => ({ ...t, [side]: e.target.value }))}
      onKeyDown={(e) => {
        if (e.key !== "Enter") return;
        e.preventDefault(); // or the whole step is sent
        addPair();
      }}
    />
  );

  return (
    <div ref={page} className="space-y-6">
      <h2 className="text-[length:var(--fs-h1)] font-semibold">
        {isRepair ? "What do you want to check and repair?" : "What do you want to copy?"}
      </h2>
      <Form
        submit={upload ? "Read the file" : isRepair ? "Start check and repair" : "Continue"}
        waiting={upload ? "Reading…" : isRepair ? "Starting…" : "Saving…"}
        isStart={isRepair}
        button={{ className: "w-auto", disabled: missing !== null }}
        notice={notice}
        work={save}
        done={(job) => {
          // The run page reads the job. Given to this step, it would lock it for a moment, and the lock takes the focus.
          if (isRepair && !upload) return navigate(`/migrations/${id}/run`);
          setMigration(job);
          if (!upload) return navigate(`/migrations/${id}/review`);
          setNotice(`The file has ${count(job.mailboxCount, "pair")}. Check them below, then go on.`);
          setPairs(null); // the server is the only reader of the file
          forgetFile();
        }}
        wayOut={(refused) => wayOut(refused, migration)}
      >
        <Choices
          name="isBatch" label="Mailboxes" value={isBatch ? "many" : "one"}
          onChange={(value) => {
            setIsBatch(value === "many");
            if (value === "one") forgetFile(); // its field goes, and with it what it shows
          }}
          choices={[
            { value: "one", title: "One mailbox", text: "The two accounts that you connected." },
            { value: "many", title: "Many mailboxes", text: "A list of pairs, typed or from a CSV file." },
          ]}
        />
        {!isBatch && connections.from && connections.to ? (
          <p className="text-sm [overflow-wrap:anywhere]">
            Copies {connections.from.settings.accountEmail} to {connections.to.settings.accountEmail}.
          </p>
        ) : null}
        {migration.isBatch && !isBatch ? (
          <p className="text-sm">{needsPasswords ? "The list with its passwords is removed when you continue." : "The list is removed when you continue."}</p>
        ) : null}

        {isBatch ? (
          <div className="space-y-4 rounded-[var(--radius)] border border-border p-3">
            <div>
              <CsvField
                ref={fileInput} hasPasswords={needsPasswords}
                hint={`Up to 5 MiB and 10,000 pairs. The file replaces the whole list below${needsPasswords ? ", with the passwords typed there" : ""}.`}
                onFile={(chosen) => {
                  setFile(chosen);
                  if (chosen) setNotice(undefined);
                }}
              />
              <p role="status" className="text-sm not-empty:mt-4 [overflow-wrap:anywhere]">
                {!file ? null : listed
                  ? `${file.name} replaces the ${count(listed, "pair")} of the list when you press Read the file.`
                  : `The pairs of ${file.name} appear here when you press Read the file.`}
              </p>
            </div>
            {needsPasswords ? (
              <p className="text-sm">Each source mailbox signs in with its own password. <span>Passwords are kept encrypted and deleted {until ? `on ${day(until)}` : "when the run ends"}.</span></p>
            ) : null}
            {/* Hidden, not gone: what was typed is back when the choice of the file is cancelled. */}
            <div hidden={file !== null} className="space-y-4">
              <div className="grid items-end gap-3 sm:grid-cols-[1fr_1fr_auto]">
                {pairInput("sourceMailbox", "Source mailbox")}
                {pairInput("destMailbox", "Destination mailbox")}
                <Button type="button" variant="outline" disabled={!pairs} onClick={addPair}>Add pair</Button>
              </div>
              {error ? (
                <ErrorAlert {...errorAlertProps(error)}>
                  <Button type="button" variant="outline" size="sm" onClick={() => void readPairs()}>Try again</Button>
                </ErrorAlert>
              ) : !pairs ? <Skeleton label="Loading the pairs" /> : null}
              {pairs ? (
                <div className="space-y-1 text-sm text-fg-muted">
                  <div role="status">
                    {removed ? <p>{removed} removed.</p> : null}
                    {pairs.length > MOST_FIELDS ? <p>The first {MOST_FIELDS} of {count(pairs.length, "pair")}. All are part of the migration.</p>
                      : pairs.length ? <p>{count(pairs.length, "pair")}</p> : null}
                    {refused ? <p className="text-error">The mail server refused {count(refused, "mailbox")}. {refused === 1 ? "It stands" : "They stand"} first.</p> : null}
                    {marked ? (
                      <p className="text-error">
                        {/* The server names no more than 100. */}
                        {marked >= 100 ? "At least " : ""}{marked === 1 ? "1 mailbox has no password. Its field is" : `${count(marked, "mailbox")} have no password. Their fields are`} marked below.
                      </p>
                    ) : null}
                  </div>
                  {needsPasswords && pairs.length > MOST_FIELDS ? <p>The passwords of the others can only come from a CSV file.</p> : null}
                </div>
              ) : null}
              {pairs?.length ? (
                // The room at both sides is for the focus ring of a field.
                <div className="-mx-1 overflow-x-auto px-1">
                  <table className="w-full text-sm">
                    <thead className={needsPasswords ? "max-sm:sr-only" : undefined}>
                      <tr className="border-b border-border text-left text-xs text-fg-muted">
                        <th className="py-2 pr-3">Source mailbox</th><th className="py-2 pr-3">Destination mailbox</th>
                        {needsPasswords ? <th className="py-2 pr-3">Password of the source mailbox</th> : null}
                        <th><span className="sr-only">Remove</span></th>
                      </tr>
                    </thead>
                    <tbody>
                      {pairs.slice(0, MOST_FIELDS).map((pair) => (
                        <tr key={pair.key} className={`border-b border-border last:border-0 ${needsPasswords ? "align-top max-sm:relative max-sm:block max-sm:py-2 max-sm:pr-10 max-sm:*:block" : ""}`}>
                          <td className={`py-1 pr-3 [overflow-wrap:anywhere] ${needsPasswords ? "sm:pt-2.5" : ""}`}>
                            <Address>{pair.sourceMailbox}</Address>
                            {reasonAt("from", pair)}
                          </td>
                          <td className={`py-1 pr-3 [overflow-wrap:anywhere] ${needsPasswords ? "sm:pt-2.5" : ""}`}>
                            {needsPasswords ? <span className="text-xs text-fg-muted sm:hidden">to </span> : null}<Address>{pair.destMailbox}</Address>
                            {reasonAt("to", pair)}
                          </td>
                          {needsPasswords ? (
                            <td className="py-1 pr-3 sm:w-64 sm:[&_label]:sr-only">
                              <Field
                                name={passwordOf(pair)} label="Password of the source mailbox" aria-label={`Password for ${pair.sourceMailbox}`} type="password"
                                autoComplete="new-password" required={false} {...stateOf(pair)}
                              />
                            </td>
                          ) : null}
                          <td className={`text-right ${needsPasswords ? "py-1 max-sm:absolute max-sm:top-1 max-sm:right-0" : ""}`}>
                            <Button
                              type="button" variant="ghost" size="icon-sm" aria-label={`Remove ${pair.sourceMailbox}`}
                              onClick={(event) => {
                                const row = event.currentTarget.closest("tr")!;
                                const beside = (row.nextElementSibling ?? row.previousElementSibling)?.querySelector<HTMLElement>("td:last-child button");
                                (beside ?? firstInput.current)?.focus();
                                setPairs(pairs.filter(({ key }) => key !== pair.key));
                                setRemoved(pair.sourceMailbox);
                              }}
                            >
                              <Trash2 aria-hidden />
                            </Button>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              ) : null}
            </div>
          </div>
        ) : null}

        <div className="sm:max-w-sm">
          {/* The server keeps them for 14 days at most, and the whole last day has to fit. A saved day stays allowed. */}
          <Field
            label={`Keep the passwords for ${isRepair ? "another run" : "a second pass"} until`} name="keepSecretsUntil" type="date" required={false} value={until}
            min={[inDays(1), keptDay].filter(Boolean).sort()[0]} max={[inDays(13), keptDay].sort()[1]}
            onChange={(event) => setUntil(event.target.value)}
            hint={`Leave empty to delete them when the run ends. ${isRepair ? "" : "A second pass copies the mail that arrives while you switch to the new mailbox. "}Days are counted in UTC.`}
          />
        </div>

        <details open={isPart} className="rounded-[var(--radius)] border border-border p-3">
          <summary className="min-h-6 cursor-pointer text-sm font-medium">Dates, folders and log (optional)</summary>
          <div className="mt-3 space-y-4">
            <div className="grid gap-4 sm:grid-cols-2">
              <Field
                label="Only mail since" name="since" type="date" max="9999-12-31" required={false} defaultValue={migration.since?.slice(0, 10)}
                hint="Optional. This day is included. Days begin at 0:00 UTC."
              />
              <Field
                label="Only mail before" name="before" type="date" max="9999-12-31" required={false} defaultValue={migration.before?.slice(0, 10)}
                hint="Optional. This day is not included."
              />
            </div>
            <AreaField
              label="Include folders" name="includeFolders" defaultValue={lines(migration.includeFolders)}
              hint={migration.dataDeletedAt ? "Any folder choice was deleted with the records of this migration, so these two fields say nothing." : `Optional. Empty means all folders. One folder on each line, with / between the levels, for example Projects/2019. A folder also stands for all folders below it. A folder with / in its own name cannot be entered here.${unchecked}`}
            />
            <AreaField
              label="Exclude folders" name="excludeFolders" defaultValue={lines(migration.excludeFolders)}
              hint={migration.dataDeletedAt ? undefined : `Optional. Written as above. Exclude wins over include.${unchecked}`}
            />
            <div>
              <label className="flex items-start gap-2.5 text-sm">
                <input
                  type="checkbox" name="storeSubjects" defaultChecked={migration.storeSubjects} aria-describedby="subjects-hint"
                  className="mt-0.5 size-4 shrink-0 accent-accent-hover"
                />
                Store message subjects in the log
              </label>
              <p id="subjects-hint" className="ml-6.5 text-xs text-fg-muted">
                Makes a message easier to find in the log. Subjects can contain private information.
              </p>
            </div>
          </div>
        </details>
        {isRepair && isOpen(migration) ? (
          <p className="rounded-[var(--radius)] border border-warning-line bg-warning-bg p-3 text-sm">
            Copying begins at once, without a scan and without a review. If the destination does not take the name of a folder, the name is changed.
          </p>
        ) : null}
        {missing ? <p className="text-xs text-fg-muted">{missing}</p> : null}
      </Form>
    </div>
  );
}
