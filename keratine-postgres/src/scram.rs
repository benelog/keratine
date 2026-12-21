//! SCRAM-SHA-256 (RFC 5802 and RFC 7677), the client's side, without channel binding.
//!
//! The password never crosses the network: the client proves that it knows it, and checks that the server knows its
//! salted form too, so a server that only pretends to be the database is caught at the end.

use std::fs::File;
use std::io::Read;

use kera_sha::{hmac_sha256, pbkdf2_hmac_sha256, sha256};
use keratine_db::DbError;

pub(crate) const MECHANISM: &str = "SCRAM-SHA-256";

/// The most PBKDF2 rounds that a server may ask for. PostgreSQL's default is 4096, and a server that asked for
/// billions would hold the connection's thread for hours.
const MAX_ITERATIONS: u32 = 1_000_000;

fn refused(why: &str) -> DbError {
    DbError::connection(&format!("SCRAM-SHA-256 authentication failed: {}", why))
}

/// A nonce of 18 random bytes from the kernel, in base64, which has no comma.
pub(crate) fn random_nonce() -> Result<String, DbError> {
    let mut bytes = [0u8; 18];
    let mut source = File::open("/dev/urandom").map_err(|_| DbError::connection("cannot open /dev/urandom"))?;
    source.read_exact(&mut bytes).map_err(|_| DbError::connection("cannot read /dev/urandom"))?;
    Ok(kera_rsa::encode_base64(&bytes))
}

/// A user name as SCRAM writes it, with `=` and `,` escaped.
fn sasl_name(user: &str) -> String {
    user.replace('=', "=3D").replace(',', "=2C")
}

/// One exchange, from the client's first message to its check of the server's last.
pub(crate) struct Scram {
    password: String,
    client_nonce: String,
    client_first_bare: String,
    /// What the server's last message has to carry, once the client's last is sent.
    server_signature: Option<[u8; 32]>,
}

impl Scram {
    /// An exchange for `user`; PostgreSQL takes the user from the startup message and leaves this one empty.
    pub(crate) fn new(user: &str, password: &str, client_nonce: &str) -> Scram {
        Scram {
            password: String::from(password),
            client_nonce: String::from(client_nonce),
            client_first_bare: format!("n={},r={}", sasl_name(user), client_nonce),
            server_signature: None,
        }
    }

    /// client-first-message: no channel binding (`n,,`), then the user and the nonce.
    pub(crate) fn client_first(&self) -> String {
        format!("n,,{}", self.client_first_bare)
    }

    /// client-final-message, the proof, from server-first-message.
    pub(crate) fn client_final(&mut self, server_first: &[u8]) -> Result<String, DbError> {
        let server_first = std::str::from_utf8(server_first).map_err(|_| refused("the server's message is not UTF-8"))?;
        let mut nonce = None;
        let mut salt = None;
        let mut iterations = None;
        for attribute in server_first.split(',') {
            match attribute.split_once('=') {
                Some(("r", value)) => nonce = Some(value),
                Some(("s", value)) => salt = Some(value),
                Some(("i", value)) => iterations = Some(value),
                Some(("m", _)) => return Err(refused("the server asks for an extension that SCRAM's client doesn't know")),
                _ => {}
            }
        }
        let (nonce, salt, iterations) = match (nonce, salt, iterations) {
            (Some(nonce), Some(salt), Some(iterations)) => (nonce, salt, iterations),
            _ => return Err(refused("the server's first message lacks its nonce, salt or iteration count")),
        };
        if !nonce.starts_with(&self.client_nonce) || nonce.len() == self.client_nonce.len() {
            return Err(refused("the server's nonce doesn't extend the client's"));
        }
        let salt = kera_rsa::decode_base64(salt).map_err(|_| refused("the salt is not base64"))?;
        let iterations: u32 = match iterations.parse() {
            Ok(count) if (1..=MAX_ITERATIONS).contains(&count) => count,
            _ => return Err(refused(&format!("the iteration count is not a number from 1 to {}", MAX_ITERATIONS))),
        };

        let salted = pbkdf2_hmac_sha256(self.password.as_bytes(), &salt, iterations, 32);
        let client_key = hmac_sha256(&salted, b"Client Key");
        let stored_key = sha256(&client_key);
        let without_proof = format!("c=biws,r={}", nonce);
        let auth_message = format!("{},{},{}", self.client_first_bare, server_first, without_proof);
        let client_signature = hmac_sha256(&stored_key, auth_message.as_bytes());
        let mut proof = [0u8; 32];
        for i in 0..32 {
            proof[i] = client_key[i] ^ client_signature[i];
        }
        let server_key = hmac_sha256(&salted, b"Server Key");
        self.server_signature = Some(hmac_sha256(&server_key, auth_message.as_bytes()));
        Ok(format!("{},p={}", without_proof, kera_rsa::encode_base64(&proof)))
    }

    /// Checks server-final-message, which proves that the server knows the salted password.
    pub(crate) fn verify(&self, server_final: &[u8]) -> Result<(), DbError> {
        let expected = match &self.server_signature {
            Some(signature) => signature,
            None => return Err(refused("the server ended the exchange before the client's proof")),
        };
        let server_final = std::str::from_utf8(server_final).map_err(|_| refused("the server's last message is not UTF-8"))?;
        if let Some(error) = server_final.strip_prefix("e=") {
            return Err(refused(error));
        }
        let signature = match server_final.split(',').find_map(|attribute| attribute.strip_prefix("v=")) {
            Some(value) => kera_rsa::decode_base64(value).map_err(|_| refused("the server's signature is not base64"))?,
            None => return Err(refused("the server's last message has no signature")),
        };
        // Compared in full whatever differs, though the signature is no secret once sent.
        let mut difference = (signature.len() != 32) as u8;
        for (i, byte) in expected.iter().enumerate() {
            difference |= byte ^ signature.get(i).copied().unwrap_or(0);
        }
        if difference != 0 {
            return Err(refused("the server's signature is wrong, so it doesn't know the password"));
        }
        Ok(())
    }

    /// Whether the client's proof went out, after which only a verified signature lets the login finish.
    pub(crate) fn has_proved(&self) -> bool {
        self.server_signature.is_some()
    }
}
