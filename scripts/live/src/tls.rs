use rustls_platform_verifier::BuilderVerifierExt;
use std::{io, sync::Arc};
use tokio::net::TcpStream;
use tokio_rustls::{TlsConnector, client::TlsStream, rustls::{ClientConfig, crypto::aws_lc_rs, pki_types::ServerName}};

/// Trust store of the operating system. The provider is named, so nothing depends on a process-wide default.
pub fn system_config() -> Result<ClientConfig, tokio_rustls::rustls::Error> {
    Ok(ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_platform_verifier()?
        .with_no_client_auth())
}

pub async fn connect(host: &str, addr: std::net::SocketAddr, cfg: Arc<ClientConfig>) -> io::Result<TlsStream<TcpStream>> {
    let name = ServerName::try_from(host.to_owned()).map_err(io::Error::other)?;
    let tcp = TcpStream::connect(addr).await?;
    tcp.set_nodelay(true)?;
    TlsConnector::from(cfg).connect(name, tcp).await
}
