//! The error codes and the rule each one reaches. The codes are stored, so a line here does not change.

use emaigrator_core::{ERROR_RULES, ErrorCode, ErrorRule, RemediationAction, explain};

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
IMAP_FOLDER_LIST_UNREADABLE: imap:folder-list-unreadable
IMAP_FOLDER_LIST_TOO_BIG: imap:folder-list-too-big
IMAP_FOLDER_RENUMBERED: imap:uidvalidity-changed
IMAP_UNAVAILABLE: imap:unavailable imap:connection-lost imap:connect-failed imap:not-connected imap:timeout imap:protocol-error imap:short-listing
IMAP_COMMAND_REFUSED: imap:command-no imap:command-bad imap:command-ok
GRAPH_THROTTLED: graph:429:throttled graph:509
GRAPH_MAILBOX_FULL: graph:over-quota graph:507
GRAPH_TEMPORARY_FAULT: graph:408 graph:500 graph:502 graph:503:serviceUnavailable graph:504 graph:520:unknown graph:timeout graph:connect-failed graph:connection-lost graph:token:unavailable graph:upload-expired
GRAPH_SIGN_IN_REFUSED: graph:401:InvalidAuthenticationToken graph:token:invalid_client
GRAPH_ACCESS_DENIED: graph:403:ErrorAccessDenied
GRAPH_ATTACHMENT_FAILED: graph:attachment-upload-failed graph:attachment-not-found-in-source
GRAPH_SIGNED_MESSAGE_TOO_LARGE: graph:too_large_signed graph:413:too_large_signed graph:too-large-signed
GRAPH_MESSAGE_TOO_LARGE: graph:413 graph:too-large
GRAPH_NOT_FOUND: graph:404:ErrorItemNotFound
GRAPH_REQUEST_REFUSED: graph:409:ErrorFolderExists graph:400
GRAPH_WRITE_CHECK_FAILED: graph:write-check-failed
GRAPH_SETTINGS_INVALID: graph:config
GRAPH_ADDRESS_REFUSED: graph:host-refused
GMAIL_DAILY_LIMIT: gmail:403:dailyLimitExceeded gmail:403:quotaExceeded
GMAIL_THROTTLED: gmail:429:rateLimitExceeded gmail:429:userRateLimitExceeded gmail:403:rateLimitExceeded gmail:403:userRateLimitExceeded
GMAIL_TEMPORARY_FAULT: gmail:token:unavailable gmail:500:backendError gmail:503 gmail:timeout gmail:connect-failed gmail:connection-lost
GMAIL_ADDRESS_OR_KEY_REFUSED: gmail:token:invalid_grant
GMAIL_ACCESS_NOT_GRANTED: gmail:token:unauthorized_client gmail:token:access_denied gmail:token:invalid_client gmail:token:invalid_scope gmail:token:refused gmail:token:disabled_client gmail:token:deleted_client gmail:token:admin_policy_enforced gmail:token:org_internal
GMAIL_SWITCHED_OFF: gmail:400:failedPrecondition gmail:403:failedPrecondition gmail:403:accessNotConfigured gmail:403:domainPolicy
GMAIL_ACCESS_DENIED: gmail:401:authError gmail:403:insufficientPermissions
GMAIL_NOT_FOUND: gmail:404:notFound gmail:label-not-found
GMAIL_MESSAGE_TOO_LARGE: gmail:413 gmail:too-large
GMAIL_REQUEST_REFUSED: gmail:400:invalidArgument
GMAIL_SETTINGS_INVALID: gmail:config
SOURCE_MESSAGE_GONE: engine:source-gone imap:message-gone
MISSING_AT_DESTINATION: engine:missing-at-destination
SOURCE_CHANGED: engine:source-changed
NOT_CHECKED: engine:not-checked
MAILBOX_GAVE_UP: engine:worker-gave-up
SERVER_UNREACHABLE: engine:unreachable
FOLDER_PLAN_FAILED: engine:folder-plan-failed
SECRET_UNREADABLE: engine:secret-unreadable
KEY_SERVICE_FAILED: engine:key-service
MESSAGE_CRASHED: engine:message-crashed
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
}

#[test]
fn code_vectors() {
    let code = ErrorCode::new("graph:413:too big é");
    assert_eq!(code.as_str(), "graph:413:too_big__");
    assert_eq!(code.to_string(), "graph:413:too_big__");
    assert_eq!(ErrorCode::new("a.b-c_d").as_str(), "a.b-c_d");
    assert_eq!(ErrorCode::new(&"é".repeat(200)).as_str(), "_".repeat(96));
}
