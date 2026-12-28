// The build fails when a type of types.ts and its Rust type differ. Nothing here runs.
import type { components } from "./generated";
import type * as Api from "./types";

type Wire = components["schemas"];

// keyof: two types are assignable both ways when one of them lacks an optional field.
type Same<A, B> = [A] extends [B]
  ? [B] extends [A]
    ? [keyof A] extends [keyof B]
      ? [keyof B] extends [keyof A]
        ? true
        : never
      : never
    : never
  : never;
declare function same<A, B>(equal: Same<A, B>): void;

same<Api.ProviderId, Wire["ProviderId"]>(true);
same<Api.ConnectionSide, Wire["ConnectionSide"]>(true);
same<Api.MigrationMode, Wire["MigrationMode"]>(true);
same<Api.JobStatus, Wire["JobStatus"]>(true);
same<Api.MailboxStatus, Wire["MailboxStatus"]>(true);
same<Api.LedgerStatus, Wire["LedgerStatus"]>(true);
same<Api.AuthMethod, Wire["AuthMethod"]>(true);
same<Api.Severity, Wire["Severity"]>(true);
same<Api.RemediationAction, Wire["RemediationAction"]>(true);
same<Api.IssueType, Wire["IssueType"]>(true);
same<Api.FolderPath, Wire["FolderPath"]>(true);
same<Api.ErrorCode, Wire["ErrorCode"]>(true);
same<Api.ApiErrorBody, Wire["ApiErrorBody"]>(true);
same<Api.Explained, Wire["Explained"]>(true);
same<Api.RegisterRequest, Wire["RegisterRequest"]>(true);
same<Api.LoginRequest, Wire["LoginRequest"]>(true);
same<Api.Me, Wire["Me"]>(true);
same<Api.InviteRequest, Wire["InviteRequest"]>(true);
same<Api.InviteResponse, Wire["InviteResponse"]>(true);
same<Api.Person, Wire["Person"]>(true);
same<Api.People, Wire["People"]>(true);
same<Api.SetAdminRequest, Wire["SetAdminRequest"]>(true);
same<Api.ResetRequest, Wire["ResetRequest"]>(true);
same<Api.ResetConfirm, Wire["ResetConfirm"]>(true);
same<Api.ProviderCapability, Wire["ProviderCapability"]>(true);
same<Api.Counts, Wire["Counts"]>(true);
same<Api.MailboxProgress, Wire["MailboxProgress"]>(true);
same<Api.ReconcileProgress, Wire["ReconcileProgress"]>(true);
same<Api.Progress, Wire["Progress"]>(true);
same<Api.ConnectionView, Wire["ConnectionView"]>(true);
same<Api.Migration["connections"], Wire["Connections"]>(true);
same<Api.Migration, Wire["Migration"]>(true);
same<Api.SetEndpointsRequest, Wire["SetEndpointsRequest"]>(true);
same<Api.SetModeRequest, Wire["SetModeRequest"]>(true);
same<Api.ConnectionRequest, Wire["ConnectionRequest"]>(true);
same<Api.ConnectionTestResult, Wire["ConnectionTestResult"]>(true);
same<Api.MailboxPair, Wire["MailboxPair"]>(true);
same<Api.ScopeRequest, Wire["ScopeRequest"]>(true);
same<NonNullable<Api.ScopeRequest["sourceConnection"]>, Wire["SourceConnection"]>(true);
same<Api.PreflightIssue, Wire["PreflightIssue"]>(true);
same<Api.Estimate, Wire["Estimate"]>(true);
same<Api.PreflightPlan, Wire["PreflightPlan"]>(true);
same<Api.ApproveRequest, Wire["ApproveRequest"]>(true);
same<Api.ApproveRequest["resolutions"][number], Wire["IssueAnswer"]>(true);
same<Api.FolderResult, Wire["FolderResult"]>(true);
same<Api.Results, Wire["Results"]>(true);
same<Api.Results["failures"][number], Wire["Failures"]>(true);
same<Api.Results["notes"][number], Wire["Failures"]>(true);
same<Api.ExplainRequest, Wire["ExplainRequest"]>(true);
same<Api.AiExplanation, Wire["AiExplanation"]>(true);
same<Api.AuditEntry, Wire["AuditEntry"]>(true);
same<Api.PageOf<Api.Migration>, Wire["PageOf_Migration"]>(true);
same<Api.PageOf<Api.AuditEntry>, Wire["PageOf_AuditEntry"]>(true);
same<Api.StreamEvents, Wire["StreamEvents"]>(true);
same<Api.StreamEvents["snapshot"], Wire["StreamEvents"]["snapshot"]>(true);
same<Api.StreamEvents["progress"], Wire["StreamEvents"]["progress"]>(true);
same<Api.StreamEvents["status"], Wire["StreamEvents"]["status"]>(true);
same<Api.StreamEvents["preflight"], Wire["StreamEvents"]["preflight"]>(true);
same<Api.StreamEvents["session-expired"], Wire["StreamEvents"]["session-expired"]>(true);
same<Api.StreamEvents["snapshot"]["migrations"][number], Wire["SnapshotMigration"]>(true);
