import { type KeyboardEvent, useCallback, useEffect, useId, useRef, useState } from "react";
import { useOutletContext } from "react-router-dom";
import { invite, listPeople, removePerson, setAdmin } from "../api/auth";
import { ApiError } from "../api/client";
import type { InviteResponse, Person } from "../api/types";
import { ErrorAlert } from "../components/ErrorAlert";
import { Field, Form } from "../components/Field";
import { errorAlertProps } from "../components/states/fromApiError";
import { Skeleton } from "../components/states/Skeleton";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { useAction } from "../lib/useAction";
import { useKeepFocus } from "../lib/useKeepFocus";
import type { useMe } from "../lib/useMe";
import { localDay } from "../wizard/format";

export function People() {
  const { me, error } = useOutletContext<ReturnType<typeof useMe>>();
  if (!me && !error) return <Skeleton />;
  if (me && !me.isAdmin) return <ErrorAlert message="Only an admin can invite and remove people. Ask your admin to do it." />;
  return (
    <div className="space-y-8">
      <Everybody own={me?.id} />
      <Invite />
    </div>
  );
}

/** `own`: the id of the person who looks, when it is known. */
function Everybody({ own }: { own?: string }) {
  const [people, setPeople] = useState<Person[] | null>(null);
  const [said, setSaid] = useState("");
  const { run, error } = useAction();
  const frame = useRef<HTMLElement>(null);
  const keepFocus = useKeepFocus(frame);
  const read = useCallback(() => void run(listPeople, (answer) => setPeople(answer.people)), [run]);
  useEffect(read, [read]);

  return (
    <section ref={frame} tabIndex={-1} aria-label="People" className="max-w-[760px] space-y-4 outline-none!" {...keepFocus}>
      <div>
        <p className="text-sm text-fg-muted">Everyone here can see and run all migrations. Admins can also invite and remove people.</p>
        <p role="status" className="mt-2 text-sm [overflow-wrap:anywhere]">{said}</p>
      </div>
      {people ? (
        <ul className="divide-y divide-border rounded-[var(--radius)] border border-border bg-surface-raised">
          {people.map((person) => (
            <Row
              key={person.id} person={person} isOwn={person.id === own}
              onChange={(next, text) => {
                setPeople((last) => last!.flatMap((one) => (one.id === person.id ? (next ?? []) : one)));
                setSaid(text);
              }}
            />
          ))}
        </ul>
      ) : error ? (
        <ErrorAlert {...errorAlertProps(error)} message={`The list of people could not be loaded. ${error.message}`}>
          <Button type="button" variant="outline" size="sm" onClick={read}>Try again</Button>
        </ErrorAlert>
      ) : <Skeleton label="Loading people" />}
      {people?.length === 1 ? <p className="text-sm">Only you so far. Make an invite link below.</p> : null}
    </section>
  );
}

/** A held Enter clicks again and again. */
const once = (event: KeyboardEvent) => { if (event.repeat && event.key === "Enter") event.preventDefault(); };

type Question = "admin" | "remove";

function Row({ person: { id, email, isAdmin, createdAt }, isOwn, onChange }: {
  person: Person; isOwn: boolean;
  /** `null`: the person is gone. */
  onChange: (next: Person | null, text: string) => void;
}) {
  const [asks, setAsks] = useState<Question | null>(null);
  const { run, busy, error, forget } = useAction();
  const panel = useRef<HTMLDivElement>(null);
  const asked = useRef<Question | null>(null);
  const textId = useId();
  useEffect(() => {
    // A scroll could put the button under the pointer, where a slow second click hits it.
    if (asks) panel.current?.focus({ preventScroll: true });
    else if (asked.current) document.getElementById(`${asked.current}-${id}`)?.focus(); // it is back only now
    asked.current = asks;
  }, [asks, id]);

  const ask = (question: Question | null) => {
    if (busy) return; // the server is at work, and its answer has to be seen
    forget();
    setAsks(question);
  };
  const change = (question: Question) => void run(async () => {
    try {
      if (question === "remove") {
        await removePerson(id);
        onChange(null, `${email} was removed.`);
      } else {
        const next = await setAdmin(id, { isAdmin: !isAdmin });
        onChange(next, next.isAdmin ? `${email} is an admin now.` : `${email} is no longer an admin.`);
      }
    } catch (failure) {
      if (!(failure instanceof ApiError && failure.code === "NOT_FOUND")) throw failure;
      onChange(null, `${email} was removed already.`);
    }
  }, () => setAsks(null));

  const adminLabel = isAdmin ? "Remove admin right" : "Make admin";
  const removeLabel = `Remove ${email}`;
  return (
    <li className="space-y-3 px-4 py-3">
      <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <div className="min-w-0 [overflow-wrap:anywhere]">
          <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <p className="min-w-0 font-medium">{email}</p>
            {isAdmin ? <Badge variant="secondary">Admin</Badge> : null}
            {isOwn ? <Badge variant="outline">You</Badge> : null}
          </div>
          <p className="mt-0.5 text-xs text-fg-muted">Joined {localDay(createdAt)}</p>
        </div>
        {isOwn || asks ? null : (
          <div className="flex flex-wrap gap-2">
            <Button
              id={`admin-${id}`} type="button" variant="outline" size="sm" aria-label={`${adminLabel}: ${email}`} aria-disabled={busy}
              onKeyDown={once}
              onClick={(event) => { if (event.detail > 1) return; if (isAdmin) change("admin"); else ask("admin"); }}
            >
              {adminLabel}
            </Button>
            <Button id={`remove-${id}`} type="button" variant="outline" size="sm" aria-label={removeLabel} aria-disabled={busy} onKeyDown={once} onClick={() => ask("remove")}>
              Remove
            </Button>
          </div>
        )}
      </div>
      {asks ? (
        <div
          ref={panel} role="group" aria-label={asks === "remove" ? removeLabel : `${adminLabel}: ${email}`} tabIndex={-1}
          onKeyDown={(event) => { if (event.key === "Escape") ask(null); }}
          className="space-y-3"
        >
          <p id={textId} className="max-w-prose [overflow-wrap:anywhere]">
            {asks === "remove"
              ? `Remove ${email}? They are signed out now and cannot sign in again. Their migrations stay and go on.`
              : `Make ${email} an admin? They can then invite and remove people, also you.`}
          </p>
          {error ? <ErrorAlert {...errorAlertProps(error)} /> : null}
          <div className="flex flex-wrap gap-2">
            <Button
              type="button" variant={asks === "remove" ? "destructive" : "default"} aria-disabled={busy} aria-describedby={textId}
              onKeyDown={once} onClick={(event) => { if (event.detail <= 1) change(asks); }}
            >
              {asks === "remove" ? (busy ? "Removing…" : "Remove") : busy ? "Please wait…" : "Make admin"}
            </Button>
            <Button type="button" variant="outline" aria-disabled={busy} onKeyDown={once} onClick={() => ask(null)}>
              {asks === "remove" ? "Keep" : "Cancel"}
            </Button>
          </div>
        </div>
      ) : error ? <ErrorAlert {...errorAlertProps(error)} /> : null}
    </li>
  );
}

function Invite() {
  const [made, setMade] = useState<(InviteResponse & { email: string }) | null>(null);
  return (
    <section className="max-w-[560px] space-y-4">
      <h2 className="font-semibold">Invite a colleague</h2>
      <p className="text-sm text-fg-muted">
        Make a link for one person and send it to them yourself. They choose their own password.
      </p>
      <Form
        isBelow
        submit="Make invite link"
        texts={{ EMAIL_TAKEN: "This address has an account already. The person can sign in." }}
        work={async ({ email }) => ({ ...(await invite({ email })), email })}
        done={setMade}
      >
        <Field label="Email" name="email" type="email" autoComplete="off" />
      </Form>
      {made ? <InviteLink key={made.link} {...made} /> : null}
    </section>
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
