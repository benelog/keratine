//! Reading a ClientHello (RFC 8446, 4.1.2), for the server.

use crate::codec::Reader;
use crate::error::*;
use crate::handshake::{
    body_of, ALPN, CLIENT_HELLO, COOKIE, KEY_SHARE, SERVER_NAME, SIGNATURE_ALGORITHMS, SUPPORTED_GROUPS, SUPPORTED_VERSIONS,
};

/// early_data (RFC 8446, 4.2.10).
pub(crate) const EARLY_DATA: u16 = 42;
/// pre_shared_key (RFC 8446, 4.2.11), which has to be the last extension.
const PRE_SHARED_KEY: u16 = 41;
/// padding (RFC 7685), which a second ClientHello may change.
const PADDING: u16 = 21;

/// A ClientHello, read: what the server chooses from, and what a second ClientHello is compared by.
pub(crate) struct ClientHello {
    pub(crate) random: Vec<u8>,
    pub(crate) session_id: Vec<u8>,
    pub(crate) suites: Vec<u16>,
    /// supported_versions, if it came.
    pub(crate) versions: Option<Vec<u16>>,
    /// supported_groups, if it came.
    pub(crate) groups: Option<Vec<u16>>,
    /// key_share's entries, group and key, if it came.
    pub(crate) shares: Option<Vec<(u16, Vec<u8>)>>,
    /// signature_algorithms, if it came.
    pub(crate) schemes: Option<Vec<u16>>,
    /// The host_name of server_name, if one came.
    pub(crate) server_name: Option<String>,
    /// The protocols offered by ALPN, if the extension came.
    pub(crate) alpn: Option<Vec<Vec<u8>>>,
    pub(crate) early_data: bool,
    /// Every extension but those that a second ClientHello may change, in order, as they came.
    pub(crate) fixed_extensions: Vec<(u16, Vec<u8>)>,
}

fn list_of_u16(bytes: &[u8]) -> Result<Vec<u16>, TlsError> {
    if bytes.len() % 2 != 0 {
        return Err(TlsError::decode("a list of two-byte values has an odd length"));
    }
    let mut reader = Reader::new(bytes);
    let mut values = Vec::with_capacity(bytes.len() / 2);
    while !reader.is_empty() {
        values.push(reader.u16()?);
    }
    Ok(values)
}

/// Reads a ClientHello message, with its header. What it checks is the form: a server's choices come after.
pub(crate) fn parse_client_hello(message: &[u8]) -> Result<ClientHello, TlsError> {
    let mut reader = Reader::new(body_of(message, CLIENT_HELLO, "the client's first message is not ClientHello")?);
    // legacy_version is passed over: supported_versions decides (RFC 8446, 4.2.1).
    reader.u16()?;
    let random = reader.take(32)?.to_vec();
    let session_id = reader.vec8()?.to_vec();
    if session_id.len() > 32 {
        return Err(TlsError::decode("a legacy_session_id longer than 32 bytes"));
    }
    let suites = reader.vec16()?;
    if suites.is_empty() {
        return Err(TlsError::decode("a ClientHello with no cipher suite"));
    }
    let suites = list_of_u16(suites)?;
    let compression = reader.vec8()?;
    if compression.len() != 1 || compression[0] != 0 {
        return Err(TlsError::protocol(ILLEGAL_PARAMETER, "a ClientHello whose compression methods are not null alone"));
    }
    let mut hello = ClientHello {
        random,
        session_id,
        suites,
        versions: None,
        groups: None,
        shares: None,
        schemes: None,
        server_name: None,
        alpn: None,
        early_data: false,
        fixed_extensions: Vec::new(),
    };
    if reader.is_empty() {
        // A ClientHello of TLS 1.2 or older may have no extensions, and then has no supported_versions.
        return Ok(hello);
    }
    let mut extensions = Reader::new(reader.vec16()?);
    reader.finish()?;
    let mut seen: Vec<u16> = Vec::new();
    while !extensions.is_empty() {
        let extension_type = extensions.u16()?;
        let data = extensions.vec16()?;
        if seen.contains(&extension_type) {
            return Err(TlsError::protocol(ILLEGAL_PARAMETER, "the client sent an extension twice"));
        }
        if seen.contains(&PRE_SHARED_KEY) {
            return Err(TlsError::protocol(ILLEGAL_PARAMETER, "pre_shared_key is not the last extension"));
        }
        seen.push(extension_type);
        if !matches!(extension_type, KEY_SHARE | EARLY_DATA | COOKIE | PRE_SHARED_KEY | PADDING) {
            hello.fixed_extensions.push((extension_type, data.to_vec()));
        }
        read_extension(&mut hello, extension_type, data)?;
    }
    Ok(hello)
}

fn read_extension(hello: &mut ClientHello, extension_type: u16, data: &[u8]) -> Result<(), TlsError> {
    let mut data = Reader::new(data);
    match extension_type {
        SUPPORTED_VERSIONS => hello.versions = Some(list_of_u16(data.vec8()?)?),
        SUPPORTED_GROUPS => hello.groups = Some(list_of_u16(data.vec16()?)?),
        SIGNATURE_ALGORITHMS => hello.schemes = Some(list_of_u16(data.vec16()?)?),
        KEY_SHARE => {
            let mut entries = Reader::new(data.vec16()?);
            let mut shares: Vec<(u16, Vec<u8>)> = Vec::new();
            while !entries.is_empty() {
                let group = entries.u16()?;
                let key = entries.vec16()?;
                if key.is_empty() {
                    return Err(TlsError::decode("an empty key share"));
                }
                if shares.iter().any(|(other, _)| *other == group) {
                    return Err(TlsError::protocol(ILLEGAL_PARAMETER, "two key shares in one group"));
                }
                shares.push((group, key.to_vec()));
            }
            hello.shares = Some(shares);
        }
        SERVER_NAME => {
            // A list of names, of which host_name, type 0, is the one defined (RFC 6066, 3).
            let mut names = Reader::new(data.vec16()?);
            if names.is_empty() {
                return Err(TlsError::decode("an empty server_name list"));
            }
            while !names.is_empty() {
                let name_type = names.u8()?;
                let name = names.vec16()?;
                if name_type == 0 && hello.server_name.is_none() {
                    if name.is_empty() || !name.iter().all(|&byte| byte.is_ascii_graphic()) {
                        return Err(TlsError::decode("a server_name that is not a host name"));
                    }
                    hello.server_name = Some(String::from_utf8_lossy(name).to_string());
                }
            }
        }
        ALPN => {
            let mut list = Reader::new(data.vec16()?);
            let mut protocols = Vec::new();
            while !list.is_empty() {
                let protocol = list.vec8()?;
                if protocol.is_empty() {
                    return Err(TlsError::decode("an empty ALPN protocol name"));
                }
                protocols.push(protocol.to_vec());
            }
            if protocols.is_empty() {
                return Err(TlsError::decode("an empty ALPN protocol list"));
            }
            hello.alpn = Some(protocols);
        }
        EARLY_DATA => hello.early_data = true,
        // Other extensions, the cookie and pre_shared_key among them, are passed over: this server sends no cookie
        // and resumes no session.
        _ => return Ok(()),
    }
    data.finish()
}
