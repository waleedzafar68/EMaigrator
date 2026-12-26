import { createBrowserRouter } from "react-router-dom";
import { setUnauthorizedHandler } from "../api/client";
import { AppShell } from "../components/AppShell";
import { Dashboard } from "../routes/Dashboard";
import { Invite } from "../routes/Invite";
import { Login } from "../routes/Login";
import { NotFound } from "../routes/NotFound";
import { Register } from "../routes/Register";
import { Reset } from "../routes/Reset";
import { Results } from "../routes/Results";
import { ResumeStep } from "../wizard/ResumeStep";
import { NewMigrationRedirect, WizardShell } from "../wizard/WizardShell";
import { StepMode } from "../wizard/StepMode";
import { StepFromTo } from "../wizard/StepFromTo";
import { StepConnect } from "../wizard/StepConnect";
import { StepScope } from "../wizard/StepScope";
import { StepReview } from "../wizard/StepReview";
import { StepRun } from "../wizard/StepRun";
import { RouteError } from "./RouteError";

export const router = createBrowserRouter([
  { path: "/login", element: <Login />, errorElement: <RouteError /> },
  { path: "/register", element: <Register />, errorElement: <RouteError /> },
  { path: "/reset", element: <Reset />, errorElement: <RouteError /> },
  {
    path: "/",
    element: <AppShell />,
    errorElement: <RouteError />,
    children: [
      {
        // A page that breaks leaves the frame around it alone.
        errorElement: <RouteError />,
        children: [
          { index: true, element: <Dashboard /> },
          { path: "invite", element: <Invite /> },
          { path: "migrations/new", element: <NewMigrationRedirect /> },
          {
            path: "migrations/:id",
            element: <WizardShell />,
            children: [
              { index: true, element: <ResumeStep /> },
              { path: "mode", element: <StepMode /> },
              { path: "from-to", element: <StepFromTo /> },
              { path: "connect/from", element: <StepConnect key="from" side="from" /> },
              { path: "connect/to", element: <StepConnect key="to" side="to" /> },
              { path: "scope", element: <StepScope /> },
              { path: "review", element: <StepReview /> },
              { path: "run", element: <StepRun /> },
            ],
          },
          { path: "migrations/:id/results", element: <Results /> },
        ],
      },
    ],
  },
  { path: "*", element: <NotFound /> },
]);

// Any 401 leads to sign-in, but not away from a page that needs no session, for example after a wrong password.
setUnauthorizedHandler(() => {
  const { pathname, search } = router.state.location;
  if (!/^\/(login|register|reset)\/?$/i.test(pathname)) {
    void router.navigate("/login", { replace: true, state: { from: pathname + search } });
  }
});
