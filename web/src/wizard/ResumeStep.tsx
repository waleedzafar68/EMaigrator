import { Navigate } from "react-router-dom";
import type { ConnectionView, Migration } from "../api/types";
import { useWizard } from "./useWizard";

type Step = "mode" | "from-to" | "connect/from" | "connect/to" | "scope" | "review" | "run" | "results";

/** Tested, and the password is still there. */
export const isReady = (side: ConnectionView | null) => side?.testOk === true && side.hasSecret;

/** Whether the settings can still be changed. */
export const isOpen = ({ status }: Pick<Migration, "status">) => status === "Draft" || status === "AwaitingApproval";

/** Whether it copies, or will go on to. */
export const isLive = ({ status }: Pick<Migration, "status">) => status === "Running" || status === "Paused";

/** Where a job goes on. A draft: the first step that is not done. */
export function stepFor(m: Migration): Step {
  switch (m.status) {
    case "PreFlight":
    case "AwaitingApproval":
      return "review";
    case "Running":
    case "Paused":
      return "run";
    case "Completed":
    case "Partial":
    case "Failed":
      return "results";
    case "Cancelled":
      return m.startedAt ? "results" : "run"; // one that never ran has no results
    case "Draft":
      if (!m.from || !m.to) return m.wizardStep > 1 ? "from-to" : "mode";
      if (!isReady(m.connections.from)) return "connect/from";
      if (!isReady(m.connections.to)) return "connect/to";
      // A reconcile has no review. It starts from the scope.
      return m.mailboxCount === 0 || m.mode === "reconcile" ? "scope" : "review";
  }
}

export function ResumeStep() {
  const { migration } = useWizard();
  return <Navigate to={stepFor(migration)} replace />;
}
