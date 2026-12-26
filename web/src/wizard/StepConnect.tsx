import { useRef, useState } from "react";
import { Navigate, useNavigate } from "react-router-dom";
import { CheckCircle2, Lock, ShieldCheck } from "lucide-react";
import { putConnection, testConnection } from "../api/migrations";
import type { ConnectionSide, ConnectionTestResult, ProviderId } from "../api/types";
import { ExplainedAlert, HelpLink } from "../components/ErrorAlert";
import { AreaField, Choices, Field, Form, SelectField } from "../components/Field";
import { providerName } from "../components/ProviderRoute";
import { Button } from "../components/ui/button";
import { HELP } from "../lib/help";
import { AUTH, IMAP_PORT, workmailHost, WORKMAIL_REGIONS } from "./connectPresets";
import { count } from "./format";
import { isOpen, isReady } from "./ResumeStep";
import { useWizard } from "./useWizard";
import { wayOut } from "./wayOut";

function AppGuide({ provider }: { provider: ProviderId }) {
  if (provider === "imap") return null;
  return (
    <ol className="list-decimal space-y-1 rounded-[var(--radius)] border border-border bg-surface p-4 pl-8 text-sm text-fg-muted">
      {provider === "graph" ? (
        <>
          <li>In the Microsoft Entra admin center, register an app. Add the application permission <span className="mono">Mail.ReadWrite</span>, then grant admin consent.</li>
          <li>Create a client secret and copy its value.</li>
          <li>Copy the tenant ID and the client ID from the overview page of the app.</li>
        </>
      ) : (
        <>
          <li>In the Google Cloud console, create a service account and enable domain-wide delegation.</li>
          <li>In the Workspace Admin console, authorize its client ID for the scope <span className="mono break-all">https://mail.google.com/</span> only.</li>
          <li>Create a JSON key for the service account.</li>
        </>
      )}
    </ol>
  );
}

function found({ folderCount, messageCount }: ConnectionTestResult): string {
  return messageCount === null
    ? `Found at least ${count(folderCount, "folder")}. Not everything could be counted in time.`
    : `Found ${count(folderCount, "folder")}, ${count(messageCount, "message")}.`;
}

export function StepConnect({ side }: { side: ConnectionSide }) {
  const { migration, setMigration } = useWizard();
  const navigate = useNavigate();
  const provider = migration[side];
  const saved = migration.connections[side];
  const settings = saved?.settings ?? {};
  const [preset, setPreset] = useState(settings.preset ?? "workmail");
  const [region, setRegion] = useState(settings.region ?? WORKMAIL_REGIONS[0]);
  const [secret, setSecret] = useState("");
  const [result, setResult] = useState<ConnectionTestResult | null>(null);
  const [isEdited, setEdited] = useState(false);
  const edits = useRef(0);

  if (!provider) return <Navigate to={`/migrations/${migration.id}/from-to`} replace />;

  const isGood = isReady(saved) && !isEdited;
  const secretField = {
    name: "secret",
    value: secret,
    required: !saved?.hasSecret,
    hint: saved && isOpen(migration)
      ? (saved.hasSecret ? "Saved. Leave empty to keep it." : "Not stored any more. Type it again.")
      : undefined,
  };
  const account = { name: "accountEmail", autoComplete: "off", defaultValue: settings.accountEmail };

  return (
    <div className="space-y-5">
      <h2 className="text-[length:var(--fs-h1)] font-semibold">
        Connect the {side === "from" ? "source" : "destination"}: {providerName(provider)}
      </h2>
      <AppGuide provider={provider} />
      <p>
        <HelpLink href={HELP[provider]}>
          {provider === "imap" ? "How to find the region, the server and the password" : "How to set this up, step by step"}
        </HelpLink>
      </p>

      <div
        onChange={() => {
          edits.current += 1;
          setEdited(true);
        }}
      >
        <Form
          submit="Test connection"
          waiting="Testing…"
          button={{ variant: "outline", className: "w-auto" }}
          work={async ({ secret, ...settings }) => {
            const version = edits.current;
            const job = await putConnection(migration.id, side, { auth: AUTH[provider], settings, ...(secret ? { secret } : {}) });
            return { version, job, test: await testConnection(migration.id, side) };
          }}
          done={({ version, job, test }) => {
            const tested = { ...job.connections[side]!, testOk: test.ok, testError: test.error };
            setMigration({ ...job, connections: { ...job.connections, [side]: tested } });
            setResult(test);
            if (version !== edits.current) return; // changed while the test ran, so it says nothing about what is typed now
            setEdited(false);
            if (test.ok) setSecret("");
          }}
          wayOut={(error) => wayOut(error, migration)}
        >
          {provider === "imap" ? (
            <>
              <Choices
                name="preset" label="Mail server" value={preset} onChange={setPreset}
                choices={[{ value: "workmail", title: "Amazon WorkMail" }, { value: "custom", title: "Other IMAP server" }]}
              />
              {preset === "workmail" ? (
                <>
                  <SelectField
                    label="Region" name="region" value={region} onChange={(e) => setRegion(e.target.value)}
                    options={WORKMAIL_REGIONS.map((r) => [r, r])}
                  />
                  <p className="mono flex items-start gap-1.5 text-sm text-fg-muted">
                    <Lock size={13} aria-hidden className="mt-1 shrink-0" />
                    <span className="break-all">Server: {workmailHost(region)}, port {IMAP_PORT}</span>
                  </p>
                </>
              ) : (
                <>
                  <Field label="Server" name="host" autoComplete="off" defaultValue={settings.host} />
                  <Field label="Port" name="port" inputMode="numeric" autoComplete="off" defaultValue={settings.port ?? IMAP_PORT} />
                  <SelectField
                    label="Encryption" name="security" defaultValue={settings.security}
                    options={[["implicit", "TLS from the start (port 993)"], ["starttls", "STARTTLS (port 143)"]]}
                  />
                </>
              )}
              <Field label="Username" {...account} />
              <Field label="Password" type="password" autoComplete="new-password" {...secretField} onChange={(e) => setSecret(e.target.value)} />
            </>
          ) : provider === "graph" ? (
            <>
              <Field label="Tenant ID" name="tenantId" autoComplete="off" defaultValue={settings.tenantId} />
              <Field label="Client ID" name="clientId" autoComplete="off" defaultValue={settings.clientId} />
              <Field label="Account email" {...account} />
              <Field label="Client secret" type="password" autoComplete="new-password" {...secretField} onChange={(e) => setSecret(e.target.value)} />
            </>
          ) : (
            <>
              <Field label="Account email" {...account} />
              <AreaField label="Service account JSON" rows={6} {...secretField} onChange={(e) => setSecret(e.target.value)} />
            </>
          )}
          <p className="flex items-start gap-1.5 text-sm text-fg-muted">
            <ShieldCheck size={14} aria-hidden className="mt-0.5 shrink-0 text-success" /> We copy your mail. We never store its contents.
          </p>
        </Form>
        {isOpen(migration) ? (
          <p className="mt-1.5 text-xs text-fg-muted">The test signs in and counts the folders. It can take up to 3 minutes.</p>
        ) : null}
      </div>

      <div role="status">
        {isGood ? (
          <p className="flex items-start gap-1.5">
            <CheckCircle2 size={16} aria-hidden className="mt-1 shrink-0 text-success" />
            <span>Connected. {result ? found(result) : "The last test passed."}</span>
          </p>
        ) : null}
      </div>
      {saved?.testError && !isEdited ? <ExplainedAlert error={saved.testError} guide={HELP[provider]} /> : null}

      <div className="space-y-1.5">
        <Button
          type="button" size="lg" disabled={!isGood}
          onClick={() => navigate(`/migrations/${migration.id}/${side === "from" ? "connect/to" : "scope"}`)}
        >
          Continue
        </Button>
        {isGood || !isOpen(migration) ? null : <p className="text-xs text-fg-muted">Test the connection to continue.</p>}
      </div>
    </div>
  );
}
