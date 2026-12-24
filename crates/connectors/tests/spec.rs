use emaigrator_connectors::{BaseUrls, ConnectionSpec};
use emaigrator_core::ProviderId;

#[test]
fn a_connection_keeps_its_json_shape() {
    for (json, provider, account) in [
        (
            r#"{"kind":"workMail","region":"eu-west-1","account":"a@example.com"}"#,
            ProviderId::Imap,
            Some("a@example.com"),
        ),
        (
            r#"{"kind":"imap","host":"mail.example.com","port":993,"tls":"implicit","account":null}"#,
            ProviderId::Imap,
            None,
        ),
        (
            r#"{"kind":"graph","tenant_id":"t","client_id":"c","account":null}"#,
            ProviderId::Graph,
            None,
        ),
        (
            r#"{"kind":"gmail","account":null}"#,
            ProviderId::Gmail,
            None,
        ),
    ] {
        let spec: ConnectionSpec = serde_json::from_str(json).unwrap();
        assert_eq!(serde_json::to_string(&spec).unwrap(), json);
        assert_eq!(spec.provider(), provider, "{json}");
        assert_eq!(
            spec.default_account().map(emaigrator_core::Account::as_str),
            account,
            "{json}"
        );
    }
}

#[test]
fn base_urls_have_no_path_and_no_slash_at_the_end() {
    let urls = BaseUrls::default();
    assert_eq!(urls.graph, "https://graph.microsoft.com");
    assert_eq!(urls.graph_login, "https://login.microsoftonline.com");
    assert_eq!(urls.google, "https://gmail.googleapis.com");
    assert_eq!(urls.google_token, "https://oauth2.googleapis.com/token");
}
