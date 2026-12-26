import type { AuthMethod, ProviderId } from "../api/types";

export const WORKMAIL_REGIONS = ["us-east-1", "us-west-2", "eu-west-1"] as const;

export function workmailHost(region: string): string {
  return `imap.mail.${region}.awsapps.com`;
}

export const IMAP_PORT = "993";

export const AUTH: Record<ProviderId, AuthMethod> = {
  imap: "ImapBasic", graph: "GraphAppOAuth", gmail: "GmailServiceAccountDwd",
};
