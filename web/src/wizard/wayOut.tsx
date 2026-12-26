import { Link } from "react-router-dom";
import type { ApiError } from "../api/client";
import type { Migration } from "../api/types";
import { isReady } from "./ResumeStep";

/** The page that can remove the reason of a refusal. */
export function wayOut({ code }: ApiError, { id, connections }: Migration) {
  const to = (step: string, text: string) => (
    <Link to={`/migrations/${id}${step}`} className="text-accent-hover underline">{text}</Link>
  );
  switch (code) {
    case "INVALID_STATE":
    case "NOT_FOUND": // deleted in another window
      return to("", "See where this migration is now");
    case "CONNECTION_NOT_TESTED":
      return isReady(connections.from) && !isReady(connections.to)
        ? to("/connect/to", "Connect the destination")
        : to("/connect/from", "Connect the source");
    case "NO_MAILBOXES":
      return to("/scope", "Choose the mailboxes");
    default:
      return null;
  }
}
