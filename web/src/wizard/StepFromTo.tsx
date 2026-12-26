import { useState } from "react";
import { useNavigate } from "react-router-dom";
import { setEndpoints } from "../api/migrations";
import type { ProviderCapability } from "../api/types";
import { Choices, Form } from "../components/Field";
import { providerName } from "../components/ProviderRoute";
import { useWizard } from "./useWizard";
import { wayOut } from "./wayOut";

const choices = (providers: ProviderCapability[]) => providers.map(({ id }) => ({ value: id, title: providerName(id) }));

export function StepFromTo() {
  const { migration, setMigration, providers } = useWizard();
  const navigate = useNavigate();
  const [from, setFrom] = useState(migration.from);
  const [to, setTo] = useState(migration.to);
  return (
    <div className="space-y-6">
      <h2 className="text-[length:var(--fs-h1)] font-semibold">Where does the mail move?</h2>
      <Form
        submit="Continue"
        waiting="Saving…"
        button={{ className: "w-auto", disabled: !from || !to }}
        work={() => setEndpoints(migration.id, { from: from!, to: to! })}
        done={(job) => {
          setMigration(job);
          navigate(`/migrations/${job.id}/connect/from`);
        }}
        wayOut={(error) => wayOut(error, migration)}
      >
        <Choices name="from" label="From" choices={choices(providers.filter((p) => p.canBeSource))} value={from} onChange={setFrom} />
        <Choices name="to" label="To" choices={choices(providers.filter((p) => p.canBeDestination))} value={to} onChange={setTo} />
        <p className="text-sm text-fg-muted">
          {from && to ? `Mail moves from ${providerName(from)} to ${providerName(to)}.` : "Choose both sides to continue."}
        </p>
      </Form>
    </div>
  );
}
