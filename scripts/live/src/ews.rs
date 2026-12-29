//! The parts of EWS a WorkMail source needs first: envelope with impersonation, GetItem with MIME.
use base64::{Engine, prelude::BASE64_STANDARD};
use quick_xml::{Reader, escape::escape, events::Event};

pub fn envelope(mailbox: &str, body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"><s:Header><t:RequestServerVersion Version="Exchange2010_SP2"/><t:ExchangeImpersonation><t:ConnectingSID><t:SmtpAddress>{}</t:SmtpAddress></t:ConnectingSID></t:ExchangeImpersonation></s:Header><s:Body>{body}</s:Body></s:Envelope>"#,
        escape(mailbox)
    )
}

pub fn get_item_mime(id: &str) -> String {
    format!(
        r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:IncludeMimeContent>true</t:IncludeMimeContent></m:ItemShape><m:ItemIds><t:ItemId Id="{}"/></m:ItemIds></m:GetItem>"#,
        escape(id)
    )
}

/// Response code must be NoError. A missing MimeContent is an error, never an empty message.
pub fn read_mime(xml: &[u8]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut r = Reader::from_reader(xml);
    let (mut buf, mut at, mut code, mut mime) = (Vec::new(), String::new(), None, None::<String>);
    loop {
        match r.read_event_into(&mut buf)? {
            Event::Start(e) => at = e.local_name().as_ref().to_owned(),
            Event::End(_) => at.clear(),
            Event::Text(t) if at == "ResponseCode" => code = Some(t.to_string()),
            Event::Text(t) if at == "MimeContent" => mime.get_or_insert_default().push_str(&t),
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    match (code.as_deref(), mime) {
        (Some("NoError"), Some(m)) => Ok(BASE64_STANDARD.decode(m.split_ascii_whitespace().collect::<String>())?),
        (c, _) => Err(format!("EWS answered {}", c.unwrap_or("without a response code")).into()),
    }
}
