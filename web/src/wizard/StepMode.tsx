import { useState } from "react";
import { useNavigate } from "react-router-dom";
import { setMode } from "../api/migrations";
import type { MigrationMode } from "../api/types";
import { type Choice, Choices, Form } from "../components/Field";
import { useWizard } from "./useWizard";
import { wayOut } from "./wayOut";

const MODES: Choice<MigrationMode>[] = [
  { value: "migrate", title: "Copy mail", text: "Copies the mail from the source to the destination. For a destination that is still empty." },
  {
    value: "reconcile", title: "Check and repair",
    text: "Compares both mailboxes and copies only what is missing. For a destination that already has the mail.",
  },
];

export function StepMode() {
  const { migration, setMigration } = useWizard();
  const navigate = useNavigate();
  const [mode, choose] = useState(migration.mode);
  return (
    <div className="space-y-6">
      <h2 className="text-[length:var(--fs-h1)] font-semibold">What do you want to do?</h2>
      <Form
        submit="Continue"
        waiting="Saving…"
        button={{ className: "w-auto" }}
        work={() => setMode(migration.id, mode)}
        done={(job) => {
          setMigration(job);
          navigate(`/migrations/${job.id}/from-to`);
        }}
        wayOut={(error) => wayOut(error, migration)}
      >
        <Choices name="mode" label="Kind of migration" choices={MODES} value={mode} onChange={choose} />
      </Form>
    </div>
  );
}
