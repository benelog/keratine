use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A trace's id: 16 bytes, never all zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceId(pub [u8; 16]);

/// A span's id: 8 bytes, never all zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpanId(pub [u8; 8]);

const HEX: &[u8] = b"0123456789abcdef";

fn to_hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(HEX[(byte >> 4) as usize] as char);
        text.push(HEX[(byte & 15) as usize] as char);
    }
    text
}

fn hex_digit(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    }
}

/// Lowercase hex, as W3C trace context writes it, into `out`; `None` if `text` is anything else.
fn from_hex(text: &str, out: &mut [u8]) -> Option<()> {
    let bytes = text.as_bytes();
    if bytes.len() != out.len() * 2 {
        return None;
    }
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = (hex_digit(bytes[2 * i])? << 4) | hex_digit(bytes[2 * i + 1])?;
    }
    Some(())
}

impl TraceId {
    pub fn to_hex(&self) -> String {
        to_hex(&self.0)
    }

    /// 32 lowercase hex digits that are not all zero.
    pub fn from_hex(text: &str) -> Option<TraceId> {
        let mut bytes = [0u8; 16];
        from_hex(text, &mut bytes)?;
        if bytes == [0u8; 16] { None } else { Some(TraceId(bytes)) }
    }
}

impl SpanId {
    pub fn to_hex(&self) -> String {
        to_hex(&self.0)
    }

    /// 16 lowercase hex digits that are not all zero.
    pub fn from_hex(text: &str) -> Option<SpanId> {
        let mut bytes = [0u8; 8];
        from_hex(text, &mut bytes)?;
        if bytes == [0u8; 8] { None } else { Some(SpanId(bytes)) }
    }
}

/// Where a span sits: its trace, its own id, and whether the trace is sampled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpanContext {
    pub trace_id: TraceId,
    pub span_id: SpanId,
    pub sampled: bool,
}

impl SpanContext {
    /// A `traceparent` header's value, as W3C Trace Context defines it: `00-<trace id>-<span id>-<flags>`.
    /// Any version is read as version 00 is, except `ff`, which is invalid; anything malformed is `None`, and the
    /// caller then starts a trace of its own.
    pub fn from_traceparent(header: &str) -> Option<SpanContext> {
        let header = header.trim();
        let mut parts = header.split('-');
        let version = parts.next()?;
        let trace = parts.next()?;
        let span = parts.next()?;
        let flags = parts.next()?;
        let mut version_byte = [0u8; 1];
        from_hex(version, &mut version_byte)?;
        if version_byte[0] == 0xff || (version_byte[0] == 0 && parts.next().is_some()) {
            return None;
        }
        let mut flag_byte = [0u8; 1];
        from_hex(flags, &mut flag_byte)?;
        Some(SpanContext { trace_id: TraceId::from_hex(trace)?, span_id: SpanId::from_hex(span)?, sampled: flag_byte[0] & 1 == 1 })
    }

    /// The `traceparent` header that hands this span on as the parent.
    pub fn to_traceparent(&self) -> String {
        format!("00-{}-{}-{}", self.trace_id.to_hex(), self.span_id.to_hex(), if self.sampled { "01" } else { "00" })
    }
}

/// Makes ids: random enough that two never meet in practice, not secret.
///
/// It is SplitMix64 over a counter, seeded from `/dev/urandom` and the clock, so making an id costs no system call
/// and no lock. Trace ids name traces; they guard nothing, so they need no cryptographic generator.
pub struct IdSource {
    state: AtomicU64,
}

const GOLDEN: u64 = 0x9e37_79b9_7f4a_7c15;

fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

impl IdSource {
    /// A source seeded from `/dev/urandom`, or from the clock alone if that can't be read.
    pub fn new() -> IdSource {
        let mut seed = [0u8; 8];
        let from_device = match File::open("/dev/urandom") {
            Ok(mut device) => device.read_exact(&mut seed).is_ok(),
            Err(_) => false,
        };
        let random = if from_device { u64::from_le_bytes(seed) } else { 0 };
        IdSource::seeded(random ^ now_nanos())
    }

    /// A source that makes the same ids each time, for tests.
    pub fn seeded(seed: u64) -> IdSource {
        IdSource { state: AtomicU64::new(seed) }
    }

    fn next(&self) -> u64 {
        mix(self.state.fetch_add(GOLDEN, Ordering::Relaxed).wrapping_add(GOLDEN))
    }

    pub fn trace_id(&self) -> TraceId {
        loop {
            let mut bytes = [0u8; 16];
            bytes[..8].copy_from_slice(&self.next().to_be_bytes());
            bytes[8..].copy_from_slice(&self.next().to_be_bytes());
            if bytes != [0u8; 16] {
                return TraceId(bytes);
            }
        }
    }

    pub fn span_id(&self) -> SpanId {
        loop {
            let id = self.next();
            if id != 0 {
                return SpanId(id.to_be_bytes());
            }
        }
    }
}

impl Default for IdSource {
    fn default() -> IdSource {
        IdSource::new()
    }
}

/// The wall clock, in nanoseconds since 1970, as OTLP stamps spans; 0 if the clock is before 1970.
pub fn now_nanos() -> u64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(since) => since.as_nanos().min(u64::MAX as u128) as u64,
        Err(_) => 0,
    }
}
