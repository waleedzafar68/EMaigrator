import { Navigate, useOutletContext } from "react-router-dom";
import type { ConnectionView, Migration } from "../api/types";
import { Skeleton } from "../components/states/Skeleton";

type Step = "mode" | "from-to" | "connect/from" | "connect/to" | "scope" | "review" | "run" | "results";

const isReady = (side: ConnectionView | null) => side?.testOk === true && side.hasSecret;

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
    case "Cancelled":
      return "results";
    case "Draft":
      if (!m.from || !m.to) return m.wizardStep > 1 ? "from-to" : "mode";
      if (!isReady(m.connections.from)) return "connect/from";
      if (!isReady(m.connections.to)) return "connect/to";
      // A reconcile has no review. It starts from the scope.
      return m.mailboxCount === 0 || m.mode === "reconcile" ? "scope" : "review";
  }
}

export function ResumeStep() {
  const { migration, isFresh } = useOutletContext<{ migration: Migration; isFresh: boolean }>();
  if (!isFresh) return <Skeleton label="Loading" />;
  return <Navigate to={stepFor(migration)} replace />;
}
