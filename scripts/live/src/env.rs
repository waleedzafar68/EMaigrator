/// The variable's value, or the end of the program with exit code 2 and its name.
pub fn need(name: &str) -> String {
    match std::env::var(name) {
        Ok(v) if !v.is_empty() => v,
        _ => {
            eprintln!("missing variable: {name}");
            std::process::exit(2);
        }
    }
}

/// Server and library error texts can repeat an address or an id: print them only through this.
pub fn hide(text: &str) -> String {
    let mut vars: Vec<_> = std::env::vars().filter(|(k, v)| k.starts_with("LIVE_") && !v.is_empty()).collect();
    vars.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
    let mut out = text.to_owned();
    for (name, value) in vars {
        // ASCII lower case keeps every byte position, so a hit in the copy is a hit in the text.
        let value = value.to_ascii_lowercase();
        let (put, mut from) = (format!("<{name}>"), 0);
        // The search goes on behind the placeholder: a value can be part of its own variable's name.
        while let Some(at) = out[from..].to_ascii_lowercase().find(&value) {
            out.replace_range(from + at..from + at + value.len(), &put);
            from += at + put.len();
        }
    }
    mask_addresses(&mask_ids(&out))
}

/// Anything shaped like a UUID.
fn mask_ids(text: &str) -> String {
    let is_id = |w: &[u8]| {
        w.iter().enumerate().all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { *b == b'-' } else { b.is_ascii_hexdigit() })
    };
    let (mut out, mut rest) = (String::new(), text);
    while let Some(c) = rest.chars().next() {
        let (put, used) = match rest.as_bytes().get(..36) {
            Some(w) if is_id(w) => ("<id>".to_owned(), 36),
            _ => (c.to_string(), c.len_utf8()),
        };
        out += &put;
        rest = &rest[used..];
    }
    out
}

/// Anything shaped like `local@domain`.
fn mask_addresses(text: &str) -> String {
    let part = |c: char| c.is_alphanumeric() || "@._%+-#$!&'*=?^`{|}~".contains(c);
    text.split_inclusive(|c| !part(c))
        .map(|piece| {
            let core = piece.trim_matches(|c: char| !c.is_alphanumeric());
            if core.contains('@') { piece.replacen(core, "<address>", 1) } else { piece.to_owned() }
        })
        .collect()
}
