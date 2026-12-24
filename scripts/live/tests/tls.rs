use io_imap::client::ImapClientAsync;
use live::{imap::Imap, tls};
use std::sync::Arc;
use tokio::{io::AsyncWriteExt, net::TcpListener};
use tokio_rustls::{TlsAcceptor, rustls::{ClientConfig, RootCertStore, ServerConfig, crypto::aws_lc_rs, pki_types::PrivateKeyDer}};

#[tokio::test]
async fn greeting_over_tls_and_bad_certificate_refused() {
    let k = rcgen::generate_simple_self_signed(["imap.example.test".into()]).unwrap();
    let cert = k.cert.der().clone();
    let p = Arc::new(aws_lc_rs::default_provider());
    let server = ServerConfig::builder_with_provider(p.clone()).with_safe_default_protocol_versions().unwrap().with_no_client_auth()
        .with_single_cert(vec![cert.clone()], PrivateKeyDer::Pkcs8(k.signing_key.serialize_der().into())).unwrap();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        let a = TlsAcceptor::from(Arc::new(server));
        loop {
            let (s, _) = l.accept().await.unwrap();
            if let Ok(mut t) = a.accept(s).await {
                t.write_all(b"* OK [CAPABILITY IMAP4rev1 SASL-IR LITERAL+ AUTH=PLAIN] ready\r\n").await.unwrap();
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
    });
    let mut roots = RootCertStore::empty();
    roots.add(cert).unwrap();
    let good = ClientConfig::builder_with_provider(p).with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
    let mut c = Imap::new(tls::connect("imap.example.test", addr, Arc::new(good)).await.unwrap(), 1 << 20);
    println!("greeting over TLS: {:?}", c.greeting().await.unwrap());
    let e = tls::connect("imap.example.test", addr, Arc::new(tls::system_config().unwrap())).await.unwrap_err();
    println!("system trust store refuses it: {e}");
}
