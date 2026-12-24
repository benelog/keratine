//! What a listener may put under its connections, such as TLS, without keratine-core knowing it: a crate beside it,
//! `keratine-tls`, implements `Secure` over `kera-tls`, so that a program that serves no HTTPS builds and proves no
//! TLS. `notes/decisions/https.md` ("HTTPS: TLS from a crate beside the server (#39)") says why.
//!
//! The layer does no IO. The server reads the socket and hands the layer what came, takes the application's bytes out
//! of it, and sends what the layer gives to send, so a connection that waits in the middle of a handshake is parked
//! like one that waits for its request, and holds no thread.

use std::io::{self, Read, Write};
use std::mem;
use std::net::{Shutdown, TcpStream};
use std::sync::Arc;

use crate::Body;

/// A secure layer for a listener's connections, such as `keratine_tls::Tls`.
pub trait Secure: Send + Sync {
    /// Called once as the server starts, before its ports are open, with the application protocols that it speaks,
    /// in its order, as ALPN names them: `h2`, then `http/1.1`. The layer offers those of them that it is set to, and
    /// the server speaks whichever the handshake chose. An error stops the start.
    fn start(&mut self, protocols: &[&[u8]]) -> io::Result<()>;
    /// The layer of a connection just accepted.
    fn open(&self) -> io::Result<Box<dyn SecureConnection>>;
}

/// One connection's secure layer: fed the bytes that came from the peer, and giving the bytes to send to it.
pub trait SecureConnection: Send {
    /// Takes bytes that came from the peer, in pieces of any size. After an error, what `take_output` gives (an alert)
    /// is sent, the server's side is ended, and what the peer still sends is dropped for a while, without coming here,
    /// before the connection is closed.
    fn received(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Whether the handshake is still going; application data moves only once it isn't.
    fn is_handshaking(&self) -> bool;
    /// Copies application data that has come into `buffer`, and gives how much; 0 if none waits.
    fn read(&mut self, buffer: &mut [u8]) -> usize;
    /// Protects application data into the output.
    fn write(&mut self, data: &[u8]) -> io::Result<()>;
    /// Takes the bytes to send, in order.
    fn take_output(&mut self) -> Vec<u8>;
    /// Puts the end of the connection into the output, as TLS's close_notify, once; nothing after an error.
    fn close(&mut self);
    /// Whether the peer has said that it is done, as TLS's close_notify does; nothing more comes from it.
    fn has_peer_closed(&self) -> bool;
    /// The application protocol that the handshake chose, as ALPN names it, if it chose one.
    fn protocol(&self) -> Option<&[u8]>;
}

/// The most bytes that one call of `SecureConnection::write` is given, so that a large response is protected and sent
/// a piece at a time instead of doubled in memory.
const PIECE: usize = 64 * 1024;

/// A connection's socket, with the secure layer over it if it came to a secure listener.
pub(crate) struct Link {
    /// Shared, so that an HTTP/2 connection's writer can send what it took out of the connection's lock without
    /// holding it (`h2.rs`); a socket can be read and written by two threads at once.
    pub(crate) stream: Arc<TcpStream>,
    secure: Option<Box<dyn SecureConnection>>,
    /// What the layer had to say of its own, such as a handshake's flight or TLS's answer to a KeyUpdate, that the
    /// socket hasn't taken yet: nothing else goes before it, and an HTTP/1.1 connection isn't read until it has gone
    /// (#123). HTTP/2 puts it among the bytes that wait (`h2.rs`), and leaves this empty.
    owed: Vec<u8>,
}

/// A response on its way to the client, which may take it over many turns of the workers (#101).
pub(crate) struct Outgoing {
    /// The application's bytes, and how many of them have gone: to the socket, or into `sealed` under a secure layer.
    data: Body,
    at: usize,
    /// The body whose beginning ended `data`, and how much of it was there. It becomes `data` once those bytes have gone,
    /// and their memory with them.
    rest: Option<(Body, usize)>,
    /// The piece that the secure layer has protected last, and how much of it the socket has taken.
    sealed: Vec<u8>,
    sealed_at: usize,
}

impl Outgoing {
    /// A response's head and its body. The beginning of the body is copied behind the head, up to `PIECE` with it, so that
    /// a small response goes in one write, and one record under a secure layer; the rest of a larger one goes from where it
    /// is (#159).
    pub(crate) fn new(mut head: Vec<u8>, body: Body) -> Outgoing {
        let bytes = body.as_slice();
        let joined = PIECE.saturating_sub(head.len()).min(bytes.len());
        head.extend_from_slice(bytes.get(..joined).unwrap_or_default());
        let rest = if joined < bytes.len() { Some((body, joined)) } else { None };
        Outgoing { data: Body::from(head), at: 0, rest, sealed: Vec::new(), sealed_at: 0 }
    }

    /// The bytes of memory that it takes now, which are none of a body that is the program's own.
    pub(crate) fn held(&self) -> usize {
        let rest = self.rest.as_ref().map_or(0, |(body, _)| body.held());
        self.data.held().saturating_add(rest).saturating_add(self.sealed.len())
    }

    /// The bytes that have yet to go.
    pub(crate) fn left(&self) -> usize {
        let rest = self.rest.as_ref().map_or(0, |(body, from)| body.len().saturating_sub(*from));
        let sealed = self.sealed.len().saturating_sub(self.sealed_at);
        self.data.len().saturating_sub(self.at).saturating_add(rest).saturating_add(sealed)
    }
}

/// What `Link::push` did.
pub(crate) struct Pushed {
    /// The socket has taken the whole response.
    pub(crate) is_done: bool,
    /// How many bytes the socket took this time.
    pub(crate) moved: usize,
}

/// What a read of the socket gave.
pub(crate) enum Arrived {
    /// This many bytes came, which for a secure connection go to `Link::open` before the application sees them.
    Bytes(usize),
    /// Nothing more for now.
    Nothing,
    /// The peer has closed its side.
    Ended,
    /// The connection broke.
    Failed,
}

impl Link {
    pub(crate) fn new(stream: TcpStream, secure: Option<Box<dyn SecureConnection>>) -> Link {
        Link { stream: Arc::new(stream), secure, owed: Vec::new() }
    }

    pub(crate) fn is_secure(&self) -> bool {
        self.secure.is_some()
    }

    pub(crate) fn is_handshaking(&self) -> bool {
        match &self.secure {
            Some(secure) => secure.is_handshaking(),
            None => false,
        }
    }

    /// The protocol that ALPN chose.
    pub(crate) fn protocol(&self) -> Option<&[u8]> {
        match &self.secure {
            Some(secure) => secure.protocol(),
            None => None,
        }
    }

    /// Reads the socket once into `raw`.
    pub(crate) fn read_raw(&mut self, raw: &mut [u8]) -> Arrived {
        loop {
            match (&*self.stream).read(raw) {
                Ok(0) => return Arrived::Ended,
                Ok(count) => return Arrived::Bytes(count),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Arrived::Nothing,
                Err(_) => return Arrived::Failed,
            }
        }
    }

    /// Hands bytes that came from the peer to `take`, through the layer if there is one, which may then have bytes to
    /// send, such as a handshake's flight, for `send_owed`. `false` if the layer failed, with its alert among them.
    pub(crate) fn open<F: FnMut(&[u8])>(&mut self, came: &[u8], mut take: F) -> bool {
        let Some(secure) = self.secure.as_mut() else {
            take(came);
            return true;
        };
        if secure.received(came).is_err() {
            return false;
        }
        let mut plain = [0u8; 16384];
        loop {
            let read = secure.read(&mut plain);
            match plain.get(..read) {
                Some(part) if read > 0 => take(part),
                _ => return true,
            }
        }
    }

    /// Whether bytes of the layer's own wait for the socket.
    pub(crate) fn owes(&self) -> bool {
        !self.owed.is_empty()
    }

    /// Sends what the socket takes now of what the layer has to say of its own, without waiting, and gives whether all
    /// of it has gone.
    pub(crate) fn send_owed(&mut self) -> io::Result<bool> {
        let Some(secure) = self.secure.as_mut() else { return Ok(true) };
        let more = secure.take_output();
        if self.owed.is_empty() {
            self.owed = more;
        } else {
            self.owed.extend_from_slice(&more);
        }
        let mut sent = 0;
        while let Some(rest) = self.owed.get(sent..).filter(|rest| !rest.is_empty()) {
            match write_once(&self.stream, rest)? {
                Some(taken) => sent += taken,
                None => break,
            }
        }
        if sent >= self.owed.len() {
            // With its memory, since most connections never owe anything again.
            self.owed = Vec::new();
            return Ok(true);
        }
        self.owed.drain(..sent);
        Ok(false)
    }

    /// Whether the peer has said that it is done.
    pub(crate) fn has_peer_closed(&self) -> bool {
        match &self.secure {
            Some(secure) => secure.has_peer_closed(),
            None => false,
        }
    }

    /// The bytes that go on the wire for `data`: `data` itself, or what the layer protects of it, after anything that
    /// the layer already had to send.
    pub(crate) fn wire(&mut self, data: Vec<u8>) -> io::Result<Vec<u8>> {
        let Some(secure) = self.secure.as_mut() else { return Ok(data) };
        if !data.is_empty() {
            secure.write(&data)?;
        }
        Ok(secure.take_output())
    }

    /// Sends `bytes` of the application, which the socket has to take at once: it doesn't block, and what doesn't fit is
    /// an error.
    pub(crate) fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        if !self.send_owed()? {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let Some(secure) = self.secure.as_mut() else { return send_raw(&self.stream, bytes) };
        for piece in bytes.chunks(PIECE) {
            secure.write(piece)?;
            let output = secure.take_output();
            send_raw(&self.stream, &output)?;
        }
        Ok(())
    }

    /// Sends what the socket takes of `out` now, without waiting, and stops once it has taken `limit` bytes or a little
    /// more. Under a secure layer a piece is protected once the one before it has gone, so that a large response isn't
    /// doubled in memory, however slowly the client takes it.
    pub(crate) fn push(&mut self, out: &mut Outgoing, limit: usize) -> io::Result<Pushed> {
        let mut moved = 0;
        loop {
            if out.at >= out.data.len() {
                if let Some((body, from)) = out.rest.take() {
                    out.data = body;
                    out.at = from;
                }
            }
            let is_sealed = out.sealed_at < out.sealed.len();
            if !is_sealed && out.at >= out.data.len() {
                return Ok(Pushed { is_done: true, moved });
            }
            if moved >= limit {
                return Ok(Pushed { is_done: false, moved });
            }
            if !is_sealed {
                if let Some(secure) = self.secure.as_mut() {
                    let end = out.at.saturating_add(PIECE).min(out.data.len());
                    if let Some(piece) = out.data.as_slice().get(out.at..end) {
                        secure.write(piece)?;
                    }
                    out.at = end;
                    out.sealed = secure.take_output();
                    out.sealed_at = 0;
                    continue;
                }
            }
            let rest = if is_sealed {
                out.sealed.get(out.sealed_at..)
            } else {
                out.data.as_slice().get(out.at..out.at.saturating_add(limit).min(out.data.len()))
            };
            let Some(taken) = write_once(&self.stream, rest.unwrap_or_default())? else {
                return Ok(Pushed { is_done: false, moved });
            };
            moved += taken;
            if is_sealed {
                out.sealed_at += taken;
            } else {
                out.at += taken;
            }
        }
    }

    /// Puts the layer's end into what waits to be sent, once the handshake is done, and gives what waits.
    pub(crate) fn closing_bytes(&mut self) -> Vec<u8> {
        match self.secure.as_mut() {
            Some(secure) => {
                if !secure.is_handshaking() {
                    secure.close();
                }
                secure.take_output()
            }
            None => Vec::new(),
        }
    }

    /// Closes the connection in the middle of what it was sending, without the layer's end, which would say that it is
    /// whole.
    pub(crate) fn cut(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }

    /// Closes the connection: the layer's end goes first, behind what it still owes, if the socket takes it at once,
    /// then both sides are shut.
    pub(crate) fn close(&mut self) {
        let _ = self.send_end();
        let _ = self.stream.shutdown(Shutdown::Both);
    }

    /// Ends the server's side alone, after the layer's end: what the client still sends can be read, as it comes on the
    /// wire, since the layer is let go. An error if the socket doesn't take the end at once.
    pub(crate) fn finish(&mut self) -> io::Result<()> {
        self.send_end()?;
        self.secure = None;
        self.stream.shutdown(Shutdown::Write)
    }

    fn send_end(&mut self) -> io::Result<()> {
        let mut last = mem::take(&mut self.owed);
        last.extend_from_slice(&self.closing_bytes());
        send_raw(&self.stream, &last)
    }
}

/// Writes once to a socket that doesn't block, and gives how much it took; `None` if it takes nothing now.
fn write_once(stream: &TcpStream, bytes: &[u8]) -> io::Result<Option<usize>> {
    let mut writer = stream;
    loop {
        match writer.write(bytes) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "the client took no bytes")),
            Ok(count) => return Ok(Some(count)),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(error),
        }
    }
}

/// Writes bytes to a socket that doesn't block, which has to take them at once: what doesn't fit is an error.
fn send_raw(stream: &TcpStream, bytes: &[u8]) -> io::Result<()> {
    let mut sent = 0;
    while let Some(rest) = bytes.get(sent..).filter(|rest| !rest.is_empty()) {
        match write_once(stream, rest)? {
            Some(taken) => sent += taken,
            None => return Err(io::ErrorKind::WouldBlock.into()),
        }
    }
    Ok(())
}
