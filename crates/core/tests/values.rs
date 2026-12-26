//! The vectors of the value types. A key is stored for good: a vector here does not change.

use bytes::Bytes;
use emaigrator_core::{
    Account, AttachmentMeta, Attachments, AuthMethod, Flags, FolderPath, FolderRole,
    IdentityFields, IdentityKey, ItemKind, MessageMeta, MigrationKey, Opened, RawMessage,
    SourceRef, TenantId, bracketed_message_id, has_unseen, in_scope, known_role,
    missing_attachments, standard_folder,
};
use time::{OffsetDateTime, macros::datetime};
use uuid::Uuid;

fn path(segments: &[&str]) -> FolderPath {
    FolderPath(segments.iter().map(ToString::to_string).collect())
}

fn mid(raw: &str) -> Option<String> {
    IdentityKey::from_message_id(raw).map(|key| key.as_str().to_string())
}

const F: IdentityFields<'static> = IdentityFields {
    from: " Alice@Example.COM ",
    to: "bob@example.com",
    subject: " Quarterly Report",
    date: Some(datetime!(2026-01-02 03:04:05.999 UTC)),
    body: "Numbers attached.\r\n",
};

fn h2(fields: &IdentityFields<'_>) -> String {
    IdentityKey::from_fields(fields).as_str().to_string()
}

fn pair(from: &'static str, to: &'static str) -> IdentityFields<'static> {
    IdentityFields {
        from,
        to,
        subject: "",
        date: None,
        body: "",
    }
}

#[test]
fn message_id_vectors() {
    for (raw, id) in [
        ("  <ABC@Host.COM>  ", "abc@host.com"),
        ("<<x@y>>", "<x@y>"),
        ("PlainId@Host", "plainid@host"),
        ("<abc", "<abc"),
        ("x", "x"),
        ("< a@b >", "a@b"),
        ("<", "<"),
        ("\u{a0}<A@B>\u{a0}", "a@b"),
        ("\u{200b}<A@B>", "\u{200b}<a@b>"),
        ("\u{feff}<A@B>", "\u{feff}<a@b>"),
        ("\u{180e}<A@B>", "\u{180e}<a@b>"),
        ("ΣΣ", "σσ"),
        ("AΣ", "aσ"),
        ("\u{130}", "\u{130}"),
        ("\u{131}", "\u{131}"),
        ("\u{212a}", "k"),
        ("\u{1e9e}", "ß"),
        ("\u{10400}", "\u{10428}"),
        ("\u{1c5}", "\u{1c6}"),
        ("<a\0b@x.com>", "ab@x.com"),
    ] {
        assert_eq!(mid(raw), Some(format!("mid:{id}")), "{raw:?}");
    }
    for raw in ["", "   ", "<>", "< >", "\0"] {
        assert_eq!(mid(raw), None, "{raw:?}");
    }
    let longest = format!("{}@example.com", "a".repeat(500));
    assert_eq!(mid(&longest), Some(format!("mid:{longest}")));
    assert!(mid(&format!("a{longest}")).unwrap().starts_with("midh:"));
    assert_eq!(
        mid(&format!("<{}@example.com>", "A".repeat(513))).unwrap(),
        "midh:4e69c15cf79985249e839dd23c7494fd8f1c61bfb9677679a6ea4da1e582abee"
    );
}

#[test]
fn field_vectors() {
    let full = "h2:b6f97df9d2b759ed6f12a95fe8414c74bab584d89831d7ed922aaa57120e9dca";
    assert_eq!(h2(&F), full);
    let to = " Bob@Example.COM ";
    assert_eq!(h2(&IdentityFields { to, ..F }), full);
    let elsewhere = Some(datetime!(2026-01-02 05:04:05.000 +2));
    assert_eq!(
        h2(&IdentityFields {
            date: elsewhere,
            ..F
        }),
        full
    );
    let undated = "h2:b4386d4f1ba8786864b0de9a7b9ea57a5153be09668760e69b472b7c8812845a";
    assert_eq!(h2(&IdentityFields { date: None, ..F }), undated);
    assert_eq!(
        h2(&pair("", "")),
        "h2:2c34ce1df23b838c5abf2a7f6437cca3d3067ed509ff25f11df6b11b582b51eb"
    );
    assert_eq!(
        h2(&pair("a|b", "c")),
        "h2:2bc7b9e5ae2e1da7bc39b09bee1e7003069d780548f479100ed7d8c62394e8c6"
    );
    assert_eq!(
        h2(&pair("a", "b|c")),
        "h2:b779fe994363bc4ea1af39f491aca45b9d482d4a9b7e966f257cf18d78544189"
    );
    // A date that has no UTC form must not panic, and counts as no date.
    let beyond: OffsetDateTime = datetime!(9999-12-31 23:00 -2);
    let date = Some(beyond);
    assert_eq!(h2(&IdentityFields { date, ..F }), undated);
}

#[test]
fn an_unreadable_message_gets_a_key_of_its_reference() {
    let key = IdentityKey::unreadable(&SourceRef("7:42".into()));
    let text = "ref:6fb44d7d504d375b683a4d47a257dfc80e30b730e9ea55238d9001f2886e79c5";
    assert_eq!(key.as_str(), text);
    assert_eq!(IdentityKey::stored(text.into()), key);
}

#[test]
fn only_an_imap_password_opens_one_mailbox() {
    assert!(AuthMethod::ImapBasic.one_secret_per_mailbox());
    for method in [
        AuthMethod::GraphAppOAuth,
        AuthMethod::GmailServiceAccountDwd,
        AuthMethod::WorkMailImpersonation,
    ] {
        assert!(!method.one_secret_per_mailbox(), "{method:?}");
    }
}

#[test]
fn known_role_vectors() {
    use FolderRole::{Archive, Drafts, Inbox, Junk, None, Outbox, Sent, Trash};
    for (name, role) in [
        ("INBOX", Inbox),
        ("Posteingang", Inbox),
        (" sent items ", Sent),
        ("Gesendete Elemente", Sent),
        ("ÉLÉMENTS ENVOYÉS", Sent),
        ("DRAFT", Drafts),
        ("Entwürfe", Drafts),
        ("Papierkorb", Trash),
        ("Verwijderde items", Trash),
        ("SPAM", Junk),
        ("Junk E-mail", Junk),
        ("Junk-E-Mail", Junk),
        ("Archive", Archive),
        ("Outbox", Outbox),
        ("Important", None),
        ("Starred", None),
        ("All Mail", None),
        ("Sent 2024", None),
        ("", None),
    ] {
        assert_eq!(known_role(name), role, "{name:?}");
    }
}

#[test]
fn migration_key_vectors() {
    let identity = IdentityKey::from_message_id("<abc@host.com>").unwrap();
    for (segments, occurrence, hex) in [
        (
            &["INBOX"][..],
            1,
            "97426263130c8394b9426101186a90b7c4022ffecb5823e2b0f247626e522e35",
        ),
        (
            &["INBOX"],
            2,
            "01b2d3ea9b5cc54048b3fe52a30bbc3e5fd8e7ad9512157ae42347d91e7d8d34",
        ),
        (
            &["A/B"],
            1,
            "c497f3381061d5e67ad54188add2cdf5927f02a15fb27459a117ea7afd29654c",
        ),
        (
            &["A", "B"],
            1,
            "4773a8e91b1738fe78d37ba09e617c2d4d9aeb36dc3dccce378bd21e410b91e7",
        ),
        (
            &["Entwürfe", "2024"],
            1,
            "73d14e185383384de8b5c3aedf451841fa85346195dd9c5059f76af19ae3356c",
        ),
    ] {
        let key = MigrationKey::new(&identity, &path(segments), occurrence);
        assert_eq!(key.to_hex(), hex, "{segments:?} {occurrence}");
    }
    // The segments are written as serde_json writes them, so escaping is fixed for every character.
    let odd: String = (0..=0x7f_u8)
        .map(char::from)
        .chain(['é', '\u{2028}'])
        .collect();
    let segments = path(&[&odd, ""]);
    let expected = <sha2::Sha256 as sha2::Digest>::digest(format!(
        "mid:abc@host.com\n{}",
        serde_json::to_string(&segments).unwrap()
    ));
    assert_eq!(MigrationKey::new(&identity, &segments, 1).0, expected[..]);
}

#[test]
fn g21_scope_filter_takes_a_folder_and_all_below_it() {
    let projects = [path(&["Projects"])];
    let sub = [path(&["Projects", "Sub"])];
    let below: [&[&str]; 3] = [&["projects"], &["PROJECTS", "Sub"], &["Projects", "a", "b"]];
    for folder in below.map(path) {
        assert!(in_scope(&folder, &projects, &[]), "{folder}");
        assert!(!in_scope(&folder, &[], &projects), "{folder}");
        assert!(!in_scope(&folder, &projects, &projects), "{folder}");
        assert!(in_scope(&folder, &[], &[]), "{folder}");
    }
    for folder in [path(&["Projects 2"]), path(&["Old", "Projects"])] {
        assert!(!in_scope(&folder, &projects, &[]), "{folder}");
        assert!(in_scope(&folder, &[], &projects), "{folder}");
    }
    assert!(in_scope(&path(&["Projects"]), &projects, &sub));
    assert!(in_scope(&path(&["Projects", "Other"]), &projects, &sub));
    assert!(!in_scope(&path(&["Projects", "sub"]), &projects, &sub));
    assert!(!in_scope(&path(&["Projects", "Sub", "a"]), &projects, &sub));
    assert!(!in_scope(&path(&["Projects"]), &sub, &[]));
    assert!(!in_scope(&path(&["A", "B"]), &[path(&["A/B"])], &[]));
    // An entry without a name is no folder: it neither takes nor leaves out all mail.
    assert!(!in_scope(&path(&["Projects"]), &[path(&[])], &[]));
    assert!(in_scope(&path(&["Projects"]), &[], &[path(&[])]));
}

#[test]
fn g40_same_subject_and_second_but_other_body_or_sender_gives_another_key() {
    let body = IdentityFields {
        body: "Numbers changed.\r\n",
        ..F
    };
    let sender = IdentityFields {
        from: "carol@example.com",
        ..F
    };
    assert_ne!(h2(&body), h2(&F));
    assert_ne!(h2(&sender), h2(&F));
}

#[test]
fn g80_nil_tenant_id_cannot_be_built() {
    assert_eq!(TenantId::new(Uuid::nil()), None);
    let id = Uuid::from_u128(1);
    assert_eq!(TenantId::new(id).map(TenantId::get), Some(id));
}

#[test]
fn g88_debug_never_prints_an_address() {
    let account = Account::parse(" User@Example.com ").unwrap();
    assert_eq!(account.as_str(), "User@Example.com");
    assert_eq!(format!("{account:?}"), "<account>");

    for text in ["", "a", "@b", "a@", "a@b@c", "a b@c", "a@b\n.c"] {
        let error = Account::parse(text).unwrap_err();
        assert_eq!(error.to_string(), "not a mailbox address", "{text:?}");
    }
    assert!(Account::parse(&format!("{}@b", "a".repeat(318))).is_ok());
    assert!(Account::parse(&format!("{}@b", "a".repeat(319))).is_err());
    let read = serde_json::from_str::<Account>(r#""secret@b@c""#).unwrap_err();
    assert!(!read.to_string().contains("secret"), "{read}");

    let raw = RawMessage(Bytes::from_static(b"From: a@b.c"));
    assert_eq!(format!("{raw:?}"), "RawMessage(11 bytes)");
    let opened = Opened {
        raw,
        flags: Flags::default(),
        labels: Vec::new(),
    };
    let meta = MessageMeta {
        at: SourceRef("7:42".into()),
        identity: IdentityKey::stored("mid:x@host".into()),
        message_id: Some("<x@host>".into()),
        received_at: None,
        subject: Some("Numbers for x@host".into()),
        flags: Flags::default(),
        labels: vec!["x@host".into()],
        size: Some(11),
        attachments: Attachments::Known(vec![AttachmentMeta {
            name: Some("x@host.pdf".into()),
            content_type: None,
            size: None,
        }]),
        kind: ItemKind::Mail,
    };
    let shown_meta = format!("{meta:?}");
    assert!(shown_meta.contains("7:42"), "{shown_meta}");
    for shown in [format!("{opened:?}"), format!("{F:?}"), shown_meta] {
        assert!(!shown.contains('@'), "{shown}");
        assert!(!shown.contains("Numbers"), "{shown}");
    }
}

#[test]
fn core_new_8_a_slash_in_a_name_survives_json() {
    let folder = path(&["A/B", "C"]);
    let json = serde_json::to_string(&folder).unwrap();
    assert_eq!(json, r#"["A/B","C"]"#);
    assert_eq!(serde_json::from_str::<FolderPath>(&json).unwrap(), folder);
    assert_eq!((folder.depth(), folder.name()), (2, "C"));
}

#[test]
fn mail_new_3_a_blank_name_survives() {
    let folder = path(&[" ", "A/B"]);
    let json = serde_json::to_string(&folder).unwrap();
    let back: FolderPath = serde_json::from_str(&json).unwrap();
    assert_eq!(back, folder);
    assert_eq!(back.depth(), 2);
    assert_eq!(back.to_string(), " /A/B");
}

#[test]
fn wrk_new_14_one_name_with_a_slash_is_not_two_folders() {
    let one = path(&["A/B"]);
    let two = path(&["A", "B"]);
    let identity = IdentityKey::stored("mid:x".into());
    assert_ne!(one, two);
    assert_ne!(
        MigrationKey::new(&identity, &one, 1),
        MigrationKey::new(&identity, &two, 1)
    );
}

#[test]
fn core_new_16_a_separator_inside_a_field_changes_the_key() {
    assert_ne!(h2(&pair("a|b", "c")), h2(&pair("a", "b|c")));
}

#[test]
fn mail_new_9_a_part_of_an_id_is_not_the_id() {
    assert_ne!(mid("<1@x.com>"), mid("<11@x.com>"));
    assert_eq!(mid("<A@B>"), mid("a@b"));
}

#[test]
fn graph_new_9_an_id_with_and_without_brackets_is_one() {
    assert_eq!(mid("M1@contoso.com"), mid("<M1@contoso.com>"));
    for (raw, bracketed) in [
        ("M1@contoso.com", "<M1@contoso.com>"),
        ("<M1@contoso.com>", "<M1@contoso.com>"),
        ("o'brien@x.com", "<o'brien@x.com>"),
        ("<A\0b@x.com>", "<Ab@x.com>"),
    ] {
        assert_eq!(bracketed_message_id(raw).as_deref(), Some(bracketed));
    }
    assert_eq!(bracketed_message_id("<>"), None);
}

#[test]
fn missing_attachments_vector() {
    let file = |name: &str, content_type: &str| AttachmentMeta {
        name: Some(name.into()),
        content_type: Some(content_type.into()),
        size: None,
    };
    let pdf = file("a.pdf", "application/pdf");
    let png = file("b.png", "image/png");
    let source = [pdf.clone(), png.clone(), pdf.clone()];
    let dest = [file(" A.PDF", "Application/PDF")];
    assert_eq!(missing_attachments(&source, &dest), [png, pdf.clone()]);
    let other_type = [file("a.pdf", "text/plain")];
    assert_eq!(
        missing_attachments(std::slice::from_ref(&pdf), &other_type),
        [pdf]
    );
}

#[test]
fn standard_folder_vectors() {
    use FolderRole::{Archive, Drafts, Inbox, None, Sent, Trash};
    for (segments, expected) in [
        (&["INBOX"][..], (Inbox, 1)),
        (&["Inbox", "Sent"], (Inbox, 1)),
        (&["Sent Items", "2024"], (Sent, 1)),
        (&[" gesendete elemente "], (Sent, 1)),
        (&["Archivio"], (Archive, 1)),
        (&["[Gmail]", "Sent Mail"], (Sent, 2)),
        (&["[gmail]", "Drafts", "Old"], (Drafts, 2)),
        (&["[Google Mail]", "Bin"], (Trash, 2)),
        (&["[Gmail]"], (None, 0)),
        (&["[Gmail]", "Projects"], (None, 0)),
        (&["[Gmail]", "Archive"], (None, 0)),
        (&["[Google Mail]", "Outbox"], (None, 0)),
        (&["Projects", "Sent"], (None, 0)),
        (&[], (None, 0)),
    ] {
        assert_eq!(standard_folder(&path(segments)), expected, "{segments:?}");
    }
}

#[test]
fn a_name_without_a_character_that_nobody_sees() {
    for name in [
        "Plans of Q1",
        "Größe / 100 % ©",
        "Cafe\u{301}",
        "a\u{a0}b\u{3000}c",
        "Планы",
        "計画",
        "계획",
        "แผนงาน",
        "العربية ٢٠٢٤",
        // With a mark for the direction of text: Hebrew, Arabic.
        "תוכניות (Q1)\u{200f}",
        "\u{200e}Q1 תוכניות",
        "\u{61c}٢٠٢٤ العربية",
        // With a zero-width non-joiner: "books", and the same without its end.
        "کتاب\u{200c}ها",
        "کتاب\u{200c}",
        // With a zero-width joiner: Hindi, inside and at the end.
        "क\u{94d}\u{200d}ष",
        "क\u{94d}\u{200d}",
        // Mongolian with a vowel separator and a variation selector.
        "\u{182c}\u{180b}\u{1820}\u{180e}\u{1820}",
        "👩🏽\u{200d}💻 ❤\u{fe0f} 1\u{fe0f}\u{20e3}",
        "🏴\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
        "葛\u{e0100}城",
    ] {
        assert!(!has_unseen(name), "{}", name.escape_unicode());
    }
    for unseen in [
        '\0', '\t', '\n', '\r', '\u{7f}', '\u{85}', '\u{200b}', '\u{2028}', '\u{2029}', '\u{202a}',
        '\u{202e}', '\u{2060}', '\u{2066}', '\u{2069}', '\u{feff}',
    ] {
        for name in [
            format!("Plans{unseen}"),
            format!("{unseen}Plans"),
            format!("Plans{unseen}of Q1"),
        ] {
            assert!(has_unseen(&name), "{}", name.escape_unicode());
        }
    }
    // Nothing in the whole name can be seen.
    for name in [
        "",
        " ",
        "\u{a0}\u{3000}",
        "\u{ad}",
        "\u{200d}",
        "\u{200f} \u{200e}",
        "\u{2800}",
        "\u{3164}",
        "\u{fe0f}",
        "\u{e0067}",
    ] {
        assert!(has_unseen(name), "{}", name.escape_unicode());
    }
}
