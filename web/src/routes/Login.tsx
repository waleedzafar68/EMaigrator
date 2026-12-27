import { useState } from "react";
import { Link, useLocation, useNavigate } from "react-router-dom";
import { login } from "../api/auth";
import { Field, Form } from "../components/Field";
import { OpenPage } from "../components/OpenPage";

/** A path of this app, read as a browser reads it: "//", "/\" and a "/" with a tab and one more "/" lead to another host. */
const isOurs = (path: unknown): path is string =>
  typeof path === "string" && path.startsWith("/") && URL.canParse(path, location.origin) && new URL(path, location.origin).origin === location.origin;

export function Login() {
  const navigate = useNavigate();
  const state = useLocation().state as { notice?: string; from?: unknown } | null;
  const from = isOurs(state?.from) ? state.from : "/"; // where the session ended
  const [tried, setTried] = useState(false);
  return (
    <OpenPage title="Sign in">
      <Form
        submit="Sign in"
        notice={tried ? undefined : state?.notice}
        texts={{
          INVALID_CREDENTIALS:
            "Wrong email or password. After several wrong tries the right password is refused too, for up to 15 minutes.",
        }}
        work={({ email, password }) => {
          setTried(true);
          return login({ email, password });
        }}
        done={() => navigate(from, { replace: true })}
      >
        <Field label="Email" name="email" type="email" autoComplete="username" />
        <Field label="Password" name="password" type="password" autoComplete="current-password" />
      </Form>
      <p className="text-sm"><Link to="/reset" className="text-accent-hover underline">Forgot password?</Link></p>
      <p className="text-sm"><Link to="/register" className="text-accent-hover underline">First time here? Enter your setup or invite code</Link></p>
    </OpenPage>
  );
}
