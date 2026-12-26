import { vi } from "vitest";
import type { ConnectionView, Explained, Migration, PreflightIssue, PreflightPlan, ProviderCapability } from "../api/types";
import { router } from "../app/router";
import { admin, fakeServer, json, open } from "./app";
import { aMigration } from "./fixtures";

export const providers: ProviderCapability[] = [
  { id: "imap", canBeSource: true, canBeDestination: false, canBatch: false, supportedAuth: ["ImapBasic"] },
  { id: "graph", canBeSource: false, canBeDestination: true, canBatch: true, supportedAuth: ["GraphAppOAuth"] },
];
export const batchProviders = providers.map((p) => ({ ...p, canBatch: true }));

const tested = { hasSecret: true, testedAt: "2027-01-04T09:05:00Z", testOk: true, testError: null };
export const workmail: ConnectionView = {
  provider: "imap", auth: "ImapBasic", ...tested,
  settings: { preset: "workmail", region: "eu-west-1", accountEmail: "alice@example.com" },
};
export const m365: ConnectionView = {
  provider: "graph", auth: "GraphAppOAuth", ...tested,
  settings: { tenantId: "contoso", clientId: "app-1", accountEmail: "alice@example.org" },
};
/** A draft that can be scanned. */
export const ready: Partial<Migration> = {
  from: "imap", to: "graph", wizardStep: 4, mailboxCount: 1, connections: { from: workmail, to: m365 },
};

export const authFailed: Explained = {
  code: "IMAP_AUTH_FAILED", detail: "imap:no:AUTHENTICATIONFAILED", diagnosis: "The mail server refused the sign-in.",
  suggestion: "Check the username and the password. WorkMail needs the full email address as the username, and the right region.", helpUrl: "https://emaigrator.com/docs/connectors/workmail-imap/",
};

export function anIssue(change?: Partial<PreflightIssue>): PreflightIssue {
  return {
    id: "i1", issueType: "IllegalFolderName", severity: "Warning", mailboxId: "b1", path: ["Rechnungen: 2024"], count: 12,
    recommendedAction: "SanitizeFolderName", options: ["SanitizeFolderName", "RenameFolder"],
    description: "The folder name contains a character that the destination does not allow: :", ...change,
  };
}

export function aPlan(change?: Partial<PreflightPlan>): PreflightPlan {
  return {
    scanning: false, scanNo: 1, issues: [],
    estimate: { mailboxCount: 1, folderCount: 14, messageCount: 3201, totalBytes: 262144000, estimatedDurationSeconds: 720 },
    ...change,
  };
}

/**
 * One job, opened at a step. Calls and answers without the address of the job: "PUT /scope". The server keeps what
 * `save` gives it, so a read or a reload answers that.
 */
export async function openStep(
  step: string,
  start: Partial<Migration>,
  answers: Record<string, (save: (change: Partial<Migration>) => Response) => Response | Promise<Response>> = {},
) {
  let job = aMigration(start);
  const at = `/migrations/${job.id}`;
  const save = (change: Partial<Migration>) => json(200, (job = { ...job, ...change }));
  const all = Object.entries(answers).map(([call, answer]) => [
    call.endsWith(" /providers") ? call : call.replace(" ", ` ${at}`), () => answer(save),
  ] as const);
  const calls = fakeServer({
    "GET /auth/me": () => json(200, admin),
    "GET /providers": () => json(200, providers),
    [`GET ${at}`]: () => json(200, job),
    ...Object.fromEntries(all),
  });
  const page = await open(`${at}/${step}`);
  return {
    ...page,
    save,
    sent: () => calls.filter(([call]) => !call.startsWith("GET ")).map(([call, body]) => [call.replace(at, ""), body] as const),
    asked: (call: string) => calls.filter(([made]) => made === call.replace(" ", ` ${at}`)).length,
    step: () => router.state.location.pathname.replace(`${at}/`, ""),
    async reload() {
      page.unmount();
      return open(router.state.location.pathname);
    },
  };
}

/** Lets a test wait for the next look at a scan without waiting for real. */
export const soon = () => vi.advanceTimersByTimeAsync(1500);
