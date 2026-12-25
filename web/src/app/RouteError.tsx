import { isRouteErrorResponse, Link, useRouteError } from "react-router-dom";
import { ErrorAlert } from "../components/ErrorAlert";

/** In place of a page that broke while it was drawn, or that does not exist. */
export function RouteError() {
  const error = useRouteError();
  const unknown = isRouteErrorResponse(error) && error.status === 404;
  return (
    <div className="mx-auto max-w-[560px] space-y-4 p-6">
      <ErrorAlert
        message={
          unknown
            ? "There is no page at this address."
            : "This page cannot be shown. Reload it, or go to the dashboard. Your migrations are not affected."
        }
        technicalDetail={!unknown && error instanceof Error ? error.message : null}
      />
      <Link to="/" className="text-accent hover:underline">Go to the dashboard</Link>
    </div>
  );
}
