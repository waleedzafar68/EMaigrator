import type { ConnectionView, ScopeRequest } from "../api/types";

/** Beyond this the passwords come from a CSV file: nobody types so many, and no page draws so many fields well. */
export const MOST_FIELDS = 200;

/** One secret does not open every mailbox of this source: each has its own password. */
export const hasOwnPasswords = (source: ConnectionView | null) => source?.auth === "ImapBasic";

/** The connection that passwords were typed for. The server takes them for no other one. */
export const typedFor = ({ auth, settings }: ConnectionView): ScopeRequest["sourceConnection"] => ({ auth, settings });

/** The server compares addresses so. */
export const isSameAddress = (one: string | undefined, other: string) => one?.toLowerCase() === other.toLowerCase();

export function csvForm(file: File, scope: ScopeRequest) {
  const form = new FormData();
  form.append("file", file);
  form.append("scope", JSON.stringify(scope));
  return form;
}
