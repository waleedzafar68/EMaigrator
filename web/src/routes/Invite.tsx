import { useRef, useState } from "react";
import { useOutletContext } from "react-router-dom";
import { invite } from "../api/auth";
import type { InviteResponse, Me } from "../api/types";
import { ErrorAlert } from "../components/ErrorAlert";
import { Field, Form } from "../components/Field";
import { Button } from "../components/ui/button";

export function Invite() {
  const me = useOutletContext<Me | null>();
  const [made, setMade] = useState<(InviteResponse & { email: string }) | null>(null);
  // The first sentence is the server's text for FORBIDDEN.
  if (me && !me.isAdmin) return <ErrorAlert message="This request is not allowed. Only an admin can invite people." />;
  return (
    <div className="max-w-[560px] space-y-6">
      <p className="text-sm text-fg-muted">
        Make a link for one person and send it to them yourself. They choose their own password.
      </p>
      <Form submit="Make invite link" work={async ({ email }) => ({ ...(await invite({ email })), email })} done={setMade}>
        <Field label="Email" name="email" type="email" autoComplete="off" />
      </Form>
      {made ? <InviteLink key={made.link} {...made} /> : null}
    </div>
  );
}

function InviteLink({ link, expiresAt, email }: InviteResponse & { email: string }) {
  const box = useRef<HTMLDivElement>(null);
  const [said, setSaid] = useState("");
  const until = new Date(expiresAt).toLocaleString(undefined, { dateStyle: "long", timeStyle: "short" });

  async function copy() {
    try {
      await navigator.clipboard.writeText(link);
      setSaid("Copied.");
    } catch {
      // Refused, or a page without https, which has no clipboard.
      const input = box.current?.querySelector("input");
      input?.focus();
      input?.select();
      setSaid("Press Ctrl+C or Cmd+C to copy");
    }
  }

  return (
    <div ref={box} className="space-y-3 rounded-[var(--radius)] border border-border bg-surface-raised p-4">
      <Field
        label="Invite link" name="link" readOnly required={false} autoFocus defaultValue={link}
        hint={`Only for ${email}. Valid until ${until}. Copy it now: it is not shown again.`}
      />
      <div className="flex flex-wrap items-center gap-3">
        <Button type="button" variant="outline" onClick={() => void copy()}>Copy link</Button>
        <p role="status" className="text-sm">{said}</p>
      </div>
    </div>
  );
}
