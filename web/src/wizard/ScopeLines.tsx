import type { FolderPath, Migration } from "../api/types";
import { day, some } from "./format";

type Scope = Pick<Migration, "since" | "before" | "includeFolders" | "excludeFolders">;

export const hasLimits = ({ since, before, includeFolders, excludeFolders }: Scope) =>
  Boolean(since || before || includeFolders.length || excludeFolders.length);

const folders = (paths: FolderPath[]) => `${some(paths.map((path) => path.join(" › ")))} (${paths.length > 1 ? "each " : ""}with all subfolders)`;

/** Which part of the mail is copied. Nothing when it is all of it. */
export const scopeLines = ({ since, before, includeFolders, excludeFolders }: Scope): string[] => [
  ...(since ? [`Only mail since ${day(since)}`] : []),
  ...(before ? [`Only mail before ${day(before)}`] : []),
  ...(includeFolders.length ? [`Only these folders: ${folders(includeFolders)}`] : []),
  ...(excludeFolders.length ? [`Not these folders: ${folders(excludeFolders)}`] : []),
];

export const ScopeLines = (scope: Scope) => scopeLines(scope).map((line) => <p key={line}>{line}</p>);
