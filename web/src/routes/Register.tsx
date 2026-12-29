import { Link, useNavigate } from "react-router-dom";
import { register } from "../api/auth";
import { ApiError } from "../api/client";
import { Field, Form, NewPasswordField } from "../components/Field";
import { OpenPage } from "../components/OpenPage";
import { useFragment } from "../lib/useFragment";

const refused = {
  setup: 'This setup link is no longer valid. Use the newest one in the server output, after "Setup link:". '
    + "No link there? Restart the server. If there is an account already, sign in.",
  invite: "This link is no longer valid. Ask your admin for a new one.",
  typed: "This code is not valid. Check that you copied all of it. For a new installation, use the newest setup link "
    + "in the server output. If you were invited, ask your admin for a new link.",
};

export function Register() {
  const navigate = useNavigate();
  const link = useFragment();
  const setup = link.get("setup");
  const invite = link.get("invite");
  const fromLink = setup || invite;
  return (
    <OpenPage title={setup ? "Create your admin account" : "Create your account"}>
      {invite ? (
        <p className="text-sm">You are invited to EMaigrator. It copies mailboxes from one mail provider to another.</p>
      ) : null}
      <Form
        key={fromLink}
        submit="Create account"
        texts={{ REGISTRATION_CLOSED: refused[setup ? "setup" : invite ? "invite" : "typed"] }}
        work={async ({ code: typed = "", email, password, organizationName }) => {
          // People paste the whole link too, with blanks where a terminal wrapped it. A code holds no "=".
          const code = fromLink || typed.slice(typed.lastIndexOf("=") + 1).replace(/\s/g, "");
          if (!code) {
            const text = "There is no code in this text. Paste your whole link, or the part after the = sign.";
            throw new ApiError(400, text, { fields: { code: [text] } });
          }
          return register({ code, email, password, organizationName });
        }}
        done={() => navigate("/", { replace: true })}
      >
        {fromLink ? null : (
          <Field
            label="Setup or invite code" name="code" autoComplete="off"
            hint={
              "Paste your whole link, or the part after the = sign. "
              + 'For a new installation the link is in the server output, after "Setup link:".'
            }
          />
        )}
        <Field
          label="Email" name="email" type="email" autoComplete="username" isRule
          hint={invite ? "Use the address that your invite was made for." : undefined}
        />
        {invite ? null : (
          <Field
            label="Organization name (optional)" name="organizationName" autoComplete="organization" required={false}
            hint={setup ? undefined : "Only for a setup code."}
          />
        )}
        <NewPasswordField label="Password" />
      </Form>
      <p className="text-sm"><Link to="/login" className="text-accent-hover underline">Already have an account? Sign in</Link></p>
    </OpenPage>
  );
}
