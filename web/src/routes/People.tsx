import { type KeyboardEvent, useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { useOutletContext } from "react-router-dom";
import { getMe, invite, listPeople, removePerson, setAdmin } from "../api/auth";
import { ApiError } from "../api/client";
import type { ErrorCode, InviteResponse, Person } from "../api/types";
import { ErrorAlert } from "../components/ErrorAlert";
import { Field, Form } from "../components/Field";
import { errorAlertProps } from "../components/states/fromApiError";
import { Skeleton } from "../components/states/Skeleton";
import { Badge } from "../components/ui/badge";
import { Button } from "../components/ui/button";
import { useAction } from "../lib/useAction";
import { useKeepFocus } from "../lib/useKeepFocus";
import type { useMe } from "../lib/useMe";
import { useReturn } from "../lib/useReturn";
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

const service = "If you use a sign-in service in front of EMaigrator, such as Cloudflare Access, remove them there too.";

/** What came of the last change. It stands in the row of the person. */
interface Said {
  person: Person;
  text: string;
  /** The person is gone, and this was their place in the list. */
  at?: number;
  /** A new question is open. Only the place of the text stays, or the buttons would move under the pointer. */
  isOld?: boolean;
}

/** `own`: the id of the person who looks, when it is known. */
function Everybody({ own }: { own?: string }) {
  const [{ people, said }, set] = useState<{ people: Person[] | null; said: Said | null }>({ people: null, said: null });
  const { run, error } = useAction();
  const frame = useRef<HTMLElement>(null);
  const keepFocus = useKeepFocus(frame);
  /** How many changes have ended. A list that was asked for before the last one is too old. */
  const changes = useRef(0);
  /** Whether this person was changed is not known. */
  const doubt = useRef<string | null>(null);
  const read = useCallback(() => void run(async () => {
    for (;;) {
      const asked = changes.current;
      const answer = await listPeople();
      if (asked === changes.current) return answer.people;
    }
  }, (next) => {
    const id = doubt.current;
    doubt.current = null;
    set((last) => {
      const at = last.people?.findIndex((one) => one.id === id) ?? -1;
      if (at < 0 || next.some((one) => one.id === id)) return { people: next, said: last.said };
      const person = last.people![at];
      return { people: next, said: { person, at, text: `${person.email} was removed already. ${service}` } };
    });
  }), [run]);
  useEffect(read, [read]);
  useReturn(read);

  const shown = [...people ?? []];
  if (said?.at !== undefined) shown.splice(said.at, 0, said.person);
  return (
    <section ref={frame} tabIndex={-1} aria-label="People" className="max-w-[760px] space-y-4 outline-none!" {...keepFocus}>
      <p className="text-sm text-fg-muted">
        Everyone with an account is listed here, and can see and run all migrations. Admins can also invite and remove people.
        Invite links that are not used yet are not listed.
      </p>
      {people ? (
        <ul className="divide-y divide-border rounded-[var(--radius)] border border-border bg-surface-raised">
          {shown.map((person, i) => (
            <Row
              key={person.id} person={person} own={own} nextId={shown[i + 1]?.id}
              said={said?.person.id === person.id ? said : null}
              onAsk={() => set((last) => ({ ...last, said: last.said && { ...last.said, isOld: true } }))}
              onStart={() => set((last) => ({ ...last, said: null }))}
              onChange={(next, text) => {
                changes.current++;
                set((last) => {
                  const now = last.people!.findIndex((one) => one.id === person.id);
                  return {
                    people: last.people!.flatMap((one) => (one.id === person.id ? (next ?? []) : one)),
                    // A list without the person can be here before the answer. `people` is the one from the start of the change.
                    said: { person, text, at: next ? undefined : now < 0 ? people.indexOf(person) : now },
                  };
                });
              }}
              onDoubt={() => {
                changes.current++;
                doubt.current = person.id;
                read();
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

const isCode = (failure: unknown, code: ErrorCode) => failure instanceof ApiError && failure.code === code;

/** Whoever has lost the right sees it on the whole page. */
function askWho(failure: unknown): never {
  if (isCode(failure, "FORBIDDEN")) getMe().catch(() => {});
  throw failure;
}

/** Fixed when it is asked: a list that is read meanwhile does not turn it around. */
type Question = "make" | "end" | "remove";

const words = (question: Question, email: string) => ({
  make: {
    name: `Make admin: ${email}`, yes: "Make admin", busy: "Please wait…", no: "Cancel",
    text: `Make ${email} an admin? They can then invite and remove people, including you.`,
  },
  end: {
    name: `End admin right: ${email}`, yes: "End admin right", busy: "Please wait…", no: "Cancel",
    text: `End the admin right of ${email}? They can still see and run all migrations, but can no longer invite or remove people. `
      + "Unused invite links they made keep working.",
  },
  remove: {
    name: `Remove ${email}`, yes: "Remove", busy: "Removing…", no: "Keep",
    text: `Remove ${email}? This signs them out at once. Their password, every link made for their address and every unused invite link `
      + "they made stop working. Their migrations stay and go on.",
  },
})[question];

function Row({ person: { id, email, isAdmin, createdAt }, own, nextId, said, onAsk, onStart, onChange, onDoubt }: {
  person: Person; own?: string; nextId?: string; said: Said | null;
  /** A question opens. */
  onAsk: () => void;
  /** A change starts, or a question ends without one. */
  onStart: () => void;
  /** `null`: the person is gone. */
  onChange: (next: Person | null, text: string) => void;
  /** A change failed, or its answer was lost. */
  onDoubt: () => void;
}) {
  const [asks, setAsks] = useState<Question | null>(null);
  const { run, busy, error, forget } = useAction();
  const panel = useRef<HTMLDivElement>(null);
  const asked = useRef<Question | null>(null);
  const textId = useId();
  // Before the layout effect of `useKeepFocus` in the list, which would focus the frame and so scroll the page.
  useLayoutEffect(() => {
    // A scroll could put the button under the pointer, where a slow second click hits it.
    if (asks) panel.current?.focus({ preventScroll: true });
    else if (asked.current) document.getElementById(`${asked.current === "remove" ? "remove" : "right"}-${id}`)?.focus(); // it is back only now
    asked.current = asks;
  }, [asks, id]);

  const ask = (question: Question | null) => {
    if (busy) return; // the server is at work, and its answer has to be seen
    forget();
    if (question) onAsk();
    else onStart();
    setAsks(question);
  };
  const change = (question: Question) => void run(async () => {
    onStart();
    let next: Person | null = null;
    let text = `${email} was removed already. ${service}`;
    try {
      if (question === "remove") {
        await removePerson(id);
        text = `${email} was removed and signed out. ${service}`;
      } else {
        next = await setAdmin(id, { isAdmin: question === "make" });
        text = next.isAdmin ? `${email} is an admin now.` : `${email} is no longer an admin.`;
      }
    } catch (failure) {
      if (!isCode(failure, "NOT_FOUND")) {
        onDoubt();
        askWho(failure);
      }
    }
    asked.current = null; // the next Enter must not press the button that turns it back
    setAsks(null);
    onChange(next, text);
  });

  const isGone = said?.at !== undefined;
  const asking = asks && !isGone ? words(asks, email) : null;
  // Where the focus goes from the question after a change. Without a next row it goes to the frame.
  const heir = `person-${asks === "remove" ? nextId : id}`;
  const openers: ["right" | "remove", Question][] = [["right", isAdmin ? "end" : "make"], ["remove", "remove"]];
  return (
    <li id={`person-${id}`} tabIndex={-1} aria-hidden={isGone && said.isOld} className="px-4 py-3">
      {isGone ? null : (
        <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
          <div className="min-w-0 [overflow-wrap:anywhere]">
            <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
              <p className="min-w-0 font-medium">{email}</p>
              {isAdmin ? <Badge variant="secondary">Admin</Badge> : null}
              {id === own ? <Badge variant="outline">You</Badge> : null}
            </div>
            <p className="mt-0.5 text-xs text-fg-muted">Joined {localDay(createdAt)}</p>
            {id === own ? <p className="mt-0.5 text-xs text-fg-muted">Only another admin can remove you or end your admin right.</p> : null}
          </div>
          {!own || id === own || asks ? null : (
            <div className="flex flex-wrap gap-2">
              {openers.map(([kind, question]) => (
                <Button
                  key={kind} id={`${kind}-${id}`} type="button" variant="outline" size="sm" aria-label={words(question, email).name}
                  onKeyDown={once} onClick={() => ask(question)}
                >
                  {words(question, email).yes}
                </Button>
              ))}
            </div>
          )}
        </div>
      )}
      {asks && asking ? (
        <div
          ref={panel} role="group" aria-label={asking.name} tabIndex={-1} data-heir={heir}
          onKeyDown={(event) => { if (event.key === "Escape") ask(null); }}
          className="mt-3 space-y-3"
        >
          <p id={textId} className="max-w-prose [overflow-wrap:anywhere]">{asking.text}</p>
          {error ? (
            <ErrorAlert
              {...errorAlertProps(error)}
              {...(isCode(error, "FORBIDDEN") ? { message: "Nothing was changed. You may no longer be an admin. Reload the page, or ask another admin." } : {})}
              {...(error.code === null ? { message: `${error.message} It is not known whether the change was made. Press "${asking.yes}" again to be sure.` } : {})}
            />
          ) : null}
          <div className="flex flex-wrap gap-2">
            <Button
              type="button" variant={asks === "remove" ? "destructive" : "default"} aria-disabled={busy} aria-describedby={textId} data-heir={heir}
              onKeyDown={once} onClick={(event) => { if (event.detail <= 1) change(asks); }}
            >
              {busy ? asking.busy : asking.yes}
            </Button>
            <Button type="button" variant="outline" aria-disabled={busy} data-heir={heir} onKeyDown={once} onClick={() => ask(null)}>{asking.no}</Button>
          </div>
        </div>
      ) : null}
      {/* It is always there, or a screen reader does not say its text. */}
      <p role="status" className={said ? `text-sm [overflow-wrap:anywhere] ${isGone ? "" : "mt-3"}` : "sr-only"} style={said?.isOld ? { visibility: "hidden" } : undefined}>{said?.text}</p>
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
        If you use a sign-in service in front of EMaigrator, such as Cloudflare Access, add them there first.
      </p>
      <Form
        isBelow
        submit="Make invite link"
        texts={{ EMAIL_TAKEN: "This address has an account already. The person can sign in." }}
        work={async ({ email }) => ({ ...(await invite({ email }).catch(askWho)), email })}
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
    <div ref={box} className="space-y-3 rounded-[var(--radius)] border border-border bg-surface-raised p-4 [overflow-wrap:anywhere]">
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
