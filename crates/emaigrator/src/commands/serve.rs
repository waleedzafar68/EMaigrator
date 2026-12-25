//! `emaigrator serve`: the web server and the engine in one process.

use std::{io, time::Duration};

use axum::{Extension, Router, extract::ConnectInfo, serve::Listener};
use emaigrator_engine::StoreError;
use emaigrator_server::{AppState, router};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    server::graceful::GracefulShutdown,
    service::TowerToHyperService,
};
use tokio::{net::TcpListener, task::JoinSet, time::timeout};
use tokio_util::sync::CancellationToken;

use super::{Context, migrate, unless};
use crate::cli::{Exit, Failure};

/// For open requests after the stop. An open event stream never ends by itself.
const LAST_REQUESTS: Duration = Duration::from_secs(5);

pub async fn command(context: Context<'_, '_>) -> Result<Exit, Failure> {
    match start(context).await {
        // A signal is the normal end, also during the start.
        Err(failure) if failure.exit == Exit::Cancelled => Ok(Exit::Success),
        ended => ended,
    }
}

async fn start(context: Context<'_, '_>) -> Result<Exit, Failure> {
    let (settings, _telemetry) = context.settings_with(|_| {})?;
    let address = settings.listen;
    let taken = |error| Failure::config(format!("listen: {address} cannot be used: {error}"));
    // Before the database: a second server on this port changes nothing.
    let listener = TcpListener::bind(address).await.map_err(taken)?;
    let address = listener.local_addr().map_err(taken)?;
    let state = context.build(settings).await?;
    let prepared = async { prepare(&state).await.map_err(migrate::refused) };
    unless(&context.stop, prepared).await?;
    context
        .console
        .note(&format!("The server listens on {address}."));
    let ended = serve(state, listener, context.stop).await;
    ended.map_err(|error| Failure::new(Exit::Connection, error.to_string()))?;
    Ok(Exit::Success)
}

/// Migrates under the lock. From 05.2 on it also returns the setup link when no user exists.
pub async fn prepare(state: &AppState) -> Result<Option<String>, StoreError> {
    state.store.migrate().await?;
    Ok(None)
}

/// Runs the web server and the engine until `stop`: at most 5 s more for open requests, and 25 s for the engine.
/// `Err`: the engine has ended by itself, and only a new process helps.
pub async fn serve(
    state: AppState,
    listener: TcpListener,
    stop: CancellationToken,
) -> io::Result<()> {
    // Either end stops the other, and never the caller.
    let stop = stop.child_token();
    let engine = async {
        let ended = state.engine.clone().run(stop.clone()).await;
        stop.cancel();
        ended
    };
    let web = listen(router(state.clone()), listener, &stop);
    let (ended, ()) = tokio::join!(engine, web);
    ended.map_err(|_| io::Error::other("The database was out of reach for too long."))
}

/// Not `axum::serve`: that waits for a request without a limit, and cannot drop a connection.
async fn listen(router: Router, mut listener: TcpListener, stop: &CancellationToken) {
    let mut server = http1::Builder::new();
    // With a timer, a connection that sends no whole request head for 30 s is closed.
    server.timer(TokioTimer::new());
    let (open, mut connections) = (GracefulShutdown::new(), JoinSet::new());
    loop {
        let (stream, peer) = tokio::select! {
            () = stop.cancelled() => break,
            Some(_) = connections.join_next() => continue,
            // Waits and tries again when the process has no file handle left.
            accepted = Listener::accept(&mut listener) => accepted,
        };
        let service = router.clone().layer(Extension(ConnectInfo(peer)));
        let connection =
            server.serve_connection(TokioIo::new(stream), TowerToHyperService::new(service));
        connections.spawn(open.watch(connection));
    }
    drop(listener);
    // Those that are still open end with `connections`.
    let _ = timeout(LAST_REQUESTS, open.shutdown()).await;
}

#[cfg(test)]
mod tests {
    use std::{convert::Infallible, net::SocketAddr};

    use axum::{body::Body, routing::get};
    use futures_util::{StreamExt, stream};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        task::JoinHandle,
        time::Instant,
    };

    use super::*;

    /// `/peer`, and `/events`, which never ends.
    async fn web() -> (SocketAddr, CancellationToken, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let peer = async |ConnectInfo(peer): ConnectInfo<SocketAddr>| peer.to_string();
        let events = async || {
            let first = stream::iter([Ok::<_, Infallible>("first")]);
            Body::from_stream(first.chain(stream::pending()))
        };
        let router = Router::new()
            .route("/peer", get(peer))
            .route("/events", get(events));
        let told = stop.clone();
        let web = tokio::spawn(async move { listen(router, listener, &told).await });
        (address, stop, web)
    }

    async fn send(address: SocketAddr, text: &str) -> TcpStream {
        let mut client = TcpStream::connect(address).await.unwrap();
        client.write_all(text.as_bytes()).await.unwrap();
        client
    }

    #[tokio::test]
    async fn a_handler_learns_the_address_of_the_caller() {
        let (address, _stop, _web) = web().await;
        let mut client = send(address, "GET /peer HTTP/1.0\r\n\r\n").await;
        let mut answer = String::new();
        client.read_to_string(&mut answer).await.unwrap();
        let own = client.local_addr().unwrap().to_string();
        assert!(answer.ends_with(&own), "{answer}");
    }

    /// The clock stands still while something happens, and jumps to the next timer when nothing does.
    #[tokio::test(start_paused = true)]
    async fn a_connection_without_a_whole_request_is_closed() {
        let (address, _stop, _web) = web().await;
        for text in ["", "GET /peer HTTP/1.1\r\nHost: a\r\n"] {
            let mut client = send(address, text).await;
            let since = Instant::now();
            let mut answer = Vec::new();
            client.read_to_end(&mut answer).await.unwrap();
            assert_eq!(answer, b"");
            let took = since.elapsed().as_secs();
            assert!((29..=31).contains(&took), "{took}");
        }
    }

    #[tokio::test]
    async fn an_open_stream_is_dropped_5_s_after_the_stop() {
        let (address, stop, web) = web().await;
        let mut client = send(address, "GET /events HTTP/1.1\r\nHost: a\r\n\r\n").await;
        let mut seen = vec![0; 4096];
        let mut answer = Vec::new();
        while !answer.ends_with(b"first\r\n") {
            let length = client.read(&mut seen).await.unwrap();
            assert_ne!(length, 0);
            answer.extend_from_slice(&seen[..length]);
        }
        let since = Instant::now();
        stop.cancel();
        // The process goes on, as it does while the engine ends.
        web.await.unwrap();
        let left = timeout(Duration::from_secs(1), client.read(&mut seen)).await;
        assert!(!left.unwrap().is_ok_and(|length| length > 0));
        let took = since.elapsed();
        assert!(
            took >= LAST_REQUESTS && took < LAST_REQUESTS * 2,
            "{took:?}"
        );
        assert!(TcpStream::connect(address).await.is_err());
    }
}
