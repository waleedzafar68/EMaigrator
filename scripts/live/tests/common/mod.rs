use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};

pub enum Step {
    /// Read one command line, check it contains the text, answer with bytes ({tag} is replaced).
    Cmd(&'static str, Vec<u8>),
    /// Read this many literal bytes plus CRLF, answer with bytes.
    Literal(usize, Vec<u8>),
}

pub fn scripted(greeting: &'static str, steps: Vec<Step>) -> (DuplexStream, tokio::task::JoinHandle<Vec<Vec<u8>>>) {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let h = tokio::spawn(async move {
        let mut io = BufReader::new(server);
        io.write_all(greeting.as_bytes()).await.unwrap();
        let (mut tag, mut seen) = (String::new(), vec![]);
        for s in steps {
            let reply = match s {
                Step::Cmd(want, reply) => {
                    let mut line = String::new();
                    io.read_line(&mut line).await.unwrap();
                    assert!(line.contains(want), "expected {want:?} in {line:?}");
                    tag = line.split(' ').next().unwrap().to_string();
                    seen.push(line.into_bytes());
                    reply
                }
                Step::Literal(n, reply) => {
                    let mut b = vec![0; n + 2];
                    io.read_exact(&mut b).await.unwrap();
                    b.truncate(n);
                    seen.push(b);
                    reply
                }
            };
            let mut out = Vec::new();
            let mut rest = &reply[..];
            while let Some(i) = rest.windows(5).position(|w| w == b"{tag}") {
                out.extend_from_slice(&rest[..i]);
                out.extend_from_slice(tag.as_bytes());
                rest = &rest[i + 5..];
            }
            out.extend_from_slice(rest);
            if io.write_all(&out).await.is_err() { break; }
        }
        seen
    });
    (client, h)
}
