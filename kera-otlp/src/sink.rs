use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// Where an exporter's batches go. `HttpSink` is the real one; a test keeps the bodies instead.
pub trait Sink: Send {
    /// Delivers one `ExportTraceServiceRequest` in OTLP's JSON form, or says why it couldn't.
    fn send(&mut self, body: &str) -> Result<(), String>;

    /// Where the batches go, for the message that says they didn't arrive.
    fn describe(&self) -> String;
}

/// An OTLP/HTTP endpoint without TLS, such as `http://localhost:4318`, which collectors listen on by default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    /// The path that a batch of traces is posted to, `/v1/traces` under a base URL.
    pub path: String,
}

impl Endpoint {
    /// A base URL as `OTEL_EXPORTER_OTLP_ENDPOINT` gives it: traces go to `/v1/traces` under its path.
    pub fn base(url: &str) -> Result<Endpoint, String> {
        let mut endpoint = Endpoint::parse(url)?;
        let base = endpoint.path.trim_end_matches('/');
        endpoint.path = format!("{}/v1/traces", base);
        Ok(endpoint)
    }

    /// A full URL as `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` gives it, used as it is.
    pub fn traces(url: &str) -> Result<Endpoint, String> {
        Endpoint::parse(url)
    }

    fn parse(url: &str) -> Result<Endpoint, String> {
        let rest = match url.trim().strip_prefix("http://") {
            Some(rest) => rest,
            None => return Err(format!("an OTLP endpoint is an http:// URL, not {}", url)),
        };
        let (authority, path) = match rest.find('/') {
            Some(slash) => (&rest[..slash], &rest[slash..]),
            None => (rest, "/"),
        };
        // An IPv6 address is in brackets, as in http://[::1]:4318.
        let (host, port_text) = match authority.strip_prefix('[') {
            Some(inner) => match inner.split_once(']') {
                Some((host, after)) => (host, after.strip_prefix(':')),
                None => return Err(format!("no closing bracket in {}", url)),
            },
            None => match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            },
        };
        let port: u16 = match port_text {
            Some(text) => text.parse().map_err(|_| format!("not a port in {}: {}", url, text))?,
            None => 80,
        };
        if host.is_empty() {
            return Err(format!("no host in {}", url));
        }
        Ok(Endpoint { host: host.to_string(), port, path: path.to_string() })
    }
}

/// Posts each batch to an OTLP/HTTP endpoint, on a connection of its own.
///
/// One connection a batch costs a handshake every half second at most, which a local collector doesn't notice, and
/// it leaves no idle connection for the collector to close under it.
pub struct HttpSink {
    endpoint: Endpoint,
    timeout: Duration,
}

impl HttpSink {
    pub fn new(endpoint: Endpoint) -> HttpSink {
        HttpSink { endpoint, timeout: Duration::from_secs(5) }
    }

    /// How long a connection, a write or a read may take before the batch is given up.
    pub fn timeout(mut self, timeout: Duration) -> HttpSink {
        self.timeout = timeout;
        self
    }

    fn connect(&self) -> Result<TcpStream, String> {
        let addresses = (self.endpoint.host.as_str(), self.endpoint.port)
            .to_socket_addrs()
            .map_err(|e| format!("cannot resolve {}: {}", self.endpoint.host, e))?;
        let mut last = format!("no address for {}", self.endpoint.host);
        for address in addresses {
            match TcpStream::connect_timeout(&address, self.timeout) {
                Ok(stream) => return Ok(stream),
                Err(error) => last = format!("cannot connect to {}: {}", address, error),
            }
        }
        Err(last)
    }
}

/// The status code of an HTTP/1.x response's first line.
pub(crate) fn status_code(response: &[u8]) -> Option<u16> {
    let line_end = response.iter().position(|b| *b == b'\r' || *b == b'\n').unwrap_or(response.len());
    let line = std::str::from_utf8(&response[..line_end]).ok()?;
    let mut words = line.split(' ');
    let version = words.next()?;
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    let code = words.next()?;
    if code.len() != 3 {
        return None;
    }
    code.parse().ok()
}

impl Sink for HttpSink {
    fn send(&mut self, body: &str) -> Result<(), String> {
        let mut stream = self.connect()?;
        let _ = stream.set_nodelay(true);
        stream.set_read_timeout(Some(self.timeout)).map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(self.timeout)).map_err(|e| e.to_string())?;
        let head = format!(
            "POST {} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.endpoint.path,
            self.endpoint.host,
            self.endpoint.port,
            body.len()
        );
        stream.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
        stream.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
        stream.flush().map_err(|e| e.to_string())?;
        // The status line is all that matters; the rest is read only so far as a short answer goes.
        let mut response = vec![0u8; 512];
        let mut filled = 0;
        while filled < response.len() {
            match stream.read(&mut response[filled..]) {
                Ok(0) => break,
                Ok(count) => {
                    filled += count;
                    if response[..filled].contains(&b'\n') {
                        break;
                    }
                }
                Err(error) => return Err(format!("no answer: {}", error)),
            }
        }
        match status_code(&response[..filled]) {
            Some(code) if (200..300).contains(&code) => Ok(()),
            Some(code) => Err(format!("the collector answered {}", code)),
            None => Err("the collector's answer is not HTTP".to_string()),
        }
    }

    fn describe(&self) -> String {
        format!("http://{}:{}{}", self.endpoint.host, self.endpoint.port, self.endpoint.path)
    }
}
