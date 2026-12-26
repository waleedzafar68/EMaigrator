import { createContext, useContext, useEffect, useId, useRef, useState, type ComponentProps, type FormEvent, type ReactNode } from "react";
import { Check, Eye, EyeOff } from "lucide-react";
import type { ApiError } from "../api/client";
import type { ErrorCode } from "../api/types";
import { useAction } from "../lib/useAction";
import { ErrorAlert } from "./ErrorAlert";
import { errorAlertProps } from "./states/fromApiError";
import { Button } from "./ui/button";
import { Input } from "./ui/input";

const Wrong = createContext<Record<string, string[]>>({});

/** `name` as in the request: a `Form` shows what the server says about it here. */
export function Field({ label, hint, type, ...input }: ComponentProps<"input"> & { name: string; label: string; hint?: string }) {
  const id = useId();
  const [visible, setVisible] = useState(false);
  const errors = useContext(Wrong)[input.name];
  const described = [hint && `${id}-hint`, errors && `${id}-error`].filter(Boolean).join(" ");
  return (
    <div className="space-y-1.5">
      <label htmlFor={id} className="text-sm font-medium">{label}</label>
      <div className="relative">
        <Input
          id={id}
          type={visible ? "text" : type}
          required
          spellCheck={false}
          aria-invalid={errors ? true : undefined}
          aria-describedby={described || undefined}
          {...input}
          className={type === "password" ? "pr-10" : undefined}
        />
        {type === "password" ? (
          <button
            type="button"
            aria-label={`${visible ? "Hide" : "Show"} ${label.toLowerCase()}`}
            onClick={() => setVisible((v) => !v)}
            className="absolute inset-y-0 right-0 flex w-10 items-center justify-center text-fg-muted hover:text-fg"
          >
            {visible ? <EyeOff size={16} aria-hidden /> : <Eye size={16} aria-hidden />}
          </button>
        ) : null}
      </div>
      {hint ? <p id={`${id}-hint`} className="text-xs text-fg-muted">{hint}</p> : null}
      {errors ? <p id={`${id}-error`} role="alert" className="text-sm text-error">{errors.join(" ")}</p> : null}
    </div>
  );
}

export const NewPasswordField = ({ label }: { label: string }) => (
  <Field
    label={label} name="password" type="password" autoComplete="new-password"
    hint="At least 12 characters. Longer is better. Any characters are fine."
  />
);

function ownText(error: ApiError, texts: Partial<Record<ErrorCode, string>>): string | undefined {
  if (error.status === 429) {
    const { retryAfter: wait } = error;
    return `Too many tries. Wait ${wait ? `${wait} second${wait === 1 ? "" : "s"}` : "a moment"}, then try again.`;
  }
  return error.code ? texts[error.code] : undefined;
}

export interface FormProps<T> {
  submit: string;
  /** Gets the fields by name. The browser has checked that the required ones are filled. */
  work: (values: Record<string, string>) => Promise<T>;
  /** As in `useAction`. */
  done: (result: T) => void;
  /** In place of the server's text. */
  texts?: Partial<Record<ErrorCode, string>>;
  notice?: string;
  children: ReactNode;
}

const focus = (element: HTMLElement | null) => element?.focus();

/** Sends its fields. After a refusal the focus goes to the first wrong field, else to the message; and to a `notice`. */
export function Form<T>({ submit, work, done, texts = {}, notice, children }: FormProps<T>) {
  const { run, busy, error } = useAction();
  const form = useRef<HTMLFormElement>(null);
  const [sent, setSent] = useState<string[]>([]);

  useEffect(() => { form.current?.querySelector<HTMLElement>("[role=status], input")?.focus(); }, []);
  useEffect(() => {
    if (!error) return;
    const find = (selector: string) => form.current?.querySelector<HTMLElement>(selector);
    (find("[aria-invalid=true]") ?? find("[role=alert]"))?.focus();
  }, [error]);

  function onSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const values = Object.fromEntries(new FormData(event.currentTarget)) as Record<string, string>;
    setSent(Object.keys(values));
    void run(() => work(values), done);
  }

  const wrong = error?.code === "EMAIL_TAKEN" ? { email: [texts.EMAIL_TAKEN ?? error.message] } : (error?.fields ?? {});
  const elsewhere = Object.entries(wrong).filter(([name]) => !sent.includes(name));
  const isMarked = Object.keys(wrong).length > 0 && elsewhere.length === 0;
  const text = error && ownText(error, texts);
  return (
    <form ref={form} onSubmit={onSubmit} className="space-y-4">
      {error && !isMarked ? (
        <ErrorAlert {...(text ? { message: text } : errorAlertProps(error))} fields={Object.fromEntries(elsewhere)} />
      ) : null}
      {notice && !busy && !error ? (
        <p role="status" ref={focus} tabIndex={-1} className="flex items-start gap-2 rounded-[var(--radius)] border border-success-line bg-success-bg p-3 text-sm">
          <Check size={16} aria-hidden className="mt-0.5 shrink-0 text-success" />
          {notice}
        </p>
      ) : null}
      <Wrong value={wrong}>{children}</Wrong>
      <Button type="submit" size="lg" aria-disabled={busy} className="w-full aria-disabled:opacity-50">
        {busy ? "Please wait…" : submit}
      </Button>
    </form>
  );
}
