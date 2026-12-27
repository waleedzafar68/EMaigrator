import type { FolderPath, Migration } from "../api/types";
import { day, some } from "./format";

type Scope = Pick<Migration, "since" | "before" | "includeFolders" | "excludeFolders">;

export const hasLimits = ({ since, before, includeFolders, excludeFolders }: Scope) =>
  Boolean(since || before || includeFolders.length || excludeFolders.length);

const folders = (paths: FolderPath[]) => some(paths.map((path) => path.join("/")));

/** Which part of the mail is copied. Nothing when it is all of it. */
export const ScopeLines = ({ since, before, includeFolders, excludeFolders }: Scope) => (
  <>
    {since ? <p>Only mail since {day(since)}</p> : null}
    {before ? <p>Only mail before {day(before)}</p> : null}
    {includeFolders.length ? <p>Only these folders: {folders(includeFolders)}</p> : null}
    {excludeFolders.length ? <p>Not these folders: {folders(excludeFolders)}</p> : null}
  </>
);
