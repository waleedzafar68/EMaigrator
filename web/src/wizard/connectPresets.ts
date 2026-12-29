import type { AuthMethod, ProviderId } from "../api/types";

export const WORKMAIL_REGIONS: [region: string, name: string][] = [
  ["us-east-1", "US East, N. Virginia (us-east-1)"],
  ["us-west-2", "US West, Oregon (us-west-2)"],
  ["eu-west-1", "Europe, Ireland (eu-west-1)"],
];

export function workmailHost(region: string): string {
  return `imap.mail.${region}.awsapps.com`;
}

export const IMAP_PORT = "993";
/** The usual port of each encryption. */
export const PORTS = { implicit: IMAP_PORT, starttls: "143" };

export const AUTH: Record<ProviderId, AuthMethod> = {
  imap: "ImapBasic", graph: "GraphAppOAuth", gmail: "GmailServiceAccountDwd",
};
