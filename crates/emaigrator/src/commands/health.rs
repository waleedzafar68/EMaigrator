//! `emaigrator health`: the health check of a container without a shell.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::Duration,
};

use super::Context;
use crate::cli::{Exit, Failure};

const LIMIT: Duration = Duration::from_secs(3);

pub async fn command(context: Context<'_, '_>) -> Result<Exit, Failure> {
    let (settings, _telemetry) = context.settings()?;
    let mut address = settings.listen;
    // The address of every network card is none to connect to.
    address.set_ip(match address.ip() {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED) => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED) => Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    });
    let sick = |text| Failure::new(Exit::Unhealthy, text);
    let client = reqwest::Client::builder().no_proxy().timeout(LIMIT);
    let client = client.build().map_err(|error| sick(error.to_string()))?;
    let asked = async {
        let answer = client
            .get(format!("http://{address}/health"))
            .send()
            .await?;
        Ok::<_, reqwest::Error>((answer.status(), answer.text().await?))
    };
    match asked.await {
        // Any program can answer 200 on this port.
        Ok((status, body)) if status.is_success() && body == r#"{"status":"ok"}"# => {
            Ok(Exit::Success)
        }
        Ok((status, _)) if status.is_success() => {
            Err(sick(format!("Another program answers at {address}.")))
        }
        Ok((status, _)) => Err(sick(format!(
            "The server at {address} is not well: {status}."
        ))),
        Err(_) => Err(sick(format!("No server answers at {address}."))),
    }
}
