//! How long the parts of a client's handshake took.

use std::time::Duration;

/// How long the parts of a client's handshake took, by the clock as it ran, so that a program can see what a new
/// connection costs it. Each part is the computation alone; `total` takes in the waits for the network too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HandshakeTimes {
    /// Drawing the client's scalars, its key share, and the shared secret with the server's.
    pub key_exchange: Duration,
    /// Reading the server's certificates and checking the chain and the server's name with webpki: building a path
    /// to an anchor and verifying each signature on it.
    pub certificate_chain: Duration,
    /// Verifying CertificateVerify's signature with the leaf's key.
    pub certificate_verify: Duration,
    /// The key schedule: HKDF's secrets, both Finished values, the transcript's hashes for them, and the traffic
    /// keys.
    pub key_schedule: Duration,
    /// From drawing the scalars to sending the client's Finished.
    pub total: Duration,
}
