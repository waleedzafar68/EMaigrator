import { useState } from "react";
import { useNavigate } from "react-router-dom";
import { setEndpoints } from "../api/migrations";
import type { ProviderCapability, ProviderId } from "../api/types";
import { type Choice, Choices, Form } from "../components/Field";
import { providerName } from "../components/ProviderRoute";
import { useWizard } from "./useWizard";
import { wayOut } from "./wayOut";

const choices = (providers: ProviderCapability[]) => providers.map(({ id }) => ({ value: id, title: providerName(id) }));
const only = (all: Choice<ProviderId>[]) => (all.length === 1 ? all[0].value : null);

export function StepFromTo() {
  const { migration, setMigration, providers } = useWizard();
  const navigate = useNavigate();
  const sources = choices(providers.filter((p) => p.canBeSource));
  const destinations = choices(providers.filter((p) => p.canBeDestination));
  const [from, setFrom] = useState(migration.from ?? only(sources));
  const [to, setTo] = useState(migration.to ?? only(destinations));
  return (
    <div className="space-y-6">
      <h2 className="text-[length:var(--fs-h1)] font-semibold">Copy mail from where to where?</h2>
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
        <Choices name="from" label="From" choices={sources} value={from} onChange={setFrom} />
        <Choices name="to" label="To" choices={destinations} value={to} onChange={setTo} />
        <p className="text-sm text-fg-muted">
          {from && to ? `Mail is copied from ${providerName(from)} to ${providerName(to)}. It also stays in the old mailbox.` : "Choose both sides to continue."}
        </p>
      </Form>
    </div>
  );
}
