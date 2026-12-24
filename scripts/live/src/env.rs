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
    vars.iter().fold(text.to_owned(), |t, (k, v)| t.replace(v, &format!("<{k}>")))
}
