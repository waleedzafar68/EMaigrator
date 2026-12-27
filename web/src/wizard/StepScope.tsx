import { useCallback, useEffect, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import { Trash2 } from "lucide-react";
import { ApiError } from "../api/client";
import { getMailboxes, putScope, reconcile } from "../api/migrations";
import type { FolderPath, MailboxPair, Migration, ScopeRequest } from "../api/types";
import { CsvField } from "../components/CsvField";
import { ErrorAlert } from "../components/ErrorAlert";
import { AreaField, Choices, Field, Form } from "../components/Field";
import { errorAlertProps } from "../components/states/fromApiError";
import { Skeleton } from "../components/states/Skeleton";
import { Button } from "../components/ui/button";
import { csvForm, hasOwnPasswords, isSameAddress, MOST_FIELDS, typedFor } from "../lib/passwords";
import { useAction } from "../lib/useAction";
import { count } from "./format";
import { isOpen } from "./ResumeStep";
import { useWizard } from "./useWizard";
import { wayOut } from "./wayOut";

/** Its key goes with it: a password must never move to the pair that takes its place in the list. */
interface Row { key: number; sourceMailbox: string; destMailbox: string }

const passwordOf = ({ key }: Row) => `password-${key}`;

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

export function StepScope() {
  const { migration, setMigration } = useWizard();
  const { id, connections, keepSecretsUntil } = migration;
  const navigate = useNavigate();
  const isRepair = migration.mode === "reconcile";
  const unchecked = isRepair ? " A wrong name is not reported before the start." : "";
  // As the page got it, not from a later answer: what is typed here is for this server.
  const [source] = useState(connections.from);
  const needsPasswords = hasOwnPasswords(source);
  const [isBatch, setIsBatch] = useState(migration.isBatch);
  /** null: the saved ones are not read yet. */
  const [pairs, setPairs] = useState<Row[] | null>(migration.isBatch ? null : []);
  /** The source mailboxes that the server has. It saves none without a password. */
  const [saved, setSaved] = useState<string[]>([]);
  const lastKey = useRef(0);
  const [file, setFile] = useState<File | null>(null);
  const [notice, setNotice] = useState<string>();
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
      setPairs(all.map(({ source, dest }) => ({ key: ++lastKey.current, sourceMailbox: source, destMailbox: dest })));
      setSaved(all.map((box) => box.source.toLowerCase()));
    }),
    [run, id],
  );
  useEffect(() => { if (!pairs) void readPairs(); }, [pairs, readPairs]);

  const upload = isBatch ? file : null;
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
    setTyped({ sourceMailbox: "", destMailbox: "" });
    firstInput.current?.focus();
  }

  async function save(values: Record<string, string>) {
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
      // Not on this page. The server refuses a time that has passed.
      keepSecretsUntil: keepSecretsUntil && Date.parse(keepSecretsUntil) > Date.now() ? keepSecretsUntil : null,
      ...(source && hasPasswords ? { sourceConnection: typedFor(source) } : {}),
    };
    if (upload) return putScope(id, csvForm(upload, scope));
    const job = await putScope(id, scope).catch((refused: unknown) => { throw atItsField(refused, rows); });
    if (!isRepair) return job;
    if (job.mode !== migration.mode || accounts(job) !== accounts(migration)) {
      setMigration(job);
      throw new ApiError(409, "This migration was changed in another window. Check it again, then start.");
    }
    const started = await reconcile(id);
    if (!page.current) setMigration(started); // the person is at another step, which must not stay open
    return started;
  }

  /** What stands below an empty field. */
  function stateOf({ sourceMailbox }: Row) {
    if (!connections.from?.hasSecret) return undefined; // the passwords went with it
    if (saved.includes(sourceMailbox.toLowerCase())) return "Password saved. Leave it empty to keep it.";
    return isSameAddress(source?.settings.accountEmail, sourceMailbox) ? "Leave it empty to use the password of the source connection." : undefined;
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
        submit={isRepair && !upload ? "Start check and repair" : "Continue"}
        waiting={isRepair && !upload ? "Starting…" : "Saving…"}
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
          setFile(null);
          fileInput.current!.value = "";
        }}
        wayOut={(refused) => wayOut(refused, migration)}
      >
        <Choices
          name="isBatch" label="Mailboxes" value={isBatch ? "many" : "one"} onChange={(value) => setIsBatch(value === "many")}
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

        {isBatch ? (
          <div className="space-y-4 rounded-[var(--radius)] border border-border p-3">
            <CsvField
              ref={fileInput} hasPasswords={needsPasswords}
              hint="Up to 5 MiB and 10,000 pairs. Continue reads the file. Its pairs replace the list below."
              onFile={(chosen) => {
                setFile(chosen);
                if (chosen) setNotice(undefined);
              }}
            />
            {needsPasswords ? (
              <p className="text-sm">Each source mailbox signs in with its own password. <span>Passwords are kept encrypted and deleted when the run ends.</span></p>
            ) : null}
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
            {pairs?.length ? (
              <div className="overflow-x-auto">
                <table className="w-full text-sm">
                  <thead className={needsPasswords ? "max-sm:sr-only" : undefined}>
                    <tr className="border-b border-border text-left text-xs text-fg-muted">
                      <th className="py-2 pr-3">Source mailbox</th><th className="py-2 pr-3">Destination mailbox</th>
                      {needsPasswords ? <th className="py-2 pr-3">Password</th> : null}
                      <th><span className="sr-only">Remove</span></th>
                    </tr>
                  </thead>
                  <tbody>
                    {pairs.slice(0, MOST_FIELDS).map((pair) => (
                      <tr key={pair.key} className={`border-b border-border last:border-0 ${needsPasswords ? "align-top max-sm:relative max-sm:block max-sm:py-2 max-sm:pr-10 max-sm:*:block" : ""}`}>
                        <td className={`mono py-1 pr-3 [overflow-wrap:anywhere] ${needsPasswords ? "sm:pt-2.5" : ""}`}>{pair.sourceMailbox}</td>
                        <td className={`mono py-1 pr-3 [overflow-wrap:anywhere] ${needsPasswords ? "sm:pt-2.5" : ""}`}>
                          {needsPasswords ? <span className="font-sans text-xs text-fg-muted sm:hidden">to </span> : null}{pair.destMailbox}
                        </td>
                        {needsPasswords ? (
                          <td className="py-1 pr-3 sm:w-64 sm:[&_label]:sr-only">
                            <Field
                              name={passwordOf(pair)} label="Password" aria-label={`Password for ${pair.sourceMailbox}`} type="password"
                              autoComplete="new-password" required={false} hint={stateOf(pair)}
                            />
                          </td>
                        ) : null}
                        <td className={`text-right ${needsPasswords ? "py-1 max-sm:absolute max-sm:top-1 max-sm:right-0" : ""}`}>
                          <Button
                            type="button" variant="ghost" size="icon-sm" aria-label={`Remove ${pair.sourceMailbox}`}
                            onClick={() => {
                              setPairs(pairs.filter(({ key }) => key !== pair.key));
                              firstInput.current?.focus();
                            }}
                          >
                            <Trash2 aria-hidden />
                          </Button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
                {pairs.length > MOST_FIELDS ? (
                  <div className="mt-2 text-sm text-fg-muted">
                    <p>The first {MOST_FIELDS} of {count(pairs.length, "pair")}. All are part of the migration.</p>
                    {needsPasswords ? <p>The passwords of the others can only come from a CSV file.</p> : null}
                  </div>
                ) : null}
              </div>
            ) : null}
          </div>
        ) : null}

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
              hint={`Optional. Empty means all folders. One folder on each line, with / between the levels, for example Projects/2019. A folder also stands for all folders below it. A folder with / in its own name cannot be entered here.${unchecked}`}
            />
            <AreaField
              label="Exclude folders" name="excludeFolders" defaultValue={lines(migration.excludeFolders)}
              hint={`Optional. Written as above. Exclude wins over include.${unchecked}`}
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
