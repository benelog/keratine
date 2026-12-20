//! A stand-in for the `base64` crate, for the tests of ported crates that decode with it (rustls-webpki's
//! `alg_tests.rs`). It is Keratine's, not a copy: the one call those tests make,
//! `base64::engine::general_purpose::STANDARD.decode(..)`, over `kera_rsa`'s decoder, which skips whitespace.

use std::fmt;

/// Why a text is not base64.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError(String);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// An alphabet and its rules; only the standard one is here.
pub trait Engine {
    fn decode<T: AsRef<[u8]>>(&self, input: T) -> Result<Vec<u8>, DecodeError>;
}

pub mod engine {
    pub mod general_purpose {
        /// Standard base64 (RFC 4648, 4) with padding.
        pub const STANDARD: Standard = Standard;

        #[derive(Clone, Copy, Debug)]
        pub struct Standard;

        impl crate::Engine for Standard {
            fn decode<T: AsRef<[u8]>>(&self, input: T) -> Result<Vec<u8>, crate::DecodeError> {
                let text = match core::str::from_utf8(input.as_ref()) {
                    Ok(text) => text,
                    Err(_) => return Err(crate::DecodeError("base64 is not ASCII".to_string())),
                };
                kera_rsa::decode_base64(text).map_err(|error| crate::DecodeError(error.to_string()))
            }
        }
    }
}
