//! `emaigrator serve`: the web server and the engine in one process.

use std::{
    io,
    net::SocketAddr,
    pin::Pin,
    task::{Context as Task, Poll, ready},
    time::Duration,
};

use axum::{Extension, Router, extract::ConnectInfo, serve::Listener};
use emaigrator_engine::StoreError;
use emaigrator_server::{AppState, router, trusted_proxies};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    server::graceful::GracefulShutdown,
    service::TowerToHyperService,
};
use secrecy::ExposeSecret;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpListener,
    task::JoinSet,
    time::{Sleep, sleep, timeout},
};
use tokio_util::sync::CancellationToken;

use super::{Context, migrate, unless};
use crate::{
    cli::{Exit, Failure},
    watchdog,
};

/// For open requests after the stop. An open event stream never ends by itself.
const LAST_REQUESTS: Duration = Duration::from_secs(5);

/// Open connections. A process has 1024 file handles on many systems, and the engine needs some.
const CONNECTIONS: usize = 512;

/// For a client that takes nothing, although data waits for it. Else it would keep its place for ever.
const STUCK: Duration = Duration::from_secs(60);

/// Without a turn for any task, for so long, the process ends. As long as a lease: then others may take its work.
const HANG: Duration = Duration::from_secs(60);

pub async fn command(context: Context<'_, '_>) -> Result<Exit, Failure> {
    watchdog::start(HANG);
    match Box::pin(start(context)).await {
        // A signal is the normal end, also during the start.
        Err(failure) if failure.exit == Exit::Cancelled => Ok(Exit::Success),
        ended => ended,
    }
}

async fn start(context: Context<'_, '_>) -> Result<Exit, Failure> {
    let (settings, _telemetry) = context.settings_with(|_| {})?;
    trusted_proxies(&settings).map_err(Failure::config)?;
    if settings.allow_insecure_http {
        tracing::warn!(
            "allow_insecure_http is on: without https, others on the way can read passwords and cookies"
        );
    }
    let address = settings.listen;
    let taken = |error| Failure::config(format!("listen: {address} cannot be used: {error}"));
    // Before the database: a second server on this port changes nothing.
    let listener = TcpListener::bind(address).await.map_err(taken)?;
    let address = listener.local_addr().map_err(taken)?;
    let state = context.build(settings).await?;
    // Many tables, or another process that migrates: `health` finds no server until then.
    context
        .console
        .note("The database is being brought up to date. This can take some minutes.");
    let prepared = async { prepare(&state).await.map_err(migrate::refused) };
    let setup_link = unless(&context.stop, prepared).await?;
    let public_url = &state.settings.public_url;
    context.console.note(&format!(
        "The server listens on {address}. Open it at {public_url}"
    ));
    if let Some(link) = setup_link {
        // On standard error and never in a span, so no trace export has it. Whoever collects the output of the
        // container gets it too.
        context.console.note(&format!("Setup link: {link}"));
    }
    let ended = serve(state, listener, context.stop).await;
    ended.map_err(engine_ended)?;
    Ok(Exit::Success)
}

#[expect(clippy::needless_pass_by_value, reason = "for map_err")]
fn engine_ended(error: io::Error) -> Failure {
    Failure::new(Exit::Connection, error.to_string())
}

/// Migrates under the lock. Returns the setup link when no user exists.
pub async fn prepare(state: &AppState) -> Result<Option<String>, StoreError> {
    state.store.migrate().await?;
    state.store.look_for_other_keys(None).await?;
    let code = state.store.setup_code().await?;
    let page = format!("{}/register#setup=", state.settings.public_url);
    Ok(code.map(|code| page + code.expose_secret()))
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
async fn listen<L>(router: Router, mut listener: L, stop: &CancellationToken)
where
    L: Listener<Addr = SocketAddr>,
{
    let mut server = http1::Builder::new();
    // With a timer, a connection that sends no whole request head for 30 s is closed.
    server.timer(TokioTimer::new());
    let (open, mut connections) = (GracefulShutdown::new(), JoinSet::new());
    let mut warned = false;
    loop {
        if connections.len() < CONNECTIONS / 2 {
            warned = false;
        } else if connections.len() == CONNECTIONS && !warned {
            warned = true;
            tracing::warn!(
                "{CONNECTIONS} connections are open. A new one waits until another ends."
            );
        }
        let (stream, peer) = tokio::select! {
            () = stop.cancelled() => break,
            Some(_) = connections.join_next() => continue,
            // Waits and tries again when the process has no file handle left.
            accepted = listener.accept(), if connections.len() < CONNECTIONS => accepted,
        };
        let service = router.clone().layer(Extension(ConnectInfo(peer)));
        let connection = server.serve_connection(
            TokioIo::new(Taken::by(stream)),
            TowerToHyperService::new(service),
        );
        connections.spawn(open.watch(connection));
    }
    drop(listener);
    // Those that are still open end with `connections`.
    let _ = timeout(LAST_REQUESTS, open.shutdown()).await;
}

/// A connection that fails when a write has waited for `STUCK`.
/// shortcut: a client's system makes room in big steps, and between two steps nobody here sees that it reads. So one with
/// less than about 4 KB/s can be cut off too. When that hurts somebody, make `STUCK` longer.
struct Taken<S> {
    stream: S,
    /// While a write waits.
    limit: Option<Pin<Box<Sleep>>>,
}

impl<S> Taken<S> {
    fn by(stream: S) -> Self {
        Self {
            stream,
            limit: None,
        }
    }

    fn in_time<T>(&mut self, cx: &mut Task<'_>, write: Poll<io::Result<T>>) -> Poll<io::Result<T>> {
        if write.is_ready() {
            self.limit = None;
            return write;
        }
        let limit = self.limit.get_or_insert_with(|| Box::pin(sleep(STUCK)));
        ready!(limit.as_mut().poll(cx));
        Poll::Ready(Err(io::ErrorKind::TimedOut.into()))
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Taken<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Task<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buffer)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Taken<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Task<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let write = Pin::new(&mut self.stream).poll_write(cx, bytes);
        self.in_time(cx, write)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Task<'_>,
        parts: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let write = Pin::new(&mut self.stream).poll_write_vectored(cx, parts);
        self.in_time(cx, write)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Task<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Task<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        convert::Infallible,
        sync::{Arc, Mutex},
    };

    use axum::{
        body::Body,
        routing::{get, post},
    };
    use emaigrator_core::TelemetrySettings;
    use emaigrator_server::error::ApiJson;
    use futures_util::{StreamExt, stream};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex},
        net::TcpStream,
        sync::mpsc,
        task::JoinHandle,
        time::{Instant, sleep},
    };

    use super::*;

    /// `/peer`, `/json`, `/events`, which never ends, and `/big`, which always has more.
    fn serve_on<L>(listener: L) -> (CancellationToken, JoinHandle<()>)
    where
        L: Listener<Addr = SocketAddr>,
    {
        let stop = CancellationToken::new();
        let peer = async |ConnectInfo(peer): ConnectInfo<SocketAddr>| peer.to_string();
        let events = async || {
            let first = stream::iter([Ok::<_, Infallible>("first")]);
            Body::from_stream(first.chain(stream::pending()))
        };
        let big = async || {
            let bytes = stream::repeat_with(|| Ok::<_, Infallible>("x".repeat(10_000)));
            Body::from_stream(bytes)
        };
        let router = Router::new()
            .route("/peer", get(peer))
            .route("/json", post(async |_: ApiJson<String>| ()))
            .route("/events", get(events))
            .route("/big", get(big));
        let told = stop.clone();
        let web = tokio::spawn(async move { listen(router, listener, &told).await });
        (stop, web)
    }

    async fn web() -> (SocketAddr, CancellationToken, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, web) = serve_on(listener);
        (address, stop, web)
    }

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);

    impl Log {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    impl io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Connections in memory: no file handles, and nothing on the way that a paused clock does not see.
    struct Memory(mpsc::UnboundedReceiver<DuplexStream>);

    impl Listener for Memory {
        type Io = DuplexStream;
        type Addr = SocketAddr;

        async fn accept(&mut self) -> (DuplexStream, SocketAddr) {
            let stream = self.0.recv().await.unwrap();
            (stream, ([127, 0, 0, 1], 1).into())
        }

        fn local_addr(&self) -> io::Result<SocketAddr> {
            Ok(([127, 0, 0, 1], 1).into())
        }
    }

    async fn answer(client: &mut DuplexStream, request: &str) -> String {
        client.write_all(request.as_bytes()).await.unwrap();
        let mut seen = vec![0; 4096];
        let length = client.read(&mut seen).await.unwrap();
        String::from_utf8(seen[..length].to_vec()).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn at_most_512_connections_are_open() {
        const ASK: &str = "GET /peer HTTP/1.1\r\nHost: a\r\n\r\n";
        let log = Log::default();
        let settings = TelemetrySettings::default();
        let writer = log.clone();
        let lines = crate::telemetry::subscriber(&settings, false, move || writer.clone());
        let _caught = tracing::subscriber::set_default(lines);

        let (sender, waiting) = mpsc::unbounded_channel();
        let (_stop, _web) = serve_on(Memory(waiting));
        let connect = || {
            let (client, server) = duplex(4096);
            sender.send(server).unwrap();
            client
        };
        let mut open: Vec<_> = (0..512).map(|_| connect()).collect();
        assert!(
            answer(&mut open[511], ASK)
                .await
                .starts_with("HTTP/1.1 200")
        );
        // Each one that ends lets one more in, and does not repeat the warning.
        for _ in 0..3 {
            let mut late = connect();
            late.write_all(ASK.as_bytes()).await.unwrap();
            let mut first = [0; 12];
            let early = timeout(Duration::from_secs(5), late.read_exact(&mut first)).await;
            assert!(early.is_err());
            drop(open.remove(0));
            late.read_exact(&mut first).await.unwrap();
            assert_eq!(&first, b"HTTP/1.1 200");
            open.push(late);
        }
        assert_eq!(log.text().matches("512 connections are open").count(), 1);

        // It is well again, and says so when it happens again.
        open.clear();
        sleep(Duration::from_secs(1)).await;
        open.extend((0..512).map(|_| connect()));
        assert!(
            answer(&mut open[511], ASK)
                .await
                .starts_with("HTTP/1.1 200")
        );
        assert_eq!(log.text().matches("512 connections are open").count(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_that_drips_ends_with_its_connection() {
        let (sender, waiting) = mpsc::unbounded_channel();
        let (_stop, _web) = serve_on(Memory(waiting));
        let (mut client, server) = duplex(4096);
        sender.send(server).unwrap();
        let head = "POST /json HTTP/1.1\r\nHost: a\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n";
        client.write_all(head.as_bytes()).await.unwrap();
        let since = Instant::now();
        // Until the server has closed its side.
        while client.write_all(b" ").await.is_ok() {
            sleep(Duration::from_secs(2)).await;
            assert!(since.elapsed() < Duration::from_secs(100));
        }
        let took = since.elapsed().as_secs();
        assert!((30..=32).contains(&took), "{took}");
        let mut text = String::new();
        client.read_to_string(&mut text).await.unwrap();
        assert!(text.starts_with("HTTP/1.1 400 "), "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_takes_nothing_for_60_s_is_cut_off() {
        let (sender, waiting) = mpsc::unbounded_channel();
        let (_stop, _web) = serve_on(Memory(waiting));
        let ask = async |path: &str| {
            let (mut client, server) = duplex(4096);
            sender.send(server).unwrap();
            let head = format!("GET {path} HTTP/1.1\r\nHost: a\r\n\r\n");
            client.write_all(head.as_bytes()).await.unwrap();
            client
        };
        // Takes one byte in 50 s, for 10 minutes, and then nothing any more.
        let mut client = ask("/big").await;
        for _ in 0..12 {
            sleep(Duration::from_secs(50)).await;
            client.read_u8().await.unwrap();
        }
        sleep(Duration::from_secs(59)).await;
        client.write_all(b"x").await.unwrap();
        sleep(Duration::from_secs(2)).await;
        client.write_all(b"x").await.unwrap_err();

        // Nothing waits for this one, so it stays.
        let mut quiet = ask("/events").await;
        let mut seen = vec![0; 4096];
        while !seen.windows(5).any(|part| part == b"first") {
            assert_ne!(quiet.read(&mut seen).await.unwrap(), 0);
        }
        sleep(Duration::from_secs(3600)).await;
        quiet.write_all(b"x").await.unwrap();
    }

    #[test]
    fn the_end_of_the_engine_is_exit_code_3() {
        assert_eq!(engine_ended(io::Error::other("x")).exit, Exit::Connection);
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
        // Nobody new comes in while the last requests end.
        while TcpStream::connect(address).await.is_ok() {
            tokio::task::yield_now().await;
        }
        assert!(!web.is_finished());
        // The process goes on, as it does while the engine ends.
        web.await.unwrap();
        let left = timeout(Duration::from_secs(1), client.read(&mut seen)).await;
        assert!(!left.unwrap().is_ok_and(|length| length > 0));
        let took = since.elapsed();
        assert!(
            took >= LAST_REQUESTS && took < LAST_REQUESTS * 2,
            "{took:?}"
        );
    }
}
