//! Places the seed in the WorkMail test mailbox: `seed --test-mailbox`.
use live::{env::{hide, need}, imap, seed};
use std::time::Duration;

#[tokio::main]
async fn main() {
    if !std::env::args().skip(1).eq(["--test-mailbox"]) {
        eprintln!("usage: seed --test-mailbox\nIt writes to LIVE_WORKMAIL_ACCOUNT. Never point it at a mailbox a person uses.");
        std::process::exit(2);
    }
    let (region, account, password) = (need("LIVE_WORKMAIL_REGION"), need("LIVE_WORKMAIL_ACCOUNT"), need("LIVE_WORKMAIL_PASSWORD"));
    let run = async {
        let mut c = imap::workmail(&region, &account, &password).await?;
        seed::place(&mut c).await
    };
    let stopped = match tokio::time::timeout(Duration::from_secs(300), run).await {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(imap::describe(&*e)),
        Err(_) => Some(format!("no end within 300 s. If the folder {} is there, delete it by hand, then run again", seed::TOP)),
    };
    if let Some(why) = stopped {
        eprintln!("seed stopped: {}", hide(&why));
        std::process::exit(1);
    }
    println!("12 messages placed under {}. By hand now: the contact and the event.", seed::TOP);
}
