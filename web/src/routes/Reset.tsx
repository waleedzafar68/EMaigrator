import { useState } from "react";
import { Link, useNavigate } from "react-router-dom";
import { requestReset, resetPassword } from "../api/auth";
import { Field, Form, NewPasswordField } from "../components/Field";
import { OpenPage } from "../components/OpenPage";
import { useFragment } from "../lib/useFragment";

export function Reset() {
  const code = useFragment().get("code");
  return code ? <NewPassword key={code} code={code} /> : <AskForLink />;
}

function AskForLink() {
  const [asked, setAsked] = useState(false);
  return (
    <OpenPage title="Forgot your password?">
      <Form
        submit="Send a link"
        notice={asked
          ? "If this address has an account, there is a reset link for it. It works for 1 hour. "
            + "No mail? Ask the person who runs the server. "
            + 'Without a mail server the link is in the server output, after "Reset link:".'
          : undefined}
        work={({ email }) => requestReset({ email })}
        done={() => setAsked(true)}
      >
        <Field label="Email" name="email" type="email" autoComplete="username" />
      </Form>
      <p className="text-sm"><Link to="/login" className="text-accent-hover underline">Back to sign-in</Link></p>
    </OpenPage>
  );
}

function NewPassword({ code }: { code: string }) {
  const navigate = useNavigate();
  return (
    <OpenPage title="Set a new password">
      <Form
        submit="Change password"
        texts={{ NOT_FOUND: "This link was used already, or it is too old. Ask for a new one." }}
        work={({ password }) => resetPassword({ code, password })}
        done={() => navigate("/login", { replace: true, state: { notice: "Password changed. Sign in." } })}
      >
        <NewPasswordField label="New password" />
      </Form>
      {/* No Link: only a new page forgets the code. */}
      <p className="text-sm"><a href="/reset" className="text-accent-hover underline">Ask for a new link</a></p>
      <p className="text-sm"><Link to="/login" className="text-accent-hover underline">Back to sign-in</Link></p>
    </OpenPage>
  );
}
