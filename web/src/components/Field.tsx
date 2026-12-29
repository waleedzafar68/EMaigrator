import { createContext, useContext, useEffect, useId, useRef, useState, type ComponentProps, type FormEvent, type ReactNode } from "react";
import { Check, Eye, EyeOff } from "lucide-react";
import type { ApiError } from "../api/client";
import type { ErrorCode } from "../api/types";
import { useAction } from "../lib/useAction";
import { cn } from "../lib/utils";
import { ErrorAlert } from "./ErrorAlert";
import { errorAlertProps } from "./states/fromApiError";
import { Button } from "./ui/button";
import { Input } from "./ui/input";

const Wrong = createContext<Record<string, string[]>>({});

interface Labels {
  /** As in the request: a `Form` shows what the server says about it here. */
  name: string;
  label: string;
  hint?: string;
}

/** What each control says about itself and about its error. A hint can say the opposite of an error, but a rule stays. */
function useLabels(name: string, text?: string, isRule?: boolean, isWrong?: boolean) {
  const id = useId();
  const errors = useContext(Wrong)[name];
  const hint = errors && !isRule ? undefined : text;
  const described = [hint && `${id}-hint`, errors && `${id}-error`].filter(Boolean).join(" ");
  return {
    id,
    aria: { "aria-invalid": errors ? true : undefined, "aria-describedby": described || undefined },
    notes: (
      <>
        {hint ? <p id={`${id}-hint`} className={isWrong ? "text-sm text-error" : "text-xs text-fg-muted"}>{hint}</p> : null}
        {errors ? <p id={`${id}-error`} role="alert" className="text-sm text-error">{errors.join(" ")}</p> : null}
      </>
    ),
  };
}

/** `isWrong`: the hint says what was wrong before. After a refusal the focus goes to what is refused now, not to this. */
export function Field({ label, hint, isRule, isWrong, type, ...input }: ComponentProps<"input"> & Labels & { isRule?: boolean; isWrong?: boolean }) {
  const [visible, setVisible] = useState(false);
  const { id, aria, notes } = useLabels(input.name, hint, isRule, isWrong);
  return (
    <div className="space-y-1.5">
      <label htmlFor={id} className="text-sm font-medium">{label}</label>
      <div className="relative">
        <Input
          id={id}
          type={visible ? "text" : type}
          required
          spellCheck={false}
          data-wrong={isWrong || undefined}
          {...aria}
          {...input}
          className={cn(type === "password" && "pr-10", isWrong && "border-destructive")}
        />
        {type === "password" ? (
          <button
            type="button"
            aria-label={`${visible ? "Hide" : "Show"} ${(input["aria-label"] ?? label).toLowerCase()}`}
            onClick={() => setVisible((v) => !v)}
            className="absolute inset-y-0 right-0 flex w-10 items-center justify-center text-fg-muted hover:text-fg"
          >
            {visible ? <EyeOff size={16} aria-hidden /> : <Eye size={16} aria-hidden />}
          </button>
        ) : null}
      </div>
      {notes}
    </div>
  );
}

const box =
  "block w-full rounded-md border border-input bg-bg px-3 text-sm shadow-xs outline-none transition-[color,box-shadow] "
  + "focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50 aria-invalid:border-destructive "
  + "disabled:cursor-not-allowed disabled:opacity-50";

export function SelectField({ label, hint, options, ...select }: ComponentProps<"select"> & Labels & { options: [value: string, text: string][] }) {
  const { id, aria, notes } = useLabels(select.name, hint);
  return (
    <div className="space-y-1.5">
      <label htmlFor={id} className="text-sm font-medium">{label}</label>
      <select id={id} {...aria} {...select} className={`${box} h-9 pr-1`}>
        {options.map(([value, text]) => <option key={value} value={value}>{text}</option>)}
      </select>
      {notes}
    </div>
  );
}

export function AreaField({ label, hint, isWrong, ...area }: ComponentProps<"textarea"> & Labels & { isWrong?: boolean }) {
  const { id, aria, notes } = useLabels(area.name, hint, false, isWrong);
  return (
    <div className="space-y-1.5">
      <label htmlFor={id} className="text-sm font-medium">{label}</label>
      <textarea id={id} rows={3} spellCheck={false} data-wrong={isWrong || undefined} {...aria} {...area} className={cn(box, "mono py-2", isWrong && "border-destructive")} />
      {notes}
    </div>
  );
}

export interface Choice<T extends string> { value: T; title: string; text?: string; disabled?: boolean }

/** One of few, each on a card of its own. */
export function Choices<T extends string>({ name, label, choices, value, onChange }: Labels & {
  choices: Choice<T>[]; value: T | null; onChange: (value: T) => void;
}) {
  const { aria, notes } = useLabels(name);
  return (
    <fieldset role="radiogroup" tabIndex={-1} {...aria} className="min-w-0 space-y-2 outline-none">
      <legend className="mb-1.5 text-sm font-medium">{label}</legend>
      <div className="grid gap-3 sm:grid-cols-2">
        {choices.map((choice) => (
          <label
            key={choice.value}
            className="group flex items-start gap-2.5 rounded-[var(--radius)] border border-input p-3 has-checked:border-accent has-checked:bg-accent-subtle has-checked:ring-1 has-checked:ring-accent has-enabled:cursor-pointer has-enabled:not-has-checked:hover:bg-surface-2"
          >
            <input
              type="radio" name={name} value={choice.value} disabled={choice.disabled} required
              checked={value === choice.value} onChange={() => onChange(choice.value)}
              className="mt-0.5 size-4 shrink-0 accent-accent-hover"
            />
            <span className="min-w-0">
              <span className="block text-sm font-medium group-has-disabled:text-fg-muted">{choice.title}</span>
              {choice.text ? <span className="block text-xs text-fg-muted group-has-checked:text-fg">{choice.text}</span> : null}
            </span>
          </label>
        ))}
      </div>
      {notes}
    </fieldset>
  );
}

export const NewPasswordField = ({ label }: { label: string }) => (
  <Field
    label={label} name="password" type="password" autoComplete="new-password" isRule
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
  /** What leads on from a refusal, below its text. */
  wayOut?: (error: ApiError) => ReactNode;
  /** On the button while it works. */
  waiting?: string;
  /** The button starts a copy. Enter in a field does not press it, and the form leaves the focus alone when it appears. */
  isStart?: boolean;
  /** Something else comes first on the page, so the focus does not begin here. */
  isBelow?: boolean;
  button?: ComponentProps<typeof Button>;
  /** Puts a button "Cancel" beside the other. It does nothing while the form works. */
  onCancel?: () => void;
  children: ReactNode;
}

const focus = (element: HTMLElement | null) => element?.focus();

/** Nothing in a closed part of the page can take the focus. */
const reveal = (element: Element) => element.closest("details")?.setAttribute("open", "");

/** Sends its fields. The focus begins at the first one that has to be filled in or was wrong before. After a refusal it goes to the first wrong field, else to the message; and to a `notice`. */
export function Form<T>({ submit, work, done, texts = {}, notice, wayOut, waiting = "Please wait…", isStart, isBelow, button, onCancel, children }: FormProps<T>) {
  const { run, busy, error } = useAction();
  const form = useRef<HTMLFormElement>(null);
  const send = useRef<HTMLButtonElement>(null);
  const [sent, setSent] = useState<string[]>([]);

  useEffect(() => {
    if (isStart || isBelow) return;
    const find = (selector: string) => form.current?.querySelector<HTMLElement>(selector);
    (find("[role=status], input:required, textarea:required, [data-wrong]") ?? find("input, textarea"))?.focus();
  }, [isStart, isBelow]);
  useEffect(() => {
    if (!error) return;
    const find = (selector: string) => form.current?.querySelector<HTMLElement>(selector);
    const first = find("[aria-invalid=true]") ?? find("[role=alert]");
    if (first) reveal(first);
    first?.focus();
  }, [error]);

  function onSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return; // its fields are locked, so it would send nothing
    send.current?.focus(); // or the lock takes the focus from a field where Enter was pressed
    const values = Object.fromEntries(new FormData(event.currentTarget)) as Record<string, string>;
    setSent(Object.keys(values));
    void run(() => work(values), done);
  }

  const wrong = error?.code === "EMAIL_TAKEN" ? { email: [texts.EMAIL_TAKEN ?? error.message] } : (error?.fields ?? {});
  const elsewhere = Object.entries(wrong).filter(([name]) => !sent.includes(name));
  const isMarked = Object.keys(wrong).length > 0 && elsewhere.length === 0;
  const text = error && ownText(error, texts);
  const main = (
    <Button ref={send} type="submit" size="lg" aria-disabled={busy} {...button} className={cn("w-full aria-disabled:opacity-50", button?.className)}>
      {busy ? waiting : submit}
    </Button>
  );
  return (
    <form
      ref={form} onSubmit={onSubmit} className="space-y-4"
      onInvalidCapture={(event) => reveal(event.target as Element)}
      onKeyDown={(event) => {
        if (isStart && event.key === "Enter" && event.target instanceof HTMLInputElement && event.target.type !== "file") event.preventDefault();
      }}
    >
      {error && !isMarked ? (
        <ErrorAlert {...(text ? { message: text } : errorAlertProps(error))} fields={Object.fromEntries(elsewhere)}>
          {wayOut?.(error)}
        </ErrorAlert>
      ) : null}
      {notice && !busy && !error ? (
        <p role="status" ref={focus} tabIndex={-1} className="flex items-start gap-2 rounded-[var(--radius)] border border-success-line bg-success-bg p-3 text-sm">
          <Check size={16} aria-hidden className="mt-0.5 shrink-0 text-success" />
          {notice}
        </p>
      ) : null}
      <fieldset disabled={busy} className="min-w-0 space-y-4"><Wrong value={wrong}>{children}</Wrong></fieldset>
      {onCancel ? (
        <div className="flex flex-wrap gap-3">
          {main}
          <Button type="button" variant="outline" size="lg" aria-disabled={busy} className="aria-disabled:opacity-50" onClick={() => { if (!busy) onCancel(); }}>Cancel</Button>
        </div>
      ) : main}
    </form>
  );
}
