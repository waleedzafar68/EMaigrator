import { type Ref, useEffect, useRef, useState } from "react";
import { Field } from "./Field";

const columns = (hasPasswords: boolean) => ["source_mailbox", "destination_mailbox", ...(hasPasswords ? ["source_password"] : [])];

/** A CSV file with pairs of mailboxes. `onFile` gets a copy of what it holds now, or `null` when none is chosen. */
export function CsvField({ hasPasswords, hint, required = false, onFile, ref }: {
  hasPasswords: boolean; hint: string; required?: boolean; onFile: (file: File | null) => void; ref?: Ref<HTMLInputElement>;
}) {
  const [wrong, setWrong] = useState("");
  const latest = useRef(0);
  useEffect(() => () => { latest.current++; }, []); // what is still being read when the field goes belongs to nobody
  const names = columns(hasPasswords);

  async function read(input: HTMLInputElement) {
    const file = input.files?.[0];
    const turn = ++latest.current;
    onFile(null);
    setWrong("");
    // While it says something, no form is sent: else the page would save what is there without the file.
    input.setCustomValidity(file ? "This file is still being read. Try again in a moment." : "");
    if (!file) return;
    // Not the file itself: a browser refuses to send one that was changed on disk after it was chosen.
    const copy = await file.arrayBuffer().then((content) => new File([content], file.name, { type: file.type }), () => null);
    if (turn !== latest.current) return;
    const text = copy ? "" : "The browser cannot read this file. Choose it again.";
    input.setCustomValidity(text);
    setWrong(text);
    onFile(copy);
  }

  return (
    <div className="space-y-1.5">
      <Field
        ref={ref} name="file" label="CSV file" type="file" accept=".csv,text/csv" required={required}
        hint={`${hasPasswords ? "Three" : "Two"} columns: ${names.slice(0, -1).join(", ")} and ${names.at(-1)}. ${hint}`}
        // Empty first, or a browser says nothing when the same file is chosen again after it was corrected.
        onClick={(e) => {
          e.currentTarget.value = "";
          void read(e.currentTarget);
        }}
        onChange={(e) => void read(e.currentTarget)}
      />
      {wrong ? <p role="alert" className="text-sm text-error">{wrong}</p> : null}
      <a
        download="mailboxes.csv" href={`data:text/csv;charset=utf-8,${encodeURIComponent(`${names.join(",")}\r\n`)}`}
        className="inline-block py-0.5 text-sm text-accent-hover underline"
      >
        Download an empty CSV file with these columns
      </a>
    </div>
  );
}
