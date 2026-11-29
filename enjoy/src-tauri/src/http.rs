//! Backend HTTP, the Rust side of `guardedFetch` (`src/lib/network-policy.ts`): every
//! request URL passes the retired-host check, and redirects are never followed.

use crate::network_policy::{assert_allowed_network_url, note_observed_request};
use reqwest::{Client, Proxy, redirect::Policy};
use std::error::Error;
use std::sync::RwLock;

/// The proxy `system-proxy-refresh` last chose; `None` leaves reqwest on its defaults.
static PROXY: RwLock<Option<String>> = RwLock::new(None);

pub fn set_proxy(url: Option<String>) {
    if let Ok(mut current) = PROXY.write() {
        *current = url;
    }
}

pub fn client() -> Result<Client, String> {
    let mut builder = Client::builder().redirect(Policy::none());
    let proxy = PROXY.read().ok().and_then(|current| current.clone());
    if let Some(url) = proxy {
        builder = builder.proxy(Proxy::all(url).map_err(|error| error.to_string())?);
    }
    builder.build().map_err(|error| error.to_string())
}

/// The URL to request, or the network policy's message.
pub fn guard(url: &str) -> Result<String, String> {
    let parsed = assert_allowed_network_url(url, "reqwest", "request")?;
    note_observed_request("reqwest", parsed.host_str().unwrap_or_default());
    Ok(parsed.to_string())
}

/// `isConnectionRefused`: the socket error is somewhere in the source chain.
pub fn is_connection_refused(error: &reqwest::Error) -> bool {
    let mut source = error.source();
    while let Some(cause) = source {
        if cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::ConnectionRefused)
        {
            return true;
        }
        source = cause.source();
    }
    false
}

/// A loopback HTTP server for the provider tests: replies are served in order, and the
/// last one repeats. It records each request's path, headers and body.
#[cfg(test)]
pub mod test_http {
    use serde_json::Value;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Clone)]
    pub struct Reply {
        pub status: u16,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
    }

    impl Reply {
        pub fn json(status: u16, value: Value) -> Self {
            Self {
                status,
                headers: vec![("content-type".into(), "application/json".into())],
                body: value.to_string().into_bytes(),
            }
        }
        pub fn bytes(status: u16, content_type: &str, body: &[u8]) -> Self {
            Self {
                status,
                headers: vec![("content-type".into(), content_type.into())],
                body: body.to_vec(),
            }
        }
        pub fn with_header(mut self, name: &str, value: &str) -> Self {
            self.headers.push((name.into(), value.into()));
            self
        }
    }

    #[derive(Clone, Debug)]
    pub struct Recorded {
        pub method: String,
        pub path: String,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
    }

    impl Recorded {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }
        #[expect(clippy::unwrap_used, reason = "tests fail loudly")]
        pub fn json(&self) -> Value {
            serde_json::from_slice(&self.body).unwrap()
        }
        /// The `multipart/form-data` body as text, enough to assert field order and values.
        pub fn body_text(&self) -> String {
            String::from_utf8_lossy(&self.body).into_owned()
        }
    }

    pub struct MockServer {
        pub port: u16,
        log: Arc<Mutex<Vec<Recorded>>>,
    }

    impl MockServer {
        #[expect(clippy::unwrap_used, reason = "tests fail loudly")]
        pub async fn start(replies: Vec<Reply>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let log = Arc::new(Mutex::new(Vec::new()));
            let seen = log.clone();
            tokio::spawn(async move {
                let mut served = 0usize;
                while let Ok((mut socket, _)) = listener.accept().await {
                    let Some(request) = read_request(&mut socket).await else {
                        continue;
                    };
                    let reply = replies[served.min(replies.len() - 1)].clone();
                    served += 1;
                    if let Ok(mut log) = seen.lock() {
                        log.push(request);
                    }
                    let mut head = format!(
                        "HTTP/1.1 {} X\r\ncontent-length: {}\r\nconnection: close\r\n",
                        reply.status,
                        reply.body.len()
                    );
                    for (name, value) in &reply.headers {
                        head.push_str(&format!("{name}: {value}\r\n"));
                    }
                    head.push_str("\r\n");
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&reply.body).await;
                    let _ = socket.shutdown().await;
                }
            });
            Self { port, log }
        }

        /// Accepts connections and never answers, for timeout tests.
        #[expect(clippy::unwrap_used, reason = "tests fail loudly")]
        pub async fn start_hanging() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                let mut held = Vec::new();
                while let Ok((socket, _)) = listener.accept().await {
                    held.push(socket);
                }
            });
            Self {
                port,
                log: Arc::default(),
            }
        }

        pub fn base_url(&self, path: &str) -> String {
            format!("http://127.0.0.1:{}{path}", self.port)
        }

        #[expect(clippy::unwrap_used, reason = "tests fail loudly")]
        pub fn requests(&self) -> Vec<Recorded> {
            self.log.lock().unwrap().clone()
        }
    }

    /// A port nothing listens on: bound, then released.
    #[expect(clippy::unwrap_used, reason = "tests fail loudly")]
    pub async fn closed_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<Recorded> {
        let mut data = Vec::new();
        let mut chunk = [0u8; 8192];
        let head_end = loop {
            let read = socket.read(&mut chunk).await.ok()?;
            if read == 0 {
                return None;
            }
            data.extend_from_slice(&chunk[..read]);
            if let Some(index) = data.windows(4).position(|window| window == b"\r\n\r\n") {
                break index + 4;
            }
        };
        let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
        let mut lines = head.lines();
        let mut first = lines.next()?.split_whitespace();
        let (method, path) = (first.next()?.to_string(), first.next()?.to_string());
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
            .collect();
        let length = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.parse::<usize>().ok())
            .unwrap_or(0);
        while data.len() < head_end + length {
            let read = socket.read(&mut chunk).await.ok()?;
            if read == 0 {
                break;
            }
            data.extend_from_slice(&chunk[..read]);
        }
        Some(Recorded {
            method,
            path,
            headers,
            body: data[head_end..].to_vec(),
        })
    }
}
