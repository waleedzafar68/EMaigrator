import { useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { FolderPath, FolderResult } from "../api/types";
import { HelpLink } from "../components/ErrorAlert";
import { Button } from "../components/ui/button";
import { count } from "../wizard/format";

const PAGE = 100;

export const pathText = (path: FolderPath) => path.join(" › ");

/** `null` when the copy has the name of its source. */
export const newName = (source: FolderPath, dest: FolderPath) =>
  source.length === dest.length && source.every((name, i) => name === dest[i]) ? null : pathText(dest);

const hasProblem = ({ error, destMissing, failed }: FolderResult) => Boolean(error || destMissing || failed);

/** `sources`: the address of each mailbox, when there is more than one. */
export function FolderTable({ folders, sources }: { folders: FolderResult[]; sources: Map<string, string> | null }) {
  const [shown, setShown] = useState(PAGE);
  const body = useRef<HTMLTableSectionElement>(null);
  if (!folders.length) return null;
  const isMixed = folders.some(hasProblem) && !folders.every(hasProblem);
  const rows = [...folders.filter(hasProblem), ...folders.filter((folder) => !hasProblem(folder))];

  function showMore() {
    flushSync(() => setShown(shown + PAGE));
    (body.current?.rows[shown] as HTMLElement | undefined)?.focus(); // the button is far below now, or gone
  }

  return (
    <section className="space-y-3">
      <div>
        <h3 id="folders" className="font-semibold">Folders</h3>
        <p className="text-sm text-fg-muted">
          {rows.length > shown ? `The first ${shown.toLocaleString()} of ${count(rows.length, "folder")}.` : `${count(rows.length, "folder")}.`}
          {isMixed ? " Folders with a problem come first." : ""}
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
              const { mailboxId, source, dest, sourceCount, destFound, destMissing, failed, error } = folder;
              const name = newName(source, dest);
              const isChecked = sourceCount !== null && destFound !== null && destMissing !== null;
              const cell = "mono text-right max-sm:hidden";
              return (
                <tr key={`${mailboxId} ${JSON.stringify(source)}`} tabIndex={-1} className="border-b border-border align-top last:border-0 [&>*]:px-3 [&>*]:py-2">
                  <th scope="row" className="font-medium sm:min-w-40 [overflow-wrap:anywhere]">
                    <span dir="auto">{pathText(source)}</span>
                    {name ? <span className="block text-xs font-normal text-fg-muted">copied to <span dir="auto">{name}</span></span> : null}
                    {sources ? <span className="block text-xs font-normal text-fg-muted">{sources.get(mailboxId)}</span> : null}
                    <span className="block font-normal sm:hidden">
                      {error ? <Refusal error={error} />
                        : isChecked ? <>
                            <span className="block">{sourceCount.toLocaleString()} in source now, {destFound.toLocaleString()} found at destination</span>
                            {destMissing ? <span className="block text-error">{destMissing.toLocaleString()} missing at destination</span> : null}
                          </>
                        : "Not checked"}
                      {failed ? <span className="block text-error">{failed.toLocaleString()} failed</span> : null}
                    </span>
                  </th>
                  {error ? <td colSpan={3} className="max-sm:hidden"><Refusal error={error} /></td>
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
      {rows.length > shown ? <Button type="button" variant="outline" size="sm" onClick={showMore}>Show more folders</Button> : null}
      <p className="text-sm text-fg-muted">
        Missing at destination: messages that were copied and are not there any more. Messages that could not be copied are under Failed.
      </p>
    </section>
  );
}

const Refusal = ({ error }: { error: NonNullable<FolderResult["error"]> }) => (
  <>
    <span className="block">{error.diagnosis}</span>
    <span className="block">{error.suggestion}</span>
    {error.helpUrl ? <HelpLink href={error.helpUrl}>Read the guide</HelpLink> : null}
  </>
);
