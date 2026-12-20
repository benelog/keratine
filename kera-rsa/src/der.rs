use crate::{base64, BigUint, RsaError};

const SEQUENCE: u8 = 0x30;
const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const OBJECT_IDENTIFIER: u8 = 0x06;

/// 1.2.840.113549.1.1.1, rsaEncryption.
const RSA_ENCRYPTION: [u8; 9] = [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];

/// An RSA public key: its modulus and public exponent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKey {
    modulus: BigUint,
    exponent: BigUint,
}

impl PublicKey {
    pub fn new(modulus: BigUint, exponent: BigUint) -> Result<PublicKey, RsaError> {
        if modulus.bits() < 512 {
            return Err(RsaError::new("the RSA modulus is shorter than 512 bits"));
        }
        if exponent.bits() < 2 {
            return Err(RsaError::new("the RSA exponent is below 2"));
        }
        Ok(PublicKey { modulus, exponent })
    }

    pub fn modulus(&self) -> &BigUint {
        &self.modulus
    }

    pub fn exponent(&self) -> &BigUint {
        &self.exponent
    }

    /// The modulus's length in bytes, which is the length of every ciphertext.
    pub fn size(&self) -> usize {
        (self.modulus.bits() + 7) / 8
    }

    /// Reads `-----BEGIN PUBLIC KEY-----` (X.509 SubjectPublicKeyInfo) or `-----BEGIN RSA PUBLIC KEY-----` (PKCS #1).
    pub fn from_pem(pem: &str) -> Result<PublicKey, RsaError> {
        let mut body = String::new();
        let mut inside = false;
        let mut found = false;
        for line in pem.lines() {
            let line = line.trim();
            if line.starts_with("-----BEGIN ") {
                if line != "-----BEGIN PUBLIC KEY-----" && line != "-----BEGIN RSA PUBLIC KEY-----" {
                    return Err(RsaError::new("the PEM block is not a public key"));
                }
                inside = true;
            } else if line.starts_with("-----END ") {
                found = inside;
                break;
            } else if inside {
                body.push_str(line);
            }
        }
        if !found {
            return Err(RsaError::new("no complete PEM public key block"));
        }
        PublicKey::from_der(&base64::decode(&body)?)
    }

    /// Reads a PKCS #1 RSAPublicKey's DER alone, as a SubjectPublicKeyInfo's BIT STRING holds it. Unlike
    /// `from_der`, both INTEGERs have to be positive and minimally encoded.
    pub fn from_pkcs1_der(der: &[u8]) -> Result<PublicKey, RsaError> {
        let mut outer = Reader::new(der);
        let mut fields = Reader::new(outer.expect(SEQUENCE)?);
        outer.finish()?;
        let modulus = positive_integer(fields.expect(INTEGER)?)?;
        let exponent = positive_integer(fields.expect(INTEGER)?)?;
        fields.finish()?;
        PublicKey::new(BigUint::from_be_bytes(modulus), BigUint::from_be_bytes(exponent))
    }

    /// Reads DER: either a SubjectPublicKeyInfo or a bare PKCS #1 RSAPublicKey.
    pub fn from_der(der: &[u8]) -> Result<PublicKey, RsaError> {
        let mut outer = Reader::new(der);
        let mut fields = Reader::new(outer.expect(SEQUENCE)?);
        outer.finish()?;
        let (tag, first) = fields.next()?;
        if tag == INTEGER {
            let exponent = fields.expect(INTEGER)?;
            fields.finish()?;
            return PublicKey::new(BigUint::from_be_bytes(first), BigUint::from_be_bytes(exponent));
        }
        if tag != SEQUENCE {
            return Err(RsaError::new("the DER key is neither SubjectPublicKeyInfo nor RSAPublicKey"));
        }
        let mut algorithm = Reader::new(first);
        if algorithm.expect(OBJECT_IDENTIFIER)? != &RSA_ENCRYPTION[..] {
            return Err(RsaError::new("the public key is not an RSA key"));
        }
        let bits = fields.expect(BIT_STRING)?;
        fields.finish()?;
        if bits.is_empty() || bits[0] != 0 {
            return Err(RsaError::new("the public key's bit string is malformed"));
        }
        PublicKey::from_der(&bits[1..])
    }
}

/// An INTEGER's contents, if they are a positive number in the fewest bytes.
fn positive_integer(contents: &[u8]) -> Result<&[u8], RsaError> {
    match contents {
        [] => Err(RsaError::new("an INTEGER is empty")),
        [first, ..] if *first >= 0x80 => Err(RsaError::new("an INTEGER is negative")),
        [0, second, ..] if *second < 0x80 => Err(RsaError::new("an INTEGER has a leading zero")),
        [0] => Err(RsaError::new("an INTEGER is zero")),
        _ => Ok(contents),
    }
}

/// Reads DER's tag-length-value items, one after another.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader { bytes, at: 0 }
    }

    fn byte(&mut self) -> Result<u8, RsaError> {
        if self.at >= self.bytes.len() {
            return Err(RsaError::new("the DER ends early"));
        }
        let byte = self.bytes[self.at];
        self.at += 1;
        Ok(byte)
    }

    fn next(&mut self) -> Result<(u8, &'a [u8]), RsaError> {
        let tag = self.byte()?;
        let first = self.byte()?;
        let length = if first < 0x80 {
            first as usize
        } else {
            let count = (first & 0x7f) as usize;
            if count == 0 || count > 4 {
                return Err(RsaError::new("the DER has an unsupported length"));
            }
            let mut length = 0usize;
            for _ in 0..count {
                length = (length << 8) | self.byte()? as usize;
            }
            length
        };
        if length > self.bytes.len() - self.at {
            return Err(RsaError::new("the DER ends early"));
        }
        let contents = &self.bytes[self.at..self.at + length];
        self.at += length;
        Ok((tag, contents))
    }

    fn expect(&mut self, tag: u8) -> Result<&'a [u8], RsaError> {
        let (found, contents) = self.next()?;
        if found != tag {
            return Err(RsaError::new("the DER has an unexpected tag"));
        }
        Ok(contents)
    }

    fn finish(&self) -> Result<(), RsaError> {
        if self.at != self.bytes.len() {
            return Err(RsaError::new("the DER has trailing bytes"));
        }
        Ok(())
    }
}
