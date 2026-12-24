//! A server that follows a script: it reads one command at a time, checks it and answers with the
//! bytes it was given. For what a well-behaved fake never says.

use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream},
    task::JoinHandle,
};

pub enum Step {
    /// Read one command line, check it contains the text, answer with bytes ({tag} is replaced).
    Cmd(&'static str, Vec<u8>),
    /// Say nothing and keep the connection open.
    Hang,
    /// Take that long before the next command is read.
    Wait(std::time::Duration),
}

/// The connection closes after the last step.
pub fn scripted(
    greeting: &'static str,
    steps: Vec<Step>,
) -> (DuplexStream, JoinHandle<Vec<Vec<u8>>>) {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let handle = tokio::spawn(async move {
        let mut io = BufReader::new(server);
        io.write_all(greeting.as_bytes()).await.unwrap();
        let (mut tag, mut seen) = (String::new(), vec![]);
        for step in steps {
            let reply = match step {
                Step::Cmd(want, reply) => {
                    let mut line = String::new();
                    if io.read_line(&mut line).await.unwrap_or(0) == 0 {
                        break;
                    }
                    assert!(line.contains(want), "expected {want:?} in {line:?}");
                    line.split(' ').next().unwrap().clone_into(&mut tag);
                    seen.push(line.into_bytes());
                    reply
                }
                Step::Hang => std::future::pending().await,
                Step::Wait(time) => {
                    tokio::time::sleep(time).await;
                    continue;
                }
            };
            let mut out = Vec::new();
            let mut rest = &reply[..];
            while let Some(at) = rest.windows(5).position(|w| w == b"{tag}") {
                out.extend_from_slice(&rest[..at]);
                out.extend_from_slice(tag.as_bytes());
                rest = &rest[at + 5..];
            }
            out.extend_from_slice(rest);
            if io.write_all(&out).await.is_err() {
                break;
            }
        }
        seen
    });
    (client, handle)
}
