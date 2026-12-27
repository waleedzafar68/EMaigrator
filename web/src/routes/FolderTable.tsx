import { Fragment, useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { FolderPath, FolderResult } from "../api/types";
import { ExplainedAlert } from "../components/ErrorAlert";
import { Button } from "../components/ui/button";
import { count } from "../wizard/format";
import { AskLocalAi } from "./AskLocalAi";

const PAGE = 100;
/** Nobody has to look for something when all is well. */
const FEW = 10;

export const pathText = (path: FolderPath) => path.join(" › ");

/** The same on the page. Each level by itself, or a name in Arabic changes the order of the others. */
export const PathName = ({ path }: { path: FolderPath }) => <span>{path.map((name, i) => <Fragment key={i}>{i ? " › " : ""}<bdi>{name}</bdi></Fragment>)}</span>;

/** `null` when the copy has the name of its source. */
export const newPath = (source: FolderPath, dest: FolderPath) =>
  source.length === dest.length && source.every((name, i) => name === dest[i]) ? null : dest;

const hasProblem = ({ error, sourceCount, destMissing, failed }: FolderResult) => Boolean(error || sourceCount === null || destMissing || failed);

interface Props {
  folders: FolderResult[];
  /** The address of each mailbox, when there is more than one. */
  sources: Map<string, string> | null;
  /** Some arrived after a run had listed it. */
  hasNewMail: boolean;
  /** Only mail of some dates is copied. */
  hasDates: boolean;
  /** The job, when a local model can be asked about its errors. */
  aiJob: string | null;
}

export function FolderTable({ folders, sources, hasNewMail, hasDates, aiJob }: Props) {
  const [more, setMore] = useState(0);
  const body = useRef<HTMLTableSectionElement>(null);
  if (!folders.length) return null;
  const isCounted = folders.some(({ sourceCount }) => sourceCount !== null);
  const isWell = !folders.some(hasProblem);
  const isMixed = !isWell && !folders.every(hasProblem);
  const shown = (isWell && !hasNewMail ? FEW : PAGE) + more;
  const isFirst = isWell ? ({ sourceCount }: FolderResult) => Boolean(sourceCount) : hasProblem;
  // The box above leads here for those that could not be read.
  const rows = [...folders.filter(({ error }) => error), ...folders.filter((folder) => !folder.error && isFirst(folder)), ...folders.filter((folder) => !folder.error && !isFirst(folder))];

  function showMore() {
    flushSync(() => setMore(more + PAGE));
    (body.current?.rows[shown] as HTMLElement | undefined)?.focus(); // the button is far below now, or gone
  }

  return (
    <section className="space-y-3">
      <div>
        <h3 id="folders" tabIndex={-1} className="font-semibold outline-none!">Folders</h3>
        <p className="text-sm text-fg-muted">
          {rows.length > shown ? `The first ${shown.toLocaleString()} of ${count(rows.length, "folder")}.` : `${count(rows.length, "folder")}.`}
          {isMixed ? " Folders with a problem come first." : ""}
          {isWell && !hasNewMail && rows.length > shown ? " No folder has a missing or a failed message." : ""}
        </p>
      </div>
      <div role="region" aria-labelledby="folders" tabIndex={0} className="overflow-x-auto rounded-[var(--radius)] border border-border bg-surface-raised">
        <table className="w-full text-left text-sm">
          <thead>
            <tr className="border-b border-border text-xs text-fg-muted max-sm:sr-only [&>*]:px-3 [&>*]:py-2 [&>*]:font-medium">
              <th scope="col">Folder</th>
              {["In source", "Found at destination", "Missing at destination", "Failed"].map((head) => (
                <th key={head} scope="col" className="text-right max-sm:hidden">{head}</th>
              ))}
            </tr>
          </thead>
          <tbody ref={body}>
            {rows.slice(0, shown).map((folder) => {
              const { mailboxId, source, dest, migrated, skipped, sourceCount, destFound, destMissing, toCompare, error } = folder;
              const failed = folder.failed - toCompare;
              const path = migrated + skipped ? newPath(source, dest) : null;
              const isChecked = sourceCount !== null && destFound !== null && destMissing !== null;
              const cell = "mono text-right max-sm:hidden";
              return (
                <tr key={`${mailboxId} ${JSON.stringify(source)}`} tabIndex={-1} className="border-b border-border align-top last:border-0 [&>*]:px-3 [&>*]:py-2">
                  <th scope="row" className="font-medium sm:min-w-40 [overflow-wrap:anywhere]">
                    <PathName path={source} />
                    {path ? <span className="block text-xs font-normal text-fg-muted">copied to <PathName path={path} /></span> : null}
                    {sources ? <span className="block text-xs font-normal text-fg-muted">{sources.get(mailboxId)}</span> : null}
                    {toCompare ? <span className="block font-normal text-warning">{count(toCompare, "message")} to compare by hand</span> : null}
                    <div className="font-normal sm:hidden">
                      {error ? <ExplainedAlert error={error} isQuiet><AskLocalAi jobId={aiJob} error={error} /></ExplainedAlert>
                        : isChecked ? <>
                            <span className="block">{sourceCount.toLocaleString()} in source, {destFound.toLocaleString()} found at destination</span>
                            {destMissing ? <span className="block text-error">{destMissing.toLocaleString()} missing at destination</span> : null}
                          </>
                        : "Not checked"}
                      {failed ? <span className="block text-error">{failed.toLocaleString()} failed</span> : null}
                    </div>
                  </th>
                  {error ? <td colSpan={3} className="max-sm:hidden"><ExplainedAlert error={error} isQuiet><AskLocalAi jobId={aiJob} error={error} /></ExplainedAlert></td>
                    : isChecked ? <>
                        <td className={cell}>{sourceCount.toLocaleString()}</td>
                        <td className={cell}>{destFound.toLocaleString()}</td>
                        <td className={`${cell} ${destMissing ? "text-error" : ""}`}>{destMissing.toLocaleString()}</td>
                      </>
                    : <td colSpan={3} className="text-right text-fg-muted max-sm:hidden">Not checked</td>}
                  <td className={`${cell} ${failed ? "text-error" : ""}`}>{failed.toLocaleString()}</td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      {rows.length > shown ? <Button type="button" variant="outline" size="sm" className="print:hidden" onClick={showMore}>Show more folders</Button> : null}
      {folders.some(({ destMissing, failed, toCompare }) => destMissing || failed > toCompare) ? (
        <p className="text-sm text-fg-muted">
          Missing at destination: messages that were copied and are not there any more. Messages that could not be copied are under Failed.
        </p>
      ) : null}
      {hasDates && isCounted ? <p className="text-sm text-fg-muted">In source counts only mail inside the dates that this migration covers.</p> : null}
      {folders.some(({ sourceCount, destFound }) => sourceCount !== null && destFound !== null && destFound > sourceCount) ? (
        <p className="text-sm text-fg-muted">Found at destination can be higher than In source: mail that is no longer in the source folder is still counted.</p>
      ) : null}
      {hasNewMail && isCounted ? (
        <p className="text-sm text-fg-muted">
          In source can be higher than Found at destination: it also counts mail that arrived or was moved there after this run had read its list of messages.
          {" "}Another run copies mail that you moved to another folder in between to that folder too.
        </p>
      ) : null}
    </section>
  );
}
