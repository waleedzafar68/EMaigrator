//! Decides which mail servers the program may connect to. A user names the host, so nothing inside
//! the server's own network may be reached this way.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

use emaigrator_core::{ErrorClass, ErrorCode, ImapSettings, MailError};

/// Whether the address is one that servers on the internet have.
pub fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => match v6.segments() {
            // `::ffff:0:0/96` and `64:ff9b::/96` lead to an IPv4 address.
            [0, 0, 0, 0, 0, 0xffff, ..] | [0x64, 0xff9b, 0, 0, 0, 0, ..] => {
                let [.., a, b, c, d] = v6.octets();
                is_public_v4(Ipv4Addr::new(a, b, c, d))
            }
            // Special blocks inside the public range `2000::/3`.
            [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..] => false,
            [first, ..] => (0x2000..0x4000).contains(&first),
        },
    }
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    !matches!(
        address.octets(),
        [0 | 10 | 127 | 224..=255, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0, 0 | 2, _]
            | [192, 88, 99, _]
            | [192, 168, ..]
            | [198, 18..=19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
            // Azure answers its own virtual machines here.
            | [168, 63, 129, 16]
    )
}

/// The checked addresses of a mail server. Connect to these and never to the name, because a second
/// lookup can give another answer. TLS still needs the name.
pub async fn resolve(
    host: &str,
    port: u16,
    settings: &ImapSettings,
) -> Result<Vec<SocketAddr>, MailError> {
    resolve_with(host, port, settings, async |host: &str, port| {
        Ok(tokio::net::lookup_host((host, port)).await?.collect())
    })
    .await
}

async fn resolve_with(
    host: &str,
    port: u16,
    settings: &ImapSettings,
    lookup: impl AsyncFnOnce(&str, u16) -> io::Result<Vec<SocketAddr>>,
) -> Result<Vec<SocketAddr>, MailError> {
    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    let literal = bare.parse::<IpAddr>().ok();
    let name = host.strip_suffix('.').unwrap_or(host);
    // A name that no server can have. DNS would only say "no answer", and the runner would try again.
    if !is_well_formed(host) {
        return Err(error(ErrorClass::Fatal, "imap:config"));
    }
    let blocked = || error(ErrorClass::Fatal, "imap:host-blocked");
    if ![993, 143].contains(&port) && !settings.allowed_ports.contains(&port) {
        return Err(blocked());
    }
    if let Some(address) = literal {
        return if is_public(address) {
            Ok(vec![SocketAddr::new(address, port)])
        } else {
            Err(blocked())
        };
    }
    // System resolvers read `127.1` and `0x7f000001` as addresses.
    let last = name.rsplit('.').next().unwrap_or(name);
    if last.bytes().all(|b| b.is_ascii_digit()) || last.to_ascii_lowercase().starts_with("0x") {
        return Err(blocked());
    }
    let addresses = lookup(host, port).await.unwrap_or_default();
    if addresses.is_empty() {
        return Err(error(ErrorClass::Unavailable, "imap:connect-failed"));
    }
    let allowed = settings
        .allowed_private_hosts
        .iter()
        .any(|name| name == host);
    if !allowed && !addresses.iter().all(|address| is_public(address.ip())) {
        return Err(blocked());
    }
    Ok(addresses)
}

/// An IP address, or a name that a server can have.
pub fn is_well_formed(host: &str) -> bool {
    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    let name = host.strip_suffix('.').unwrap_or(host);
    bare.parse::<IpAddr>().is_ok()
        || name.len() <= 253 && !name.contains(not_in_a_name) && !name.split('.').any(str::is_empty)
}

fn not_in_a_name(c: char) -> bool {
    // Characters without a width come along when a name is copied from a page.
    let no_width = matches!(
        c,
        '\u{ad}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
    );
    no_width || c.is_whitespace() || c.is_control() || "/@\\?#%:[]".contains(c)
}

fn error(class: ErrorClass, code: &str) -> MailError {
    MailError {
        class,
        code: ErrorCode::new(code),
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, net::Ipv6Addr};

    use super::*;

    const PUBLIC: &str = "93.184.216.34";

    fn settings(hosts: &[&str]) -> ImapSettings {
        ImapSettings {
            allowed_private_hosts: hosts.iter().map(|host| (*host).to_owned()).collect(),
            ..ImapSettings::default()
        }
    }

    /// `resolve` with a DNS that gives these answers, and the number of lookups.
    async fn dns(
        host: &str,
        port: u16,
        settings: &ImapSettings,
        answers: &[&str],
    ) -> (Result<Vec<SocketAddr>, String>, usize) {
        let lookups = Cell::new(0);
        let result = resolve_with(host, port, settings, async |_: &str, port| {
            lookups.set(lookups.get() + 1);
            Ok(answers
                .iter()
                .map(|ip| SocketAddr::new(ip.parse().unwrap(), port))
                .collect())
        })
        .await;
        (
            result.map_err(|e| format!("{:?} {e}", e.class)),
            lookups.get(),
        )
    }

    fn blocked() -> Result<Vec<SocketAddr>, String> {
        Err("Fatal imap:host-blocked".to_owned())
    }

    #[tokio::test]
    async fn g84_private_addresses_are_never_dialled() {
        let none = settings(&[]);
        let public = Ok(vec![SocketAddr::new(PUBLIC.parse().unwrap(), 993)]);

        // Refused before any lookup, so a public answer does not help.
        for host in "
            127.0.0.1 ::1 [::1] 169.254.169.254 fe80::1 2130706433 0x7f.1 127.1
            0xa9fea9fe ::ffff:127.0.0.1 ::ffff:169.254.169.254 0.0.0.0 :: 10.0.0.5
            172.16.0.1 192.168.1.10 100.64.0.1 fd00:ec2::254 2002:a9fe:a9fe::1
            64:ff9b:1::a9fe:a9fe 64:ff9b::a00:5 ::7f00:1 ::ffff:0:a9fe:a9fe 4000::1
            0X7F000001 127.0.0.0x1 0177.0.0.1 127.0.0.1. 0x7f.1.
        "
        .split_whitespace()
        {
            assert_eq!(
                dns(host, 993, &none, &[PUBLIC]).await,
                (blocked(), 0),
                "{host}"
            );
        }

        // A name: every answer must be public.
        let name = "imap.example.com";
        let longest = "a.".repeat(127);
        for name in [name, "imap.example.com.", &longest] {
            assert_eq!(
                dns(name, 993, &none, &[PUBLIC]).await,
                (public.clone(), 1),
                "{name}"
            );
        }
        for answers in [
            &["127.0.0.1"][..],
            &["169.254.169.254"],
            &[PUBLIC, "10.0.0.5"],
            &["10.0.0.5", PUBLIC],
            &[PUBLIC, "::1"],
        ] {
            assert_eq!(
                dns(name, 993, &none, answers).await,
                (blocked(), 1),
                "{answers:?}"
            );
        }
        assert_eq!(
            dns(name, 993, &none, &[]).await.0,
            Err("Unavailable imap:connect-failed".to_owned())
        );
        let no_dns = async |_: &str, _| Err(io::Error::other("no DNS"));
        let error = resolve_with(name, 993, &none, no_dns).await.unwrap_err();
        assert_eq!(error.class, ErrorClass::Unavailable);
        assert_eq!(error.code.as_str(), "imap:connect-failed");

        // The second answer of the DNS is never asked for.
        let lookups = Cell::new(0);
        let changing = async |_: &str, port| {
            lookups.set(lookups.get() + 1);
            let ip = if lookups.get() == 1 {
                PUBLIC
            } else {
                "10.0.0.5"
            };
            Ok(vec![SocketAddr::new(ip.parse().unwrap(), port)])
        };
        let addresses = resolve_with(name, 993, &none, changing).await.unwrap();
        assert_eq!(addresses, [SocketAddr::new(PUBLIC.parse().unwrap(), 993)]);
        assert_eq!(lookups.get(), 1);

        // Public literals.
        for (host, address) in [
            (PUBLIC, "93.184.216.34:993"),
            ("2606:4700:4700::1111", "[2606:4700:4700::1111]:993"),
            ("[2606:4700:4700::1111]", "[2606:4700:4700::1111]:993"),
        ] {
            let expected = Ok(vec![address.parse().unwrap()]);
            assert_eq!(dns(host, 993, &none, &[]).await, (expected, 0), "{host}");
        }
    }

    #[tokio::test]
    async fn g84_a_malformed_host_is_never_looked_up() {
        let none = settings(&[]);
        for host in [
            "imap.zoho.com/evil",
            "user@imap.zoho.com",
            "imap.zoho.com ",
            "",
            " ",
            "a\\b",
            "a\tb",
            "a\rb",
            "a\nb",
            "a?b",
            "a#b",
            "[imap.zoho.com]",
            "[]",
            "[",
            "a..b",
            ".a",
            ".",
            "imap.zoho.com..",
            "imap.zoho.com\u{200b}",
            "imap\u{ad}.zoho.com",
            "\u{feff}imap.zoho.com",
            "imap.zoho.com\u{a0}",
            &format!("{}aa", "a.".repeat(126)),
            "imap.zoho.com\0",
            "imap.zoho.com:993",
            "127.0.0.1:993",
            "fe80::1%en0",
            "2606:4700:4700::1111%en0",
        ] {
            assert_eq!(
                dns(host, 993, &none, &[PUBLIC]).await,
                (Err("Fatal imap:config".to_owned()), 0),
                "{host:?}"
            );
        }
    }

    #[tokio::test]
    async fn g84_only_the_operator_can_open_more() {
        let none = settings(&[]);
        let name = "imap.example.com";
        assert_eq!(dns(name, 25, &none, &[PUBLIC]).await, (blocked(), 0));
        assert_eq!(dns(PUBLIC, 25, &none, &[]).await, (blocked(), 0));
        assert!(dns(name, 143, &none, &[PUBLIC]).await.0.is_ok());
        let more = ImapSettings {
            allowed_ports: vec![1143],
            ..settings(&[])
        };
        for (port, allowed) in [(1143, true), (993, true), (143, true), (25, false)] {
            assert_eq!(
                dns(name, port, &more, &[PUBLIC]).await.0.is_ok(),
                allowed,
                "{port}"
            );
        }

        // The list of the operator.
        let localhost = settings(&["localhost"]);
        let inner = Ok(vec!["127.0.0.1:993".parse().unwrap()]);
        assert_eq!(
            dns("localhost", 993, &localhost, &["127.0.0.1"]).await,
            (inner, 1)
        );
        assert_eq!(
            dns("localhost", 25, &localhost, &["127.0.0.1"]).await,
            (blocked(), 0)
        );
        for host in ["localhost", "LOCALHOST.", "localhost.", "LOCALHOST"] {
            let list = if host == "localhost" {
                &none
            } else {
                &localhost
            };
            assert_eq!(
                dns(host, 993, list, &["127.0.0.1"]).await,
                (blocked(), 1),
                "{host}"
            );
        }
        assert_eq!(dns("127.0.0.1", 993, &localhost, &[]).await, (blocked(), 0));
    }

    /// First and last address of each blocked range, and its neighbours when they are public.
    #[test]
    fn every_blocked_range_ends_where_it_should() {
        for range in [
            "0.0.0.0 0.255.255.255 1.0.0.0",
            "9.255.255.255 10.0.0.0 10.255.255.255 11.0.0.0",
            "100.63.255.255 100.64.0.0 100.127.255.255 100.128.0.0",
            "126.255.255.255 127.0.0.0 127.255.255.255 128.0.0.0",
            "169.253.255.255 169.254.0.0 169.254.255.255 169.255.0.0",
            "172.15.255.255 172.16.0.0 172.31.255.255 172.32.0.0",
            "191.255.255.255 192.0.0.0 192.0.0.255 192.0.1.0",
            "192.0.1.255 192.0.2.0 192.0.2.255 192.0.3.0",
            "192.88.98.255 192.88.99.0 192.88.99.255 192.88.100.0",
            "198.51.99.255 198.51.100.0 198.51.100.255 198.51.101.0",
            "203.0.112.255 203.0.113.0 203.0.113.255 203.0.114.0",
            "168.63.129.15 168.63.129.16 168.63.129.16 168.63.129.17",
            "192.167.255.255 192.168.0.0 192.168.255.255 192.169.0.0",
            "198.17.255.255 198.18.0.0 198.19.255.255 198.20.0.0",
            "223.255.255.255 224.0.0.0 255.255.255.255",
            ":: 1fff:ffff:: 2000::",
            "2000:ffff:: 2001:: 2001:1ff:ffff:: 2001:200::",
            "2001:db7:ffff:: 2001:db8:: 2001:db8:ffff:: 2001:db9::",
            "2001:ffff:: 2002:: 2002:ffff:: 2003::",
            "3ffe:ffff:: 3fff:: 3fff:fff:ffff:: 3fff:1000::",
            "3fff:ffff:: 4000:: ffff:ffff::",
        ] {
            let addresses: Vec<IpAddr> = range.split(' ').map(|ip| ip.parse().unwrap()).collect();
            // Two blocked addresses stand together; the others are public.
            let first = usize::from(is_public(addresses[0]));
            for (at, address) in addresses.iter().enumerate() {
                let blocked = at == first || at == first + 1;
                assert_eq!(is_public(*address), !blocked, "{address}");
                if let IpAddr::V4(v4) = address {
                    let [a, b, c, d] = v4.octets().map(u16::from);
                    let (high, low) = (a << 8 | b, c << 8 | d);
                    for prefix in [[0, 0, 0, 0, 0, 0xffff], [0x64, 0xff9b, 0, 0, 0, 0]] {
                        let [p0, p1, p2, p3, p4, p5] = prefix;
                        let v6 = Ipv6Addr::new(p0, p1, p2, p3, p4, p5, high, low);
                        assert_eq!(is_public(v6.into()), !blocked, "{v6}");
                    }
                }
            }
        }
    }
}
