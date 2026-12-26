import { useRef, useState } from "react";
import { useOutletContext } from "react-router-dom";
import { invite } from "../api/auth";
import type { InviteResponse } from "../api/types";
import { ErrorAlert } from "../components/ErrorAlert";
import { Field, Form } from "../components/Field";
import { Skeleton } from "../components/states/Skeleton";
import { Button } from "../components/ui/button";
import type { useMe } from "../lib/useMe";

export function Invite() {
  const { me, error } = useOutletContext<ReturnType<typeof useMe>>();
  const [made, setMade] = useState<(InviteResponse & { email: string }) | null>(null);
  if (!me && !error) return <Skeleton />;
  if (me && !me.isAdmin) return <ErrorAlert message="Only an admin can invite people. Ask your admin to do it." />;
  return (
    <div className="max-w-[560px] space-y-6">
      <p className="text-sm text-fg-muted">
        Make a link for one person and send it to them yourself. They choose their own password.
      </p>
      <Form
        submit="Make invite link"
        texts={{ EMAIL_TAKEN: "This address has an account already. The person can sign in." }}
        work={async ({ email }) => ({ ...(await invite({ email })), email })}
        done={setMade}
      >
        <Field label="Email" name="email" type="email" autoComplete="off" />
      </Form>
      {made ? <InviteLink key={made.link} {...made} /> : null}
    </div>
  );
}

function InviteLink({ link, expiresAt, email }: InviteResponse & { email: string }) {
  const box = useRef<HTMLDivElement>(null);
  const [said, setSaid] = useState("");
  const opensOnlyThere = ["localhost", "127.0.0.1", "[::1]"].includes(new URL(link).hostname);
  const until = new Date(expiresAt).toLocaleString(undefined, { dateStyle: "long", timeStyle: "short" });

  async function copy() {
    try {
      await navigator.clipboard.writeText(link);
      setSaid(opensOnlyThere ? "Copied." : "Copied. Now send it to your colleague.");
    } catch {
      // Refused, or a page without https, which has no clipboard.
      const input = box.current?.querySelector("input");
      input?.focus();
      input?.select();
      setSaid("The link is selected. Copy it (Ctrl+C or Cmd+C).");
    }
  }

  return (
    <div ref={box} className="space-y-3 rounded-[var(--radius)] border border-border bg-surface-raised p-4">
      {opensOnlyThere ? (
        <ErrorAlert
          message={
            "This link opens only on the computer that runs the server. To reach it from other computers, put a proxy "
            + "with https in front of it and set public_url in its settings to that https:// address. Restart the "
            + "server, then make a new link."
          }
        />
      ) : (
        <p className="text-sm">Copy this link now. It is not shown again.</p>
      )}
      <Field
        label={`Invite link for ${email}`} name="link" readOnly required={false} autoFocus defaultValue={link}
        hint={`Valid until ${until}.`}
      />
      <div className="flex flex-wrap items-center gap-3">
        <Button type="button" variant="outline" onClick={() => void copy()}>Copy link</Button>
        <p role="status" className="text-sm">{said}</p>
      </div>
    </div>
  );
}
