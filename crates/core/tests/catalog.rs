//! The error codes and the rule each one reaches. The codes are stored, so a line here does not change.

use emaigrator_core::{
    ERROR_RULES, ErrorCode, ErrorRule, RemediationAction, Severity, Side, explain, while_waiting,
    whose,
};

/// Each rule's public code and the codes the connectors and the engine send for it.
const KNOWN: &str = "
IMAP_AUTH_FAILED: imap:auth-failed imap:not-authenticated
IMAP_TLS_FAILED: imap:tls-handshake-failed
IMAP_HOST_BLOCKED: imap:host-blocked
IMAP_SETTINGS_INVALID: imap:config
IMAP_THROTTLED: imap:throttled
IMAP_LIMIT_REACHED: imap:limit
IMAP_MAILBOX_FULL: imap:over-quota
IMAP_MESSAGE_TOO_LARGE: imap:too-big
IMAP_FOLDER_NOT_FOUND: imap:folder-not-found
IMAP_FOLDER_NOT_CREATED: imap:folder-not-created
IMAP_TEST_FOLDER_LEFT: imap:test-folder-left
IMAP_CANNOT_ADD_ATTACHMENT: imap:cannot-add-attachment
IMAP_MESSAGE_NOT_GIVEN: imap:message-gone
IMAP_FOLDER_LIST_UNREADABLE: imap:folder-list-unreadable
IMAP_FOLDER_LIST_TOO_BIG: imap:folder-list-too-big
IMAP_FOLDER_RENUMBERED: imap:uidvalidity-changed
IMAP_UNAVAILABLE: imap:unavailable imap:connection-lost imap:connect-failed imap:not-connected imap:timeout imap:protocol-error imap:short-listing
IMAP_COMMAND_NOT_UNDERSTOOD: imap:command-bad
IMAP_COMMAND_REFUSED: imap:command-no imap:command-ok
GRAPH_THROTTLED: graph:429:throttled graph:509
GRAPH_MAILBOX_FULL: graph:over-quota graph:507
GRAPH_TEMPORARY_FAULT: graph:408 graph:500 graph:502 graph:503:serviceUnavailable graph:504 graph:520:unknown graph:timeout graph:connect-failed graph:connection-lost graph:token:unavailable graph:upload-expired
GRAPH_SIGN_IN_REFUSED: graph:401:InvalidAuthenticationToken graph:token:invalid_client
GRAPH_ACCESS_DENIED: graph:403:ErrorAccessDenied graph:403:Authorization_RequestDenied
GRAPH_ATTACHMENT_FAILED: graph:attachment-upload-failed graph:attachment-not-found-in-source
GRAPH_SIGNED_MESSAGE_TOO_LARGE: graph:too_large_signed graph:413:too_large_signed graph:too-large-signed
GRAPH_MESSAGE_TOO_LARGE: graph:413 graph:too-large graph:400:ErrorMessageSizeExceeded
GRAPH_NOT_FOUND: graph:404:ErrorItemNotFound
GRAPH_REQUEST_REFUSED: graph:400 graph:400:unknown graph:400:Request_BadRequest graph:400:ErrorItemSave
GRAPH_MESSAGE_UNREADABLE: graph:400:ErrorMimeContentInvalid graph:400:ErrorMimeContentInvalidBase64String graph:500:ErrorMimeContentConversionFailed graph:500:ErrorContentConversionFailed graph:500:ErrorCorruptData graph:500:ErrorItemCorrupt
GRAPH_VIRUS_FOUND: graph:400:ErrorVirusDetected graph:404:ErrorVirusMessageDeleted
GRAPH_RECIPIENT_INVALID: graph:400:ErrorInvalidRecipients
GRAPH_CHANGED_MEANWHILE: graph:409:ErrorIrresolvableConflict graph:412:ErrorIrresolvableConflict
GRAPH_FOLDER_NAME_TAKEN: graph:409:ErrorFolderExists graph:400:ErrorFolderExists graph:409:nameAlreadyExists
GRAPH_FOLDER_NOT_CREATED: graph:400:ErrorFolderSave graph:400:ErrorFolderSaveFailed graph:400:ErrorFolderSavePropertyError
GRAPH_FOLDER_GONE: graph:404:ErrorFolderNotFound graph:404:ErrorParentFolderNotFound graph:404:ErrorToFolderNotFound
GRAPH_DETAIL_REFUSED: graph:400:ErrorItemSavePropertyError graph:400:ErrorPropertyUpdate
GRAPH_REQUEST_NOT_UNDERSTOOD: graph:400:ErrorInvalidIdMalformed graph:400:ErrorInvalidPropertyRequest graph:400:ErrorInvalidExtendedProperty graph:400:ErrorInvalidExtendedPropertyValue graph:400:InefficientFilter
GRAPH_MAILBOX_NOT_OPEN: graph:404:MailboxNotEnabledForRESTAPI graph:403:MailboxNotSupportedForRESTAPI graph:403:ErrorInvalidLicense
GRAPH_MAILBOX_MOVING: graph:503:ErrorMailboxMoveInProgress
GRAPH_WRITE_CHECK_FAILED: graph:write-check-failed
GRAPH_SETTINGS_INVALID: graph:config
GRAPH_ADDRESS_REFUSED: graph:host-refused
GRAPH_NOT_A_MESSAGE: graph:not-a-message
GMAIL_DAILY_LIMIT: gmail:403:dailyLimitExceeded gmail:403:quotaExceeded
GMAIL_THROTTLED: gmail:429:rateLimitExceeded gmail:429:userRateLimitExceeded gmail:403:rateLimitExceeded gmail:403:userRateLimitExceeded
GMAIL_TEMPORARY_FAULT: gmail:token:unavailable gmail:500:backendError gmail:503 gmail:timeout gmail:connect-failed gmail:connection-lost
GMAIL_ADDRESS_OR_KEY_REFUSED: gmail:token:invalid_grant
GMAIL_ACCESS_NOT_GRANTED: gmail:token:unauthorized_client gmail:token:access_denied gmail:token:invalid_client gmail:token:invalid_scope gmail:token:refused gmail:token:disabled_client gmail:token:deleted_client gmail:token:admin_policy_enforced gmail:token:org_internal
GMAIL_SWITCHED_OFF: gmail:400:failedPrecondition gmail:403:failedPrecondition gmail:403:accessNotConfigured gmail:403:domainPolicy
GMAIL_ACCESS_DENIED: gmail:401:authError gmail:403:insufficientPermissions
GMAIL_NOT_FOUND: gmail:404:notFound gmail:label-not-found
GMAIL_MESSAGE_TOO_LARGE: gmail:413 gmail:too-large
GMAIL_DATE_FROM_HEADER: gmail:date-from-header
GMAIL_LABEL_REPLACED: gmail:label-replaced
GMAIL_CANNOT_ADD_ATTACHMENT: gmail:cannot-add-attachment
GMAIL_REQUEST_REFUSED: gmail:400:invalidArgument
GMAIL_SETTINGS_INVALID: gmail:config
SOURCE_MESSAGE_GONE: engine:source-gone
MISSING_AT_DESTINATION: engine:missing-at-destination
SOURCE_CHANGED: engine:source-changed
NOT_CHECKED: engine:not-checked
MAILBOX_GAVE_UP: engine:worker-gave-up
SERVER_UNREACHABLE: engine:unreachable
FOLDER_PLAN_FAILED: engine:folder-plan-failed
FOLDER_OF_OTHERS: engine:folder-of-others
SECRET_UNREADABLE: engine:secret-unreadable
KEY_SERVICE_FAILED: engine:key-service
MESSAGE_CRASHED: engine:message-crashed
ATTACHMENT_UNREADABLE: engine:attachment-unreadable
ATTACHMENTS_DIFFER: engine:attachments-differ
SAME_MESSAGE_ID: engine:same-message-id
MAIL_NOT_SENT: smtp:451 smtp:550 smtp:unreachable
";

fn rule(code: &str) -> Option<&'static ErrorRule> {
    explain(&ErrorCode::new(code))
}

fn public(code: &str) -> Option<&'static str> {
    rule(code).map(|rule| rule.public_code)
}

#[test]
fn g22_every_known_code_has_a_rule() {
    let known: Vec<(&str, &str)> = KNOWN
        .trim()
        .lines()
        .map(|line| line.split_once(": ").unwrap())
        .collect();
    for (expected, codes) in &known {
        for code in codes.split(' ') {
            assert_eq!(public(code), Some(*expected), "{code}");
            assert_eq!(public(&code.to_uppercase()), Some(*expected), "{code}");
        }
    }
    for code in [
        "",
        "graph:unknown",
        "imap:unknown",
        "gmail:unknown",
        "graph:4290",
        "ximap:auth-failed",
        "graph:200",
        "imap:limit-x",
    ] {
        assert_eq!(public(code), None, "{code}");
    }
    // A rule that wins no code here has a dead pattern, or nothing sends its code.
    for wanted in ERROR_RULES {
        let wins = known
            .iter()
            .flat_map(|(_, codes)| codes.split(' '))
            .any(|code| rule(code).is_some_and(|found| std::ptr::eq(found, wanted)));
        assert!(wins, "{}", wanted.pattern);
    }
}

/// The rules for the words of Microsoft 365, and the words of each one.
fn word_rules() -> Vec<(&'static ErrorRule, Vec<&'static str>)> {
    let words = |rule: &'static ErrorRule| {
        let list = rule.pattern.strip_prefix(r"^graph:[45]\d\d:(")?;
        // A pattern that ends otherwise keeps its end, and that is no word of the table.
        Some((rule, list.trim_end_matches(")$").split('|').collect()))
    };
    ERROR_RULES.iter().filter_map(words).collect()
}

#[test]
fn f20_a_known_word_counts_with_any_status_and_only_as_a_whole() {
    let rules = word_rules();
    // A rule that begins otherwise is not in the list, and nothing below would check it.
    assert_eq!(rules.len(), 12);
    for (wanted, words) in rules {
        for word in words {
            let end = format!(":{word}");
            let listed = KNOWN.split_whitespace().any(|code| code.ends_with(&end));
            assert!(listed, "{word} is not in the table");
            for status in [400, 403, 404, 409, 412, 500, 503] {
                let code = format!("graph:{status}:{word}");
                assert_eq!(public(&code), Some(wanted.public_code), "{code}");
            }
            // A throttle and a full mailbox stay what they are.
            assert_eq!(
                public(&format!("graph:429:{word}")),
                Some("GRAPH_THROTTLED")
            );
            assert_eq!(
                public(&format!("graph:507:{word}")),
                Some("GRAPH_MAILBOX_FULL")
            );
            for other in [format!("{word}X"), format!("X{word}"), format!("{word}:x")] {
                assert_eq!(
                    public(&format!("graph:400:{other}")),
                    Some("GRAPH_REQUEST_REFUSED"),
                    "{other}"
                );
                assert_eq!(
                    public(&format!("graph:500:{other}")),
                    Some("GRAPH_TEMPORARY_FAULT"),
                    "{other}"
                );
            }
        }
    }
}

#[test]
fn f20_a_known_word_never_costs_mail() {
    for (wanted, _) in word_rules() {
        let (code, text) = (wanted.public_code, wanted.suggestion.to_lowercase());
        for costs in ["delete ", "remove ", "empty ", "move "] {
            assert!(!text.contains(costs), "{code}: {text}");
        }
        let renames_at_the_source = text.contains("rename") && text.contains("old mailbox");
        assert!(!renames_at_the_source, "{code}: {text}");
    }
    // Another run ends the same way.
    for code in [
        "graph:400:ErrorInvalidIdMalformed",
        "graph:400:ErrorItemSavePropertyError",
        "graph:400:ErrorMimeContentInvalid",
        "graph:400:ErrorInvalidRecipients",
        "graph:400:ErrorVirusDetected",
    ] {
        let rule = rule(code).unwrap();
        assert!(!rule.suggestion.contains("un again"), "{code}");
        assert_eq!(rule.action, RemediationAction::SkipMessage, "{code}");
    }
    // An error of the program: the person can only report it.
    for code in ["graph:400:ErrorInvalidIdMalformed", "imap:command-bad"] {
        assert!(
            rule(code)
                .unwrap()
                .suggestion
                .contains("report the problem"),
            "{code}"
        );
    }
}

/// One text stands for every place that a code can come from.
#[test]
fn the_advice_is_true_wherever_the_code_comes_from() {
    let text = |code: &str| {
        let rule = rule(code).unwrap();
        format!("{} {}", rule.diagnosis, rule.suggestion)
    };
    // The name of the button.
    for rule in ERROR_RULES {
        assert!(!rule.suggestion.contains("(reconcile)"), "{}", rule.pattern);
    }
    // A run that has ended has no check before it any more.
    let plan = text("engine:folder-plan-failed");
    assert!(plan.contains("Start a new migration."), "{plan}");
    // Also between two runs.
    let gone = text("engine:source-gone");
    assert!(!gone.contains("during the run"), "{gone}");
    // A scan waits a much shorter time than a run.
    let away = text("engine:unreachable");
    assert!(!away.contains("day"), "{away}");
    // A row that ends with it is Failed: the folder still shows the message.
    for code in [
        "imap:message-gone",
        "graph:404:ErrorItemNotFound",
        "gmail:404:notFound",
    ] {
        let text = text(code);
        let help = "If the same message fails again, copy it by hand.";
        assert!(text.ends_with(help), "{text}");
    }
    // Whoever deletes this folder before the next test gets the same refusal again.
    let left = text("imap:test-folder-left");
    assert!(
        left.contains("Test again") && left.contains("after the migration"),
        "{left}"
    );
    // The same help wherever a folder is refused.
    let help = "Create this folder by hand in the new mailbox, then run again.";
    for code in ["imap:folder-not-created", "graph:400:ErrorFolderSave"] {
        assert!(text(code).contains(help), "{code}");
    }
    // Nobody can make a folder by hand whose name the server refuses.
    let refused = text("imap:folder-not-created");
    let other = "rename it in the old mailbox, or leave it out in a new migration";
    assert!(refused.contains(other), "{refused}");
    // A folder has no message that somebody could copy.
    let refused = text("imap:command-no");
    assert!(refused.contains("the mail of this folder"), "{refused}");
    // A part of the limit is that of this program, which nobody can raise.
    let large = text("imap:too-big");
    assert!(!large.contains("raise"), "{large}");
    // The consent opens every mailbox, also to an app that is limited to some.
    for code in ["graph:write-check-failed", "graph:403"] {
        let text = text(code);
        for part in [
            "click Grant admin consent",
            "do not click it",
            "Application Mail.ReadWrite for",
        ] {
            assert!(text.contains(part), "{code}: {text}");
        }
    }
    let blocked = rule("imap:host-blocked").unwrap().diagnosis;
    assert!(blocked.contains("address or port"), "{blocked}");
}

#[test]
fn f3_every_rule_says_what_happened_and_what_to_do() {
    assert!(!ERROR_RULES.is_empty());
    for rule in ERROR_RULES {
        let code = rule.public_code;
        for text in [rule.diagnosis, rule.suggestion] {
            assert!(text.ends_with('.'), "{code}: {text}");
            for sentence in text.split(". ") {
                assert!(sentence.split_whitespace().count() <= 25, "{code}: {text}");
            }
            for raw in ["@", "imap:", "graph:", "gmail:", "engine:", "smtp:"] {
                assert!(!text.contains(raw), "{code}: {text}");
            }
        }
        let help = rule.help.unwrap_or_default();
        assert!(help.starts_with("/docs/") && help.ends_with('/'), "{code}");
    }
}

/// The same code for a vault that is away and for a setting that was changed.
#[test]
fn a_missing_key_names_the_settings_and_the_vault() {
    let rule = rule("engine:key-service").unwrap();
    for text in [
        "master key",
        "secrets.mode",
        "secrets.previous_keys",
        "Azure Key Vault",
        "log",
    ] {
        assert!(rule.suggestion.contains(text), "{text}");
    }
    assert_eq!(rule.help, Some("/docs/security/credentials/"));
    // A damaged password does not come back with a key.
    let damaged = self::rule("engine:secret-unreadable").unwrap();
    assert!(!damaged.suggestion.contains("key"));
}

/// The message has arrived, so no reader may take its note for a problem or for work.
#[test]
fn mail_new_16_a_note_asks_for_nothing() {
    for code in ["gmail:date-from-header", "gmail:label-replaced"] {
        let rule = rule(code).unwrap();
        let kind = (rule.action, rule.severity);
        assert_eq!(kind, (RemediationAction::None, Severity::Info), "{code}");
        assert!(
            rule.diagnosis.starts_with("This mail has arrived, but"),
            "{code}"
        );
        assert!(rule.suggestion.starts_with("Nothing to do. "), "{code}");
    }
}

#[test]
fn o16_published_imap_and_gmail_codes_reach_a_rule() {
    // (the word the server sends, our code, the public code). 04.2 and 09.1 make the first step.
    for (published, code, expected) in [
        (
            "AUTHENTICATIONFAILED",
            "imap:auth-failed",
            "IMAP_AUTH_FAILED",
        ),
        (
            "AUTHORIZATIONFAILED",
            "imap:auth-failed",
            "IMAP_AUTH_FAILED",
        ),
        ("EXPIRED", "imap:auth-failed", "IMAP_AUTH_FAILED"),
        ("PRIVACYREQUIRED", "imap:auth-failed", "IMAP_AUTH_FAILED"),
        ("UNAVAILABLE", "imap:unavailable", "IMAP_UNAVAILABLE"),
        ("INUSE", "imap:throttled", "IMAP_THROTTLED"),
        // Not in the IANA list, but WorkMail may send it.
        ("THROTTLED", "imap:throttled", "IMAP_THROTTLED"),
        ("LIMIT", "imap:limit", "IMAP_LIMIT_REACHED"),
        ("OVERQUOTA", "imap:over-quota", "IMAP_MAILBOX_FULL"),
        ("TOOBIG", "imap:too-big", "IMAP_MESSAGE_TOO_LARGE"),
        (
            "TRYCREATE",
            "imap:folder-not-found",
            "IMAP_FOLDER_NOT_FOUND",
        ),
        (
            "NONEXISTENT",
            "imap:folder-not-found",
            "IMAP_FOLDER_NOT_FOUND",
        ),
        ("NOPERM", "imap:command-no", "IMAP_COMMAND_REFUSED"),
        ("CANNOT", "imap:command-no", "IMAP_COMMAND_REFUSED"),
        ("CLIENTBUG", "imap:command-no", "IMAP_COMMAND_REFUSED"),
        ("SERVERBUG", "imap:command-no", "IMAP_COMMAND_REFUSED"),
        ("CORRUPTION", "imap:command-no", "IMAP_COMMAND_REFUSED"),
        ("CONTACTADMIN", "imap:command-no", "IMAP_COMMAND_REFUSED"),
        ("ALREADYEXISTS", "imap:command-no", "IMAP_COMMAND_REFUSED"),
        ("EXPUNGEISSUED", "imap:command-no", "IMAP_COMMAND_REFUSED"),
        (
            "400 badRequest",
            "gmail:400:badRequest",
            "GMAIL_REQUEST_REFUSED",
        ),
        (
            "401 authError",
            "gmail:401:authError",
            "GMAIL_ACCESS_DENIED",
        ),
        (
            "403 dailyLimitExceeded",
            "gmail:403:dailyLimitExceeded",
            "GMAIL_DAILY_LIMIT",
        ),
        (
            "403 userRateLimitExceeded",
            "gmail:403:userRateLimitExceeded",
            "GMAIL_THROTTLED",
        ),
        (
            "403 rateLimitExceeded",
            "gmail:403:rateLimitExceeded",
            "GMAIL_THROTTLED",
        ),
        (
            "403 domainPolicy",
            "gmail:403:domainPolicy",
            "GMAIL_SWITCHED_OFF",
        ),
        (
            "429 userRateLimitExceeded",
            "gmail:429:userRateLimitExceeded",
            "GMAIL_THROTTLED",
        ),
        (
            "500 backendError",
            "gmail:500:backendError",
            "GMAIL_TEMPORARY_FAULT",
        ),
    ] {
        assert_eq!(public(code), Some(expected), "{published}");
    }
}

#[test]
fn core_new_17_the_public_code_comes_from_the_rule() {
    assert_eq!(public("imap:auth-failed"), Some("IMAP_AUTH_FAILED"));
    assert_eq!(public("IMAP:AUTH-FAILED"), Some("IMAP_AUTH_FAILED"));
}

#[test]
fn mail_new_7_common_failures_have_their_own_codes() {
    for (code, expected) in [
        ("imap:connection-lost", "IMAP_UNAVAILABLE"),
        ("imap:folder-not-found", "IMAP_FOLDER_NOT_FOUND"),
        ("imap:host-blocked", "IMAP_HOST_BLOCKED"),
        ("imap:config", "IMAP_SETTINGS_INVALID"),
        (
            "gmail:token:unauthorized_client",
            "GMAIL_ACCESS_NOT_GRANTED",
        ),
        ("gmail:500:backendError", "GMAIL_TEMPORARY_FAULT"),
    ] {
        assert_eq!(public(code), Some(expected), "{code}");
    }
    // A passing fault is tried again, it does not fail for good.
    for code in ["imap:connection-lost", "gmail:500:backendError"] {
        let action = rule(code).map(|rule| rule.action);
        assert_eq!(action, Some(RemediationAction::RetryWithBackoff), "{code}");
    }
    // Here another run ends the same way: a person has to look.
    for code in [
        "engine:attachment-unreadable",
        "engine:attachments-differ",
        "engine:same-message-id",
    ] {
        let action = rule(code).map(|rule| rule.action);
        assert_eq!(action, Some(RemediationAction::SkipMessage), "{code}");
    }
}

/// The run goes on by itself then, so nobody has to start one. What a person has to do stays.
#[test]
fn the_advice_for_a_mailbox_that_waits_orders_no_run() {
    for rule in ERROR_RULES {
        let text = while_waiting(rule.suggestion);
        let low = text.to_lowercase();
        for order in [
            "run again",
            "run it again",
            "run the migration",
            "check and repair",
        ] {
            assert!(!low.contains(order), "{}: {text}", rule.public_code);
        }
        let is_whole = text.is_empty() || (text.ends_with('.') && !text.starts_with("It "));
        assert!(is_whole, "{}: {text}", rule.public_code);
        if ["run ", "check and repair"]
            .iter()
            .all(|order| !rule.suggestion.to_lowercase().contains(order))
        {
            assert_eq!(text, rule.suggestion);
        }
    }
    let advice = |code| while_waiting(rule(code).unwrap().suggestion);
    assert_eq!(
        advice("graph:507"),
        "Free space or assign a larger plan. Mail that has arrived is not copied twice."
    );
    assert_eq!(
        advice("engine:worker-gave-up"),
        "If it happens again, look at the log of the program."
    );
    assert_eq!(
        advice("engine:unreachable"),
        "Check the network and the server."
    );
    assert_eq!(advice("engine:missing-at-destination"), "");
    assert_eq!(
        advice("engine:key-service"),
        rule("engine:key-service").unwrap().suggestion
    );
    // The page says when the next try is, and a test of a connection has none.
    for code in ["imap:connect-failed", "graph:503", "gmail:500"] {
        assert!(
            !rule(code).unwrap().suggestion.contains("tries again"),
            "{code}"
        );
    }
}

#[test]
fn code_vectors() {
    let code = ErrorCode::new("graph:413:too big é");
    assert_eq!(code.as_str(), "graph:413:too_big__");
    assert_eq!(code.to_string(), "graph:413:too_big__");
    assert_eq!(ErrorCode::new("a.b-c_d").as_str(), "a.b-c_d");
    assert_eq!(ErrorCode::new(&"é".repeat(200)).as_str(), "_".repeat(96));
}

#[test]
fn a_code_can_name_the_mailbox_that_it_is_of() {
    let code = ErrorCode::new("imap:auth-failed");
    assert_eq!((code.side(), whose(&code)), ((code.as_str(), None), ""));
    for (side, stored, words) in [
        (Side::From, "imap:auth-failed:old-mailbox", "Old mailbox: "),
        (Side::To, "imap:auth-failed:new-mailbox", "New mailbox: "),
    ] {
        let of = code.of(side);
        assert_eq!(of.as_str(), stored);
        assert_eq!(of.side(), (code.as_str(), Some(side)));
        assert_eq!(whose(&of), words);
        assert_eq!(explain(&of).unwrap().public_code, "IMAP_AUTH_FAILED");
        // The longest one loses its last letters, not the word.
        let long = ErrorCode::new(&"x".repeat(96)).of(side);
        assert_eq!((long.as_str().len(), long.side().1), (96, Some(side)));
    }
}
