//! Places the seed in the WorkMail test mailbox: `seed --test-mailbox`.
use live::{env::{hide, need}, imap, seed};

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
    if let Err(e) = run.await {
        eprintln!("seed stopped: {}", hide(&e.to_string()));
        std::process::exit(1);
    }
    println!("12 messages placed under {}. By hand now: the contact and the event.", seed::TOP);
}
