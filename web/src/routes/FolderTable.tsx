import { Fragment, useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { FolderPath, FolderResult } from "../api/types";
import { ExplainedAlert } from "../components/ErrorAlert";
import { Button } from "../components/ui/button";
import { count } from "../wizard/format";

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

/** `sources`: the address of each mailbox, when there is more than one. `hasNewMail`: some arrived after a run had listed it. */
export function FolderTable({ folders, sources, hasNewMail }: { folders: FolderResult[]; sources: Map<string, string> | null; hasNewMail: boolean }) {
  const [more, setMore] = useState(0);
  const body = useRef<HTMLTableSectionElement>(null);
  if (!folders.length) return null;
  const isWell = !folders.some(hasProblem);
  const isMixed = !isWell && !folders.every(hasProblem);
  const shown = (isWell && !hasNewMail ? FEW : PAGE) + more;
  const isFirst = isWell ? ({ sourceCount }: FolderResult) => Boolean(sourceCount) : hasProblem;
  const rows = [...folders.filter(isFirst), ...folders.filter((folder) => !isFirst(folder))];

  function showMore() {
    flushSync(() => setMore(more + PAGE));
    (body.current?.rows[shown] as HTMLElement | undefined)?.focus(); // the button is far below now, or gone
  }

  return (
    <section className="space-y-3">
      <div>
        <h3 id="folders" className="font-semibold">Folders</h3>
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
              {["In source now", "Found at destination", "Missing at destination", "Failed"].map((head) => (
                <th key={head} scope="col" className="text-right max-sm:hidden">{head}</th>
              ))}
            </tr>
          </thead>
          <tbody ref={body}>
            {rows.slice(0, shown).map((folder) => {
              const { mailboxId, source, dest, migrated, skipped, sourceCount, destFound, destMissing, failed, error } = folder;
              const path = migrated + skipped ? newPath(source, dest) : null;
              const isChecked = sourceCount !== null && destFound !== null && destMissing !== null;
              const cell = "mono text-right max-sm:hidden";
              return (
                <tr key={`${mailboxId} ${JSON.stringify(source)}`} tabIndex={-1} className="border-b border-border align-top last:border-0 [&>*]:px-3 [&>*]:py-2">
                  <th scope="row" className="font-medium sm:min-w-40 [overflow-wrap:anywhere]">
                    <PathName path={source} />
                    {path ? <span className="block text-xs font-normal text-fg-muted">copied to <PathName path={path} /></span> : null}
                    {sources ? <span className="block text-xs font-normal text-fg-muted">{sources.get(mailboxId)}</span> : null}
                    <div className="font-normal sm:hidden">
                      {error ? <ExplainedAlert error={error} isQuiet />
                        : isChecked ? <>
                            <span className="block">{sourceCount.toLocaleString()} in source now, {destFound.toLocaleString()} found at destination</span>
                            {destMissing ? <span className="block text-error">{destMissing.toLocaleString()} missing at destination</span> : null}
                          </>
                        : "Not checked"}
                      {failed ? <span className="block text-error">{failed.toLocaleString()} failed</span> : null}
                    </div>
                  </th>
                  {error ? <td colSpan={3} className="max-sm:hidden"><ExplainedAlert error={error} isQuiet /></td>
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
      {folders.some(({ destMissing, failed }) => destMissing || failed) ? (
        <p className="text-sm text-fg-muted">
          Missing at destination: messages that were copied and are not there any more. Messages that could not be copied are under Failed.
        </p>
      ) : null}
      {hasNewMail && folders.some(({ sourceCount }) => sourceCount !== null) ? (
        <p className="text-sm text-fg-muted">
          In source now can be higher than Found at destination: it also counts mail that arrived or was moved there after this run had listed the folder.
        </p>
      ) : null}
    </section>
  );
}
