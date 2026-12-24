use base64::{Engine, prelude::BASE64_STANDARD};
use live::ews::*;

#[test]
fn envelope_has_impersonation_and_escapes() {
    let x = envelope("a&b@example.test", &get_item_mime("AA=\"<"));
    assert!(x.contains("<t:SmtpAddress>a&amp;b@example.test</t:SmtpAddress>"));
    assert!(x.contains("Id=\"AA=&quot;&lt;\""));
}

#[test]
fn mime_content_round_trip_and_errors() {
    let raw = b"Subject: x\r\n\r\nbody \xff 8bit\r\n";
    let ok = format!(r#"<s:Envelope xmlns:s="s"><s:Body><m:GetItemResponse xmlns:m="m" xmlns:t="t"><m:ResponseMessages><m:GetItemResponseMessage ResponseClass="Success"><m:ResponseCode>NoError</m:ResponseCode><m:Items><t:Message><t:MimeContent CharacterSet="UTF-8">{}</t:MimeContent></t:Message></m:Items></m:GetItemResponseMessage></m:ResponseMessages></m:GetItemResponse></s:Body></s:Envelope>"#, BASE64_STANDARD.encode(raw));
    assert_eq!(read_mime(ok.as_bytes()).unwrap(), raw);
    let bad = "<a><ResponseCode>ErrorItemNotFound</ResponseCode></a>";
    assert_eq!(read_mime(bad.as_bytes()).unwrap_err().to_string(), "EWS answered ErrorItemNotFound");
    assert!(read_mime(b"<a><ResponseCode>NoError</ResponseCode></a>").is_err(), "no MimeContent is an error");
}
