import { Link, useNavigate } from "react-router-dom";
import { register } from "../api/auth";
import { Field, Form, NewPasswordField } from "../components/Field";
import { OpenPage } from "../components/OpenPage";
import { useFragment } from "../lib/useFragment";

export function Register() {
  const navigate = useNavigate();
  const link = useFragment();
  const setup = link.get("setup");
  const invite = link.get("invite");
  const fromLink = setup || invite;
  return (
    <OpenPage title={setup ? "Create the first admin" : "Create your account"}>
      <Form
        key={fromLink}
        submit="Create account"
        texts={{ REGISTRATION_CLOSED: "This link is no longer valid. Ask your admin for a new one." }}
        work={({ code, email, password, organizationName }) =>
          register({ code: fromLink || code.trim(), email, password, organizationName })}
        done={() => navigate("/", { replace: true })}
      >
        {fromLink ? null : (
          <Field label="Setup or invite code" name="code" autoComplete="off" hint="The part of your link after the = sign." />
        )}
        <Field label="Email" name="email" type="email" autoComplete="username" />
        {invite ? null : (
          <Field
            label="Organization name" name="organizationName" autoComplete="organization" required={false}
            hint={setup ? "Optional." : "Optional. Only for a setup code."}
          />
        )}
        <NewPasswordField label="Password" />
      </Form>
      <p className="text-sm"><Link to="/login" className="text-accent-hover underline">Already have an account? Sign in</Link></p>
    </OpenPage>
  );
}
