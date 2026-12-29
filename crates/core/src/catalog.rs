//! What each error code means to the user, and the way out.

use std::sync::LazyLock;

use regex::{RegexSet, RegexSetBuilder};

use crate::{ErrorCode, ErrorRule, RemediationAction, Severity, Side};

use RemediationAction::{None as Nothing, RetryWithBackoff as Retry, SkipMessage as Skip};
use Severity::{Blocker, Info, Warning};

const WORKMAIL: &str = "/docs/connectors/workmail-imap/";
const M365: &str = "/docs/connectors/microsoft-365/";
const GOOGLE: &str = "/docs/connectors/google-workspace/";
const RATE: &str = "/docs/running-migrations/rate-limits/";
const AGAIN: &str = "/docs/running-migrations/pause-resume-retry/";
const RECONCILE: &str = "/docs/running-migrations/reconcile/";
const PREFLIGHT: &str = "/docs/running-migrations/preflight/";
const NOT_MOVED: &str = "/docs/introduction/what-is-not-migrated/";
const CONFIG: &str = "/docs/self-hosting/configuration/";
const SECRETS: &str = "/docs/security/credentials/";
const ISSUES: &str = "/docs/troubleshooting/known-issues/";

const fn rule(
    pattern: &'static str,
    public_code: &'static str,
    diagnosis: &'static str,
    suggestion: &'static str,
    action: RemediationAction,
    severity: Severity,
    help: &'static str,
) -> ErrorRule {
    ErrorRule {
        pattern,
        public_code,
        diagnosis,
        suggestion,
        action,
        severity,
        help: Some(help),
    }
}

/// The order matters: a special rule stands before the general one that would also match it.
#[rustfmt::skip]
pub static ERROR_RULES: &[ErrorRule] = &[
    rule(r"^imap:(auth-failed|not-authenticated)$", "IMAP_AUTH_FAILED", "The mail server refused the sign-in.", "Check the username and the password. WorkMail needs the full email address as the username, and the right region.", Nothing, Blocker, WORKMAIL),
    rule(r"^imap:tls-handshake-failed$", "IMAP_TLS_FAILED", "A secure connection to the mail server could not be set up.", "Check the host name and the port. For a private certificate authority, set imap.extra_ca_file.", Nothing, Blocker, WORKMAIL),
    rule(r"^imap:host-blocked$", "IMAP_HOST_BLOCKED", "This server address or port is not allowed.", "Use a public host name and port 993 or 143. For another port set EMAIGRATOR_IMAP__ALLOWED_PORTS, for a server in your own network EMAIGRATOR_IMAP__ALLOWED_PRIVATE_HOSTS, then start the program again.", Nothing, Blocker, CONFIG),
    rule(r"^imap:config$", "IMAP_SETTINGS_INVALID", "The connection settings are not complete.", "Open the connection step, complete every field and test again.", Nothing, Blocker, WORKMAIL),
    rule(r"^imap:throttled$", "IMAP_THROTTLED", "The mail server asked us to slow down.", "Nothing to do. The run waits and goes on by itself.", Retry, Info, RATE),
    rule(r"^imap:limit$", "IMAP_LIMIT_REACHED", "The mail server reached one of its fixed limits.", "Ask the mail provider which limit applies, then run again.", Nothing, Warning, RATE),
    rule(r"^imap:over-quota$", "IMAP_MAILBOX_FULL", "The destination mailbox is full.", "Free some space or raise the quota, then run again.", Nothing, Blocker, AGAIN),
    rule(r"^imap:too-big$", "IMAP_MESSAGE_TOO_LARGE", "The message is larger than the mail server or this program accepts.", "Save this message as a file, or leave it out.", Skip, Warning, NOT_MOVED),
    rule(r"^imap:folder-not-found$", "IMAP_FOLDER_NOT_FOUND", "The folder is not on the mail server any more.", "Check whether the folder was renamed or deleted, then run again.", Nothing, Warning, AGAIN),
    rule(r"^imap:folder-not-created$", "IMAP_FOLDER_NOT_CREATED", "The mail server refused to make a folder in the new mailbox.", "Create this folder by hand in the new mailbox, then run again. The program uses folders that are already there. If the server allows no such name, rename it in the old mailbox, or leave it out in a new migration. In a test of the connection it is the folder EMaigrator test.", Nothing, Warning, AGAIN),
    rule(r"^imap:test-folder-left$", "IMAP_TEST_FOLDER_LEFT", "The test of the connection has left its folder EMaigrator test in the mailbox. The mail server refused to delete it, or did not answer in time.", "Test again: the test uses the folder that is there now. Delete the folder EMaigrator test by hand after the migration.", Nothing, Warning, WORKMAIL),
    rule(r"^imap:cannot-add-attachment$", "IMAP_CANNOT_ADD_ATTACHMENT", "The copy of this message in the new mailbox lacks an attachment. No program can add one later at this kind of mail server.", "Open the message in both mailboxes and compare the attachments. Save the missing one from the old mailbox, or copy the whole message by hand.", Skip, Warning, ISSUES),
    rule(r"^imap:message-gone$", "IMAP_MESSAGE_NOT_GIVEN", "The mail server lists this message, but says that it is not there when the program asks for it.", "Run again. If the same message fails again, copy it by hand.", Skip, Warning, AGAIN),
    rule(r"^imap:folder-list-unreadable$", "IMAP_FOLDER_LIST_UNREADABLE", "The mail server sent a folder list that this program cannot read.", "Look at the folder names on the mail server. Rename folders with unusual characters, then run again.", Nothing, Blocker, WORKMAIL),
    rule(r"^imap:folder-list-too-big$", "IMAP_FOLDER_LIST_TOO_BIG", "The folder list of this mailbox is larger than this program reads.", "Remove folders that nobody needs from this mailbox, then test again.", Nothing, Blocker, WORKMAIL),
    rule(r"^imap:uidvalidity-changed$", "IMAP_FOLDER_RENUMBERED", "The mail server renumbered this folder during the run.", "Run again.", Retry, Warning, AGAIN),
    rule(r"^imap:(unavailable|connection-lost|connect-failed|not-connected|timeout|protocol-error|short-listing)$", "IMAP_UNAVAILABLE", "The mail server could not be reached or did not answer correctly.", "If this goes on, check the host name, the port and the firewall, or ask the administrator of the mail server to do it.", Retry, Warning, WORKMAIL),
    rule(r"^imap:command-bad$", "IMAP_COMMAND_NOT_UNDERSTOOD", "The mail server did not understand a command of this program.", "Run again. If it fails again, report the problem with this code. A message that failed can be copied by hand.", Skip, Warning, ISSUES),
    rule(r"^imap:command-(no|ok)$", "IMAP_COMMAND_REFUSED", "The mail server refused a command or gave an answer that cannot be used.", "Run again. If it fails again, copy this message by hand, or the mail of this folder.", Skip, Warning, ISSUES),
    rule(r"^graph:(429|509)(:|$)", "GRAPH_THROTTLED", "Microsoft 365 asked us to slow down.", "Nothing to do. The run waits and goes on by itself.", Retry, Info, RATE),
    rule(r"^graph:(over-quota|507)(:|$)", "GRAPH_MAILBOX_FULL", "The Microsoft 365 mailbox is full.", "Free space or assign a larger plan, then run again. Mail that has arrived is not copied twice.", Nothing, Blocker, AGAIN),
    // The words of Microsoft 365 with a known meaning, for any status. An unknown word goes on to the rules of its status.
    rule(r"^graph:[45]\d\d:(ErrorMimeContentInvalid|ErrorMimeContentInvalidBase64String|ErrorMimeContentConversionFailed|ErrorContentConversionFailed|ErrorCorruptData|ErrorItemCorrupt)$", "GRAPH_MESSAGE_UNREADABLE", "Microsoft 365 cannot read the content of this message. It may be damaged.", "Open the message in the old mailbox. If it opens there, copy it by hand or save it as a file.", Skip, Warning, ISSUES),
    rule(r"^graph:[45]\d\d:(ErrorVirusDetected|ErrorVirusMessageDeleted)$", "GRAPH_VIRUS_FOUND", "Microsoft 365 found a virus in this message.", "Do not open its attachments. Leave the message out, or ask your administrator to check it. If it is clean, copy it by hand.", Skip, Warning, ISSUES),
    rule(r"^graph:[45]\d\d:(ErrorMessageSizeExceeded)$", "GRAPH_MESSAGE_TOO_LARGE", "The message is larger than Microsoft 365 accepts.", "Save this message as a file, or leave it out.", Skip, Warning, NOT_MOVED),
    rule(r"^graph:[45]\d\d:(ErrorInvalidRecipients)$", "GRAPH_RECIPIENT_INVALID", "Microsoft 365 did not accept the recipients of this message.", "Look at the To and Cc lines in the old mailbox. Copy the message by hand, or save it as a file.", Skip, Warning, ISSUES),
    rule(r"^graph:[45]\d\d:(ErrorItemSavePropertyError|ErrorPropertyUpdate)$", "GRAPH_DETAIL_REFUSED", "Microsoft 365 did not accept a detail of this message, such as a date, a flag or a category.", "Copy the message by hand, and report the problem with this code.", Skip, Warning, ISSUES),
    rule(r"^graph:[45]\d\d:(ErrorIrresolvableConflict)$", "GRAPH_CHANGED_MEANWHILE", "The message was changed in Microsoft 365 while the program worked on it.", "Run again. If the same message fails again, copy it by hand.", Retry, Warning, AGAIN),
    rule(r"^graph:[45]\d\d:(ErrorFolderExists|nameAlreadyExists)$", "GRAPH_FOLDER_NAME_TAKEN", "The new mailbox already uses the name of a folder from the old mailbox, and the program cannot copy into it.", "Look in the new mailbox for a folder of this name, also with _ at its end, and look among the search folders too. Rename what you find, then run again. If that does not help, start a new migration and exclude this folder.", Nothing, Warning, AGAIN),
    rule(r"^graph:[45]\d\d:(ErrorFolderSave|ErrorFolderSaveFailed|ErrorFolderSavePropertyError)$", "GRAPH_FOLDER_NOT_CREATED", "Microsoft 365 could not create a folder in the new mailbox.", "Create this folder by hand in the new mailbox, then run again. The program uses folders that are already there.", Nothing, Warning, AGAIN),
    rule(r"^graph:[45]\d\d:(ErrorFolderNotFound|ErrorParentFolderNotFound|ErrorToFolderNotFound)$", "GRAPH_FOLDER_GONE", "A folder that this run needs was not found in Microsoft 365.", "Check whether somebody deleted a folder during the run, then run again.", Retry, Warning, AGAIN),
    rule(r"^graph:[45]\d\d:(MailboxNotEnabledForRESTAPI|MailboxNotSupportedForRESTAPI|ErrorInvalidLicense)$", "GRAPH_MAILBOX_NOT_OPEN", "Microsoft 365 does not open this mailbox to apps.", "Check that the user has a licence with Exchange Online and that the mailbox is switched on. An old mailbox on your own Exchange server can be read with Other IMAP server, if that server offers IMAP.", Nothing, Blocker, M365),
    rule(r"^graph:[45]\d\d:(ErrorMailboxMoveInProgress)$", "GRAPH_MAILBOX_MOVING", "Microsoft 365 is moving this mailbox to another server.", "Wait some hours, then run again. Mail that has arrived is not copied twice.", Retry, Warning, AGAIN),
    rule(r"^graph:[45]\d\d:(ErrorInvalidIdMalformed|ErrorInvalidPropertyRequest|ErrorInvalidExtendedProperty|ErrorInvalidExtendedPropertyValue|InefficientFilter)$", "GRAPH_REQUEST_NOT_UNDERSTOOD", "This program sent a request that Microsoft 365 does not accept.", "This is an error of the program. Copy by hand what could not be copied, and report the problem with this code.", Skip, Warning, ISSUES),
    rule(r"^graph:((408|5\d\d)(:|$)|(timeout|connect-failed|connection-lost|token:unavailable|upload-expired)$)", "GRAPH_TEMPORARY_FAULT", "Microsoft 365 had a temporary fault.", "If this goes on, look at the service health page of Microsoft 365.", Retry, Warning, AGAIN),
    rule(r"^graph:(401(:|$)|token:)", "GRAPH_SIGN_IN_REFUSED", "Microsoft 365 refused the sign-in of the app.", "Check the tenant id, the client id and the client secret. A client secret expires.", Nothing, Blocker, M365),
    rule(r"^graph:write-check-failed$", "GRAPH_WRITE_CHECK_FAILED", "Microsoft 365 did not confirm that the app may write to this mailbox.", "If the app may open every mailbox: in Entra, under API permissions, Mail.ReadWrite must be of the type Application and show the status Granted. If not, click Grant admin consent. If you limited the app to some mailboxes, do not click it: it opens every mailbox to the app. With a limit, the app needs the role Application Mail.ReadWrite for this mailbox. Check the address of the mailbox too, then test again.", Nothing, Blocker, M365),
    rule(r"^graph:403(:|$)", "GRAPH_ACCESS_DENIED", "The app has no permission for this mailbox.", "If the app may open every mailbox: in Entra, under API permissions, Mail.ReadWrite must be of the type Application and show the status Granted. If not, click Grant admin consent. If you limited the app to some mailboxes, do not click it: it opens every mailbox to the app. With a limit, the app needs the role Application Mail.Read for a source mailbox, or Application Mail.ReadWrite for a destination mailbox. A change can take 30 minutes to 2 hours.", Nothing, Blocker, M365),
    rule(r"^graph:attachment-(upload-failed|not-found-in-source)$", "GRAPH_ATTACHMENT_FAILED", "An attachment could not be added to the message.", "Use Check and repair. It adds only what is missing.", Retry, Warning, RECONCILE),
    rule(r"^graph:(413:)?too[-_]large[-_]signed$", "GRAPH_SIGNED_MESSAGE_TOO_LARGE", "The message is signed or encrypted, and too large to send in one piece.", "Save it as a file. Sending it in parts would break the signature.", Skip, Warning, NOT_MOVED),
    rule(r"^graph:(413(:|$)|too-large$)", "GRAPH_MESSAGE_TOO_LARGE", "The message is larger than Microsoft 365 accepts.", "Save this message as a file, or leave it out.", Skip, Warning, NOT_MOVED),
    rule(r"^graph:404(:|$)", "GRAPH_NOT_FOUND", "The mailbox or the folder was not found in Microsoft 365.", "Check the address and that the user has a licence with a mailbox. If only some messages failed, run the migration again instead. If the same message fails again, copy it by hand.", Nothing, Blocker, M365),
    rule(r"^graph:not-a-message$", "GRAPH_NOT_A_MESSAGE", "Microsoft 365 did not send this message in a form that can be copied.", "Run again. If the same message fails again, copy it by hand.", Skip, Warning, ISSUES),
    rule(r"^graph:4\d\d(:|$)", "GRAPH_REQUEST_REFUSED", "Microsoft 365 refused this message or folder.", "Run again. If it fails again, copy the message by hand, or create the folder by hand.", Skip, Warning, ISSUES),
    rule(r"^graph:config$", "GRAPH_SETTINGS_INVALID", "The connection settings are not complete.", "Open the connection step, complete every field and test again.", Nothing, Blocker, M365),
    rule(r"^graph:host-refused$", "GRAPH_ADDRESS_REFUSED", "Microsoft 365 sent an address that this program does not trust.", "Check whether a proxy in your network changes the answers, then run again.", Nothing, Blocker, ISSUES),
    rule(r"^gmail:403:(dailyLimitExceeded|quotaExceeded)$", "GMAIL_DAILY_LIMIT", "The daily limit of this Google account is used up.", "The run waits and goes on by itself. If this happens often, raise the quota of the Gmail API in the Google Cloud console.", Retry, Info, RATE),
    rule(r"^gmail:(429(:|$)|403:(user)?rateLimitExceeded$)", "GMAIL_THROTTLED", "Google asked us to slow down.", "Nothing to do. The run waits and goes on by itself.", Retry, Info, RATE),
    rule(r"^gmail:((408|5\d\d)(:|$)|(timeout|connect-failed|connection-lost|token:unavailable)$)", "GMAIL_TEMPORARY_FAULT", "Google had a temporary fault.", "If this goes on, look at the status page of Google Workspace.", Retry, Warning, AGAIN),
    rule(r"^gmail:token:invalid_grant$", "GMAIL_ADDRESS_OR_KEY_REFUSED", "Google does not know this address, or does not accept the key.", "Check the address of the mailbox. Check that the key file is not deleted or expired in the Google Cloud console, and that the clock of this computer is right.", Nothing, Blocker, GOOGLE),
    rule(r"^gmail:token:", "GMAIL_ACCESS_NOT_GRANTED", "Google did not accept the service account for this mailbox.", "Check the key file. Domain-wide delegation must list its client id with the scope https://www.googleapis.com/auth/gmail.readonly to read mail. To write mail it also needs https://www.googleapis.com/auth/gmail.insert and https://www.googleapis.com/auth/gmail.labels in the same list. A new grant may take up to 24 hours.", Nothing, Blocker, GOOGLE),
    rule(r"^gmail:(400|403):(failedPrecondition|accessNotConfigured|domainPolicy)$", "GMAIL_SWITCHED_OFF", "Google does not allow the program to use this mailbox.", "Ask the administrator of your Google account to check two things. In the Google admin console, Gmail must be switched on for this person. In the Google Cloud console, the Gmail API must be switched on for the project of the key file. Then try again.", Nothing, Blocker, GOOGLE),
    rule(r"^gmail:(401|403)(:|$)", "GMAIL_ACCESS_DENIED", "Google refused access to this mailbox.", "Check that the mailbox exists and that the scopes of the guide are granted.", Nothing, Blocker, GOOGLE),
    rule(r"^gmail:(404(:|$)|label-not-found$)", "GMAIL_NOT_FOUND", "The mailbox, the message or the label was not found in Gmail.", "Check whether it was renamed or deleted, then run again. If the same message fails again, copy it by hand.", Nothing, Warning, GOOGLE),
    rule(r"^gmail:(413(:|$)|too-large$)", "GMAIL_MESSAGE_TOO_LARGE", "The message is larger than Gmail accepts.", "Save this message as a file, or leave it out.", Skip, Warning, NOT_MOVED),
    // The two notes of a message that has arrived.
    rule(r"^gmail:date-from-header$", "GMAIL_DATE_FROM_HEADER", "This mail has arrived, but Gmail may show another date for it than the old mailbox.", "Nothing to do. Gmail takes the date from the message, usually the day on which it was sent. This cannot be changed.", Nothing, Info, NOT_MOVED),
    rule(r"^gmail:label-replaced$", "GMAIL_LABEL_REPLACED", "This mail has arrived, but Gmail did not accept one of its labels. Gmail uses labels in place of folders.", "Nothing to do. You find the mail under the label of its folder or in All Mail. Sent mail may be under Sent Mail (imported), and drafts under Drafts (imported). The results still name the folder that the mail was meant for.", Nothing, Info, NOT_MOVED),
    rule(r"^gmail:cannot-add-attachment$", "GMAIL_CANNOT_ADD_ATTACHMENT", "The copy of this message in the new mailbox lacks an attachment. Gmail lets no program add one later.", "Open the message in both mailboxes and compare the attachments. Save the missing one from the old mailbox, or copy the whole message by hand.", Skip, Warning, ISSUES),
    rule(r"^gmail:4\d\d(:|$)", "GMAIL_REQUEST_REFUSED", "Google refused this message or folder.", "Run again. If it fails again, copy the message by hand, or create the folder as a label by hand.", Skip, Warning, ISSUES),
    rule(r"^gmail:config$", "GMAIL_SETTINGS_INVALID", "The connection settings are not complete.", "Open the connection step, complete every field and test again.", Nothing, Blocker, GOOGLE),
    rule(r"^engine:source-gone$", "SOURCE_MESSAGE_GONE", "The message is no longer in its folder of the old mailbox.", "If somebody deleted it, there is nothing to do. If somebody moved it, run again to copy it from its new folder.", Nothing, Info, AGAIN),
    rule(r"^engine:missing-at-destination$", "MISSING_AT_DESTINATION", "Some copied messages were not found at the destination when the run ended.", "Use Check and repair. It copies only what is missing.", Retry, Warning, RECONCILE),
    rule(r"^engine:source-changed$", "SOURCE_CHANGED", "The old mailbox changed after this run had read its list of messages: for example, new mail arrived, or mail or a folder was moved. Some of its mail may not be in the new mailbox yet.", "Run it again to copy the new mail. Mail that you moved to another folder in between is copied to that folder too.", Nothing, Info, AGAIN),
    rule(r"^engine:not-checked$", "NOT_CHECKED", "A folder of the new mailbox could not be read, so nobody knows whether every copy is there.", "Run it again. If this message comes back, ask the administrator of the new mailbox which folder cannot be opened.", Retry, Warning, AGAIN),
    rule(r"^engine:worker-gave-up$", "MAILBOX_GAVE_UP", "The program stopped several times while it worked on this mailbox.", "Run again. If it happens again, look at the log of the program.", Retry, Blocker, ISSUES),
    rule(r"^engine:unreachable$", "SERVER_UNREACHABLE", "A mail server or the database of the program could not be reached, and the program stopped trying.", "Check the network and the server, then run again.", Retry, Blocker, AGAIN),
    rule(r"^engine:folder-plan-failed$", "FOLDER_PLAN_FAILED", "A folder name still breaks a rule of the destination.", "Start a new migration. Its check before the start asks for another name for the folder.", Nothing, Blocker, PREFLIGHT),
    rule(r"^engine:folder-of-others$", "FOLDER_OF_OTHERS", "An earlier run included this folder. Now the old mail server says that it belongs to other people, or hides it, so this run left it out.", "If the mail is yours, compare the folder in both mailboxes and copy by hand what is missing. If not, there is nothing to do. This warning comes back in each later run.", Nothing, Warning, ISSUES),
    rule(r"^engine:secret-unreadable$", "SECRET_UNREADABLE", "The stored password is gone or damaged.", "Enter the password again.", Nothing, Blocker, SECRETS),
    rule(r"^engine:key-service$", "KEY_SERVICE_FAILED", "The key that opens the stored password was not available.", "The log of the program names the reason. After a change of the master key or of secrets.mode, put the old setting back, or add the old key to secrets.previous_keys. With Azure Key Vault, check that it can be reached and that every version of the key is still enabled.", Retry, Blocker, SECRETS),
    rule(r"^engine:message-crashed$", "MESSAGE_CRASHED", "The program made an error while it worked on this message.", "Run again. If the same message fails again, copy it by hand and report the problem.", Skip, Warning, ISSUES),
    rule(r"^engine:attachment-unreadable$", "ATTACHMENT_UNREADABLE", "An attachment of this message is damaged at the source and could not be added.", "Open the message at the source and save the attachment by hand.", Skip, Warning, ISSUES),
    rule(r"^engine:attachments-differ$", "ATTACHMENTS_DIFFER", "The program cannot tell whether the copy in the new mailbox has all attachments of the original message.", "Open the message in both mailboxes and compare the attachments. Copy a missing one by hand. This warning can stay after that.", Skip, Warning, ISSUES),
    rule(r"^engine:same-message-id$", "SAME_MESSAGE_ID", "The program cannot tell whether this message was copied, or whether its copy has all attachments. Another message or copy may have the same Message-ID.", "Find the messages with this Message-ID in both mailboxes. The new mailbox must have one copy of each, with its attachments. Copy by hand what is missing. Only if a folder or a message of the old mailbox could not be read: solve that first and start Check and repair again. This warning can stay after that.", Skip, Warning, ISSUES),
    rule(r"^smtp:", "MAIL_NOT_SENT", "The mail server did not take the message.", "Check the [smtp] settings.", Retry, Info, CONFIG),
];

/// `None`: the caller shows `UNKNOWN_ERROR`.
pub fn explain(code: &ErrorCode) -> Option<&'static ErrorRule> {
    // One set in linear time. The first index is the first rule in list order.
    static SET: LazyLock<Option<RegexSet>> = LazyLock::new(|| {
        RegexSetBuilder::new(ERROR_RULES.iter().map(|rule| rule.pattern))
            .case_insensitive(true)
            .build()
            .ok()
    });
    let first = SET.as_ref()?.matches(code.side().0).into_iter().next()?;
    ERROR_RULES.get(first)
}

/// What stands before the diagnosis: which mailbox of the pair it is about, when the code says it.
pub fn whose(code: &ErrorCode) -> &'static str {
    match code.side().1 {
        None => "",
        Some(Side::From) => "Old mailbox: ",
        Some(Side::To) => "New mailbox: ",
    }
}

/// The advice for a mailbox that waits for its next try: without the sentences that order a new run, because this one goes
/// on by itself.
pub fn while_waiting(suggestion: &str) -> String {
    const RUNS: [&str; 4] = [
        "run again",
        "run it again",
        "run the migration",
        "check and repair",
    ];
    let mut kept: Vec<String> = Vec::new();
    let mut was_run = false;
    for text in suggestion.split_inclusive(". ") {
        let text = text.trim_end().replace(", then run again.", ".");
        let low = text.to_lowercase();
        // "It" is the run of the sentence before.
        let is_run =
            RUNS.iter().any(|run| low.contains(run)) || (was_run && text.starts_with("It "));
        if !is_run {
            kept.push(text);
        }
        was_run = is_run;
    }
    kept.join(" ")
}
