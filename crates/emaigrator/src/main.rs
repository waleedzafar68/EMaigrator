use std::process::exit;

use emaigrator::cli;
use emaigrator_connectors::BaseUrls;
// Only for its feature `release_max_level_info`: at debug level a library prints names that a server chose.
#[cfg(test)]
use emaigrator_testkit as _;
use log as _;

#[tokio::main]
async fn main() {
    let stop = cli::stop_on_signal(cli::LAST_WAIT);
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let args = std::env::args_os().collect();
    let code = cli::run(args, BaseUrls::default(), &mut out, &mut err, stop).await;
    // Not a return: a question on the terminal that nobody answered would keep the process.
    exit(code.into());
}
