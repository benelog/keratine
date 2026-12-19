//! Reading and writing the vectors of TLS's presentation language (RFC 8446, 3).

use crate::error::TlsError;

/// Reads one message's fields; every shortfall is a decode_error.
pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader { bytes, at: 0 }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.at >= self.bytes.len()
    }

    pub(crate) fn take(&mut self, count: usize) -> Result<&'a [u8], TlsError> {
        let remaining = self.bytes.len() - self.at;
        if count > remaining {
            return Err(TlsError::decode("a TLS message ends early"));
        }
        let part = &self.bytes[self.at..self.at + count];
        self.at += count;
        Ok(part)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, TlsError> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u16(&mut self) -> Result<u16, TlsError> {
        let part = self.take(2)?;
        Ok((part[0] as u16) << 8 | part[1] as u16)
    }

    pub(crate) fn u24(&mut self) -> Result<usize, TlsError> {
        let part = self.take(3)?;
        Ok((part[0] as usize) << 16 | (part[1] as usize) << 8 | part[2] as usize)
    }

    pub(crate) fn vec8(&mut self) -> Result<&'a [u8], TlsError> {
        let length = self.u8()? as usize;
        self.take(length)
    }

    pub(crate) fn vec16(&mut self) -> Result<&'a [u8], TlsError> {
        let length = self.u16()? as usize;
        self.take(length)
    }

    pub(crate) fn vec24(&mut self) -> Result<&'a [u8], TlsError> {
        let length = self.u24()?;
        self.take(length)
    }

    pub(crate) fn finish(&self) -> Result<(), TlsError> {
        if !self.is_empty() {
            return Err(TlsError::decode("a TLS message has bytes after its end"));
        }
        Ok(())
    }
}

pub(crate) fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.push((value >> 8) as u8);
    out.push(value as u8);
}

pub(crate) fn put_u24(out: &mut Vec<u8>, value: usize) {
    out.push((value >> 16) as u8);
    out.push((value >> 8) as u8);
    out.push(value as u8);
}

/// Appends `bytes` after a one-byte length; the callers' vectors are short by construction.
pub(crate) fn put_vec8(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(bytes.len() as u8);
    out.extend_from_slice(bytes);
}

pub(crate) fn put_vec16(out: &mut Vec<u8>, bytes: &[u8]) {
    put_u16(out, bytes.len() as u16);
    out.extend_from_slice(bytes);
}

/// A handshake message: its type, a three-byte length, and its body.
pub(crate) fn handshake_message(message_type: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 4);
    out.push(message_type);
    put_u24(&mut out, body.len());
    out.extend_from_slice(body);
    out
}

/// An extension: its type and its data after a two-byte length.
pub(crate) fn put_extension(out: &mut Vec<u8>, extension_type: u16, data: &[u8]) {
    put_u16(out, extension_type);
    put_vec16(out, data);
}
