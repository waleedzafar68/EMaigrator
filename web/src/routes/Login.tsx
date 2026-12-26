import { Link, useLocation, useNavigate } from "react-router-dom";
import { login } from "../api/auth";
import { Field, Form } from "../components/Field";
import { OpenPage } from "../components/OpenPage";

export function Login() {
  const navigate = useNavigate();
  const state = useLocation().state as { notice?: string } | null;
  return (
    <OpenPage title="Sign in">
      <Form
        submit="Sign in"
        notice={state?.notice}
        texts={{ INVALID_CREDENTIALS: "Wrong email or password." }}
        work={({ email, password }) => login({ email, password })}
        done={() => navigate("/", { replace: true })}
      >
        <Field label="Email" name="email" type="email" autoComplete="username" />
        <Field label="Password" name="password" type="password" autoComplete="current-password" />
      </Form>
      <p className="text-sm"><Link to="/reset" className="text-accent-hover underline">Forgot password?</Link></p>
      <p className="text-sm"><Link to="/register" className="text-accent-hover underline">New installation? Enter the setup code</Link></p>
    </OpenPage>
  );
}
