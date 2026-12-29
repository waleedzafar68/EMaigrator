import { Link, useRouteError } from "react-router-dom";
import { ErrorAlert } from "../components/ErrorAlert";

/** In place of a page that broke while it was drawn. */
export function RouteError() {
  const error = useRouteError();
  return (
    <div className="mx-auto max-w-[560px] space-y-4 p-6">
      <ErrorAlert
        message="This page cannot be shown. Reload it, or go to your migrations. They are not affected."
        technicalDetail={error instanceof Error ? error.message : null}
      />
      <Link to="/" className="text-accent-hover underline">Go to your migrations</Link>
    </div>
  );
}
