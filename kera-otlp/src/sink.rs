use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use kera_tls::{TlsConfig, TrustAnchors};

use crate::headers::Headers;

/// Where an exporter's batches go. `HttpSink` is the real one; a test keeps the bodies instead.
pub trait Sink: Send {
    /// Delivers one export request in OTLP's JSON form, of spans, metrics or log records, or says why it couldn't.
    fn send(&mut self, body: &str) -> Result<(), String>;

    /// Where the batches go, for the message that says they didn't arrive.
    fn describe(&self) -> String;
}

/// An OTLP/HTTP endpoint, such as `http://localhost:4318`, which collectors listen on by default, or an `https://`
/// one, which is reached over TLS 1.3.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// Whether the URL was `https://`.
    pub tls: bool,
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

    /// A base URL's endpoint for another signal: metrics go to `/v1/metrics` under it.
    pub fn base_for(url: &str, signal: &str) -> Result<Endpoint, String> {
        let mut endpoint = Endpoint::parse(url)?;
        let base = endpoint.path.trim_end_matches('/');
        endpoint.path = format!("{}/v1/{}", base, signal);
        Ok(endpoint)
    }

    /// A full URL, as `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` gives it, used as it is.
    pub fn exact(url: &str) -> Result<Endpoint, String> {
        Endpoint::parse(url)
    }

    /// The endpoint of another signal beside this one, if this is the `/v1/traces` of a base URL: `/v1/metrics`
    /// beside `/v1/traces`.
    pub fn sibling(&self, signal: &str) -> Option<Endpoint> {
        let base = self.path.strip_suffix("/v1/traces")?;
        Some(Endpoint { path: format!("{}/v1/{}", base, signal), ..self.clone() })
    }

    fn parse(url: &str) -> Result<Endpoint, String> {
        let url = url.trim();
        let (tls, rest) = if let Some(rest) = url.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = url.strip_prefix("http://") {
            (false, rest)
        } else {
            return Err(format!("an OTLP endpoint is an http:// or https:// URL, not {}", url));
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
            None if tls => 443,
            None => 80,
        };
        if host.is_empty() {
            return Err(format!("no host in {}", url));
        }
        Ok(Endpoint { tls, host: host.to_string(), port, path: path.to_string() })
    }

    /// The URL that batches are posted to.
    pub fn url(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        format!("{}://{}:{}{}", if self.tls { "https" } else { "http" }, host, self.port, self.path)
    }
}

/// Posts each batch to an OTLP/HTTP endpoint, on a connection of its own.
///
/// One connection a batch costs a handshake every half second at most, which a local collector doesn't notice, and
/// it leaves no idle connection for the collector to close under it.
/// Over `https://`, the collector's certificate is checked against the system's bundle (`kera_tls::SYSTEM_BUNDLE`),
/// or the PEM file that `ca_file` names, and against the endpoint's host.
/// `headers` adds headers to every request, such as the `Authorization` of a collector that asks for one.
pub struct HttpSink {
    endpoint: Endpoint,
    headers: Headers,
    timeout: Duration,
    ca_file: Option<String>,
    /// The certificates to trust, read at the first batch and kept once read.
    anchors: Option<Arc<TrustAnchors>>,
}

impl HttpSink {
    pub fn new(endpoint: Endpoint) -> HttpSink {
        HttpSink { endpoint, headers: Headers::new(), timeout: Duration::from_secs(5), ca_file: None, anchors: None }
    }

    /// Headers for every request, in place of those given before.
    pub fn headers(mut self, headers: Headers) -> HttpSink {
        self.headers = headers;
        self
    }

    /// The PEM file of the certificates that an `https://` collector's chain has to lead to, in place of the
    /// system's bundle, as for a private CA.
    pub fn ca_file(mut self, path: &str) -> HttpSink {
        self.ca_file = Some(path.to_string());
        self.anchors = None;
        self
    }

    fn anchors(&mut self) -> Result<Arc<TrustAnchors>, String> {
        if let Some(anchors) = &self.anchors {
            return Ok(anchors.clone());
        }
        let path = match &self.ca_file {
            Some(path) => path.clone(),
            None => kera_tls::SYSTEM_BUNDLE.to_string(),
        };
        let anchors = TrustAnchors::from_pem_file(&path).map_err(|e| format!("cannot read the certificates in {}: {}", path, e))?;
        if anchors.is_empty() {
            return Err(format!("no certificate to trust in {}", path));
        }
        let anchors = Arc::new(anchors);
        self.anchors = Some(anchors.clone());
        Ok(anchors)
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

/// Posts `body` to `endpoint` over `stream`, and reads as far as the status line.
fn exchange<S: Read + Write>(stream: &mut S, endpoint: &Endpoint, headers: &Headers, body: &str) -> Result<(), String> {
    let host = if endpoint.host.contains(':') { format!("[{}]", endpoint.host) } else { endpoint.host.clone() };
    let head = format!(
        "POST {} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n",
        endpoint.path,
        host,
        endpoint.port,
        body.len(),
        headers.lines()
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

impl Sink for HttpSink {
    fn send(&mut self, body: &str) -> Result<(), String> {
        // The certificates are read before connecting, so a missing bundle costs no connection.
        let anchors = if self.endpoint.tls { Some(self.anchors()?) } else { None };
        let mut stream = self.connect()?;
        let _ = stream.set_nodelay(true);
        stream.set_read_timeout(Some(self.timeout)).map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(self.timeout)).map_err(|e| e.to_string())?;
        match anchors {
            None => exchange(&mut stream, &self.endpoint, &self.headers, body),
            Some(anchors) => {
                let config = TlsConfig::new(&self.endpoint.host, anchors);
                let mut tls = kera_tls::connect(stream, &config).map_err(|e| format!("TLS with {} failed: {}", self.endpoint.host, e))?;
                let outcome = exchange(&mut tls, &self.endpoint, &self.headers, body);
                let _ = tls.close();
                outcome
            }
        }
    }

    fn describe(&self) -> String {
        self.endpoint.url()
    }
}
