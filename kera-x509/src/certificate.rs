//! A certificate (RFC 5280, 4.1), read from DER into the fields that TLS server authentication needs.

use kera_ecc::{P256PublicKey, P384PublicKey};
use kera_rsa::SignatureHash;

use crate::der::{
    self, explicit, implicit, Der, BIT_STRING, BOOLEAN, INTEGER, NULL, OBJECT_IDENTIFIER, OCTET_STRING, SEQUENCE,
};
use crate::time::parse_time;
use crate::X509Error;

/// The largest certificate that is read, in bytes. Real ones are a few kilobytes; this bounds what a peer can make
/// the parser hold.
pub const MAX_CERTIFICATE_LENGTH: usize = 65536;

// Object identifiers, as the contents of their DER encoding.
const RSA_ENCRYPTION: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const RSASSA_PSS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a];
const SHA256_WITH_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
const SHA384_WITH_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c];
const MGF1: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x08];
const SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const SHA384: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
const EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const PRIME256V1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const SECP384R1: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
const ECDSA_WITH_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const ECDSA_WITH_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];
const BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
const KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
const SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
const EXTENDED_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
const ANY_EXTENDED_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25, 0x00];
const SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];

/// keyUsage's bits (RFC 5280, 4.2.1.3), as `KeyUsage` holds them.
pub const DIGITAL_SIGNATURE: u16 = 1 << 0;
pub const KEY_CERT_SIGN: u16 = 1 << 5;

/// A subject's public key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublicKey {
    Rsa(kera_rsa::PublicKey),
    P256(P256PublicKey),
    P384(P384PublicKey),
    /// A key of another kind or curve, such as P-521 or Ed25519, which this crate can't use. A trust anchor may
    /// have one; a chain through it fails.
    Unsupported,
}

/// How a certificate is signed. Only the algorithms that the Web PKI and TLS 1.3 use with RSA, P-256 and P-384 are
/// known. ECDSA names only the hash; the curve is the key's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignatureAlgorithm {
    RsaPkcs1Sha256,
    RsaPkcs1Sha384,
    /// RSASSA-PSS with MGF1 over the same hash and a salt as long as the hash.
    RsaPssSha256,
    RsaPssSha384,
    EcdsaSha256,
    EcdsaSha384,
    /// Anything else, such as SHA-1, SHA-512, PSS with other parameters, or Ed25519. A signature by it never verifies.
    Unsupported,
}

/// basicConstraints (RFC 5280, 4.2.1.9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BasicConstraints {
    pub is_ca: bool,
    pub path_length: Option<u32>,
}

/// One X.509 certificate.
#[derive(Clone, Debug)]
pub struct Certificate {
    der: Vec<u8>,
    tbs: Vec<u8>,
    version: u8,
    serial: Vec<u8>,
    signature_algorithm: SignatureAlgorithm,
    signature: Vec<u8>,
    issuer: Vec<u8>,
    subject: Vec<u8>,
    not_before: i64,
    not_after: i64,
    public_key: PublicKey,
    basic_constraints: Option<BasicConstraints>,
    key_usage: Option<u16>,
    allows_server_auth: bool,
    dns_names: Vec<String>,
    ip_addresses: Vec<Vec<u8>>,
    has_unknown_critical_extension: bool,
}

fn malformed(what: &'static str) -> X509Error {
    X509Error::Malformed(what)
}

impl Certificate {
    /// Reads a certificate's DER. Every field it knows is checked for form; signatures, dates and names are checked
    /// later, against an issuer, a time and a host.
    pub fn from_der(der: &[u8]) -> Result<Certificate, X509Error> {
        if der.len() > MAX_CERTIFICATE_LENGTH {
            return Err(X509Error::TooLarge);
        }
        let mut outer = Der::new(der);
        let mut certificate = Der::new(outer.read(SEQUENCE)?);
        outer.finish()?;
        let tbs = certificate.item(SEQUENCE)?;
        let outer_algorithm = certificate.item(SEQUENCE)?;
        let signature = bit_string(certificate.read(BIT_STRING)?)?;
        certificate.finish()?;

        let mut fields = Der::new(tbs.contents);
        let version = match fields.optional(explicit(0))? {
            Some(contents) => {
                let mut inner = Der::new(contents);
                let number = der::small_unsigned(inner.read(INTEGER)?)?;
                inner.finish()?;
                if number > 2 {
                    return Err(malformed("the certificate's version is not 1, 2 or 3"));
                }
                number as u8 + 1
            }
            None => 1,
        };
        let serial = fields.read(INTEGER)?.to_vec();
        let inner_algorithm = fields.item(SEQUENCE)?;
        if inner_algorithm.whole != outer_algorithm.whole {
            return Err(malformed("the certificate names two signature algorithms"));
        }
        let signature_algorithm = signature_algorithm(outer_algorithm.contents)?;
        let issuer = fields.item(SEQUENCE)?.whole.to_vec();
        let mut validity = Der::new(fields.read(SEQUENCE)?);
        let not_before = time(&mut validity)?;
        let not_after = time(&mut validity)?;
        validity.finish()?;
        let subject = fields.item(SEQUENCE)?.whole.to_vec();
        let public_key = public_key(fields.read(SEQUENCE)?)?;
        // The unique identifiers of version 2 are skipped.
        fields.optional(implicit(1))?;
        fields.optional(implicit(2))?;
        fields.optional(explicit(1))?;
        fields.optional(explicit(2))?;

        let mut parsed = Certificate {
            der: der.to_vec(),
            tbs: tbs.whole.to_vec(),
            version,
            serial,
            signature_algorithm,
            signature: signature.to_vec(),
            issuer,
            subject,
            not_before,
            not_after,
            public_key,
            basic_constraints: None,
            key_usage: None,
            allows_server_auth: true,
            dns_names: Vec::new(),
            ip_addresses: Vec::new(),
            has_unknown_critical_extension: false,
        };
        if let Some(extensions) = fields.optional(explicit(3))? {
            if version != 3 {
                return Err(malformed("a certificate before version 3 has extensions"));
            }
            let mut wrapper = Der::new(extensions);
            let list = wrapper.read(SEQUENCE)?;
            wrapper.finish()?;
            parsed.read_extensions(list)?;
        }
        fields.finish()?;
        Ok(parsed)
    }

    fn read_extensions(&mut self, list: &[u8]) -> Result<(), X509Error> {
        let mut extensions = Der::new(list);
        let mut seen: Vec<&[u8]> = Vec::new();
        while !extensions.is_empty() {
            let mut extension = Der::new(extensions.read(SEQUENCE)?);
            let id = extension.read(OBJECT_IDENTIFIER)?;
            let is_critical = match extension.optional(BOOLEAN)? {
                Some(contents) => der::boolean(contents)?,
                None => false,
            };
            let value = extension.read(OCTET_STRING)?;
            extension.finish()?;
            if seen.iter().any(|&other| other == id) {
                return Err(malformed("the certificate has an extension twice"));
            }
            seen.push(id);
            if id == BASIC_CONSTRAINTS {
                self.basic_constraints = Some(basic_constraints(value)?);
            } else if id == KEY_USAGE {
                self.key_usage = Some(key_usage(value)?);
            } else if id == SUBJECT_ALT_NAME {
                self.read_alt_names(value)?;
            } else if id == EXTENDED_KEY_USAGE {
                self.allows_server_auth = allows_server_auth(value)?;
            } else if is_critical {
                self.has_unknown_critical_extension = true;
            }
        }
        if seen.is_empty() {
            return Err(malformed("the certificate's extensions are an empty list"));
        }
        Ok(())
    }

    fn read_alt_names(&mut self, value: &[u8]) -> Result<(), X509Error> {
        let mut wrapper = Der::new(value);
        let mut names = Der::new(wrapper.read(SEQUENCE)?);
        wrapper.finish()?;
        if names.is_empty() {
            return Err(malformed("the subjectAltName is empty"));
        }
        while !names.is_empty() {
            let name = names.next()?;
            if name.tag == implicit(2) {
                if !name.contents.iter().all(|&byte| byte > 0x20 && byte < 0x7f) {
                    return Err(malformed("a dNSName is not printable ASCII"));
                }
                let text = String::from_utf8_lossy(name.contents).to_ascii_lowercase();
                self.dns_names.push(text);
            } else if name.tag == implicit(7) {
                if name.contents.len() != 4 && name.contents.len() != 16 {
                    return Err(malformed("an iPAddress is neither 4 nor 16 bytes"));
                }
                self.ip_addresses.push(name.contents.to_vec());
            }
        }
        Ok(())
    }

    /// Reads every `CERTIFICATE` block of a PEM text, in order.
    pub fn all_from_pem(text: &str) -> Result<Vec<Certificate>, X509Error> {
        let mut certificates = Vec::new();
        for block in crate::pem::certificate_blocks(text)? {
            certificates.push(Certificate::from_der(&block)?);
        }
        Ok(certificates)
    }

    /// Reads the one `CERTIFICATE` block of a PEM text.
    pub fn from_pem(text: &str) -> Result<Certificate, X509Error> {
        let mut all = Certificate::all_from_pem(text)?;
        if all.len() != 1 {
            return Err(malformed("the PEM text does not hold exactly one certificate"));
        }
        match all.pop() {
            Some(certificate) => Ok(certificate),
            None => Err(malformed("the PEM text does not hold exactly one certificate")),
        }
    }

    pub fn der(&self) -> &[u8] {
        &self.der
    }

    /// 1, 2 or 3.
    pub fn version(&self) -> u8 {
        self.version
    }

    /// The serial number's INTEGER contents.
    pub fn serial(&self) -> &[u8] {
        &self.serial
    }

    /// The issuer's Name, as its whole DER encoding, which is how issuers and subjects are compared.
    pub fn issuer(&self) -> &[u8] {
        &self.issuer
    }

    pub fn subject(&self) -> &[u8] {
        &self.subject
    }

    /// notBefore and notAfter, as seconds since the Unix epoch.
    pub fn validity(&self) -> (i64, i64) {
        (self.not_before, self.not_after)
    }

    /// Whether `unix_seconds` is within the validity period, both ends included.
    pub fn is_valid_at(&self, unix_seconds: i64) -> bool {
        self.not_before <= unix_seconds && unix_seconds <= self.not_after
    }

    pub fn public_key(&self) -> &PublicKey {
        &self.public_key
    }

    pub fn signature_algorithm(&self) -> SignatureAlgorithm {
        self.signature_algorithm
    }

    pub fn basic_constraints(&self) -> Option<BasicConstraints> {
        self.basic_constraints
    }

    /// keyUsage's bits, bit 0 (digitalSignature) lowest; `None` if the extension is absent, which allows any use.
    pub fn key_usage(&self) -> Option<u16> {
        self.key_usage
    }

    /// Whether extKeyUsage is absent, or names serverAuth or anyExtendedKeyUsage.
    pub fn allows_server_auth(&self) -> bool {
        self.allows_server_auth
    }

    /// The subjectAltName's dNSNames, in lowercase.
    pub fn dns_names(&self) -> &[String] {
        &self.dns_names
    }

    /// The subjectAltName's iPAddresses, of 4 or 16 bytes.
    pub fn ip_addresses(&self) -> &[Vec<u8>] {
        &self.ip_addresses
    }

    /// Whether an extension marked critical is one that this crate doesn't read, such as nameConstraints. RFC 5280
    /// says that such a certificate must be refused, and a chain refuses it unless it is the trust anchor.
    pub fn has_unknown_critical_extension(&self) -> bool {
        self.has_unknown_critical_extension
    }

    /// Whether this certificate may sign others: basicConstraints with cA set, and keyCertSign if keyUsage is there.
    pub fn is_ca(&self) -> bool {
        let is_ca = match self.basic_constraints {
            Some(constraints) => constraints.is_ca,
            None => false,
        };
        let may_sign = match self.key_usage {
            Some(bits) => bits & KEY_CERT_SIGN != 0,
            None => true,
        };
        is_ca && may_sign
    }

    /// Checks this certificate's signature with its issuer's public key.
    pub fn verify_signed_by(&self, issuer_key: &PublicKey) -> Result<(), X509Error> {
        verify_signature(issuer_key, self.signature_algorithm, &self.tbs, &self.signature)
    }

    /// Whether this certificate names `host`, by RFC 6125: see `crate::host::matches`.
    pub fn matches_host(&self, host: &str) -> bool {
        crate::host::matches(self, host)
    }
}

/// Checks a signature over `message` by `key` with `algorithm`.
pub fn verify_signature(key: &PublicKey, algorithm: SignatureAlgorithm, message: &[u8], signature: &[u8]) -> Result<(), X509Error> {
    match (algorithm, key) {
        (SignatureAlgorithm::Unsupported, _) => Err(X509Error::UnsupportedAlgorithm),
        (_, PublicKey::Unsupported) => Err(X509Error::UnsupportedKey),
        (SignatureAlgorithm::RsaPkcs1Sha256, PublicKey::Rsa(key)) => {
            kera_rsa::verify_pkcs1v15(key, SignatureHash::Sha256, message, signature).map_err(bad_signature)
        }
        (SignatureAlgorithm::RsaPkcs1Sha384, PublicKey::Rsa(key)) => {
            kera_rsa::verify_pkcs1v15(key, SignatureHash::Sha384, message, signature).map_err(bad_signature)
        }
        (SignatureAlgorithm::RsaPssSha256, PublicKey::Rsa(key)) => {
            kera_rsa::verify_pss(key, SignatureHash::Sha256, message, signature).map_err(bad_signature)
        }
        (SignatureAlgorithm::RsaPssSha384, PublicKey::Rsa(key)) => {
            kera_rsa::verify_pss(key, SignatureHash::Sha384, message, signature).map_err(bad_signature)
        }
        (SignatureAlgorithm::EcdsaSha256, PublicKey::P256(key)) => {
            key.verify_prehashed(&kera_sha::sha256(message), signature).map_err(bad_signature)
        }
        (SignatureAlgorithm::EcdsaSha384, PublicKey::P256(key)) => {
            key.verify_prehashed(&kera_sha::sha384(message), signature).map_err(bad_signature)
        }
        (SignatureAlgorithm::EcdsaSha256, PublicKey::P384(key)) => {
            key.verify_prehashed(&kera_sha::sha256(message), signature).map_err(bad_signature)
        }
        (SignatureAlgorithm::EcdsaSha384, PublicKey::P384(key)) => {
            key.verify_prehashed(&kera_sha::sha384(message), signature).map_err(bad_signature)
        }
        _ => Err(X509Error::BadSignature),
    }
}

fn bad_signature<E>(_error: E) -> X509Error {
    X509Error::BadSignature
}

fn time(validity: &mut Der) -> Result<i64, X509Error> {
    let item = validity.next()?;
    parse_time(item.tag, item.contents)
}

/// A BIT STRING's contents with no unused bits, as bytes.
fn bit_string(contents: &[u8]) -> Result<&[u8], X509Error> {
    if contents.is_empty() || contents[0] != 0 {
        return Err(malformed("a BIT STRING has unused bits"));
    }
    Ok(&contents[1..])
}

/// Reads an AlgorithmIdentifier's contents for a hash, whose parameters are NULL or absent.
fn hash_algorithm(contents: &[u8]) -> Result<Option<SignatureHash>, X509Error> {
    let mut fields = Der::new(contents);
    let id = fields.read(OBJECT_IDENTIFIER)?;
    fields.optional(NULL)?;
    fields.finish()?;
    Ok(if id == SHA256 {
        Some(SignatureHash::Sha256)
    } else if id == SHA384 {
        Some(SignatureHash::Sha384)
    } else {
        None
    })
}

fn signature_algorithm(contents: &[u8]) -> Result<SignatureAlgorithm, X509Error> {
    let mut fields = Der::new(contents);
    let id = fields.read(OBJECT_IDENTIFIER)?;
    if id == SHA256_WITH_RSA || id == SHA384_WITH_RSA {
        // RFC 4055 wants NULL parameters; some encoders leave them out.
        fields.optional(NULL)?;
        fields.finish()?;
        return Ok(if id == SHA256_WITH_RSA { SignatureAlgorithm::RsaPkcs1Sha256 } else { SignatureAlgorithm::RsaPkcs1Sha384 });
    }
    if id == ECDSA_WITH_SHA256 || id == ECDSA_WITH_SHA384 {
        fields.finish()?;
        return Ok(if id == ECDSA_WITH_SHA256 { SignatureAlgorithm::EcdsaSha256 } else { SignatureAlgorithm::EcdsaSha384 });
    }
    if id == RSASSA_PSS {
        let parameters = fields.read(SEQUENCE)?;
        fields.finish()?;
        return pss_parameters(parameters);
    }
    Ok(SignatureAlgorithm::Unsupported)
}

/// RSASSA-PSS-params (RFC 4055, 3.1). Only SHA-256 or SHA-384, MGF1 with the same hash, a salt as long as the hash
/// and the usual trailer are known; any other choice, including the defaults, which name SHA-1, is unsupported.
fn pss_parameters(contents: &[u8]) -> Result<SignatureAlgorithm, X509Error> {
    let mut fields = Der::new(contents);
    let hash = match fields.optional(explicit(0))? {
        Some(wrapped) => {
            let mut inner = Der::new(wrapped);
            let hash = hash_algorithm(inner.read(SEQUENCE)?)?;
            inner.finish()?;
            hash
        }
        None => None,
    };
    let mask_hash = match fields.optional(explicit(1))? {
        Some(wrapped) => {
            let mut inner = Der::new(wrapped);
            let mut mask = Der::new(inner.read(SEQUENCE)?);
            inner.finish()?;
            let id = mask.read(OBJECT_IDENTIFIER)?;
            let hash = hash_algorithm(mask.read(SEQUENCE)?)?;
            mask.finish()?;
            if id == MGF1 {
                hash
            } else {
                None
            }
        }
        None => None,
    };
    let salt_length = match fields.optional(explicit(2))? {
        Some(wrapped) => {
            let mut inner = Der::new(wrapped);
            let length = der::small_unsigned(inner.read(INTEGER)?)?;
            inner.finish()?;
            length
        }
        None => 20,
    };
    let trailer = match fields.optional(explicit(3))? {
        Some(wrapped) => {
            let mut inner = Der::new(wrapped);
            let trailer = der::small_unsigned(inner.read(INTEGER)?)?;
            inner.finish()?;
            trailer
        }
        None => 1,
    };
    fields.finish()?;
    match (hash, mask_hash) {
        (Some(hash), Some(mask_hash)) if hash == mask_hash && salt_length as usize == hash.length() && trailer == 1 => {
            Ok(match hash {
                SignatureHash::Sha256 => SignatureAlgorithm::RsaPssSha256,
                SignatureHash::Sha384 => SignatureAlgorithm::RsaPssSha384,
                SignatureHash::Sha512 => SignatureAlgorithm::Unsupported,
            })
        }
        _ => Ok(SignatureAlgorithm::Unsupported),
    }
}

/// SubjectPublicKeyInfo's contents.
fn public_key(contents: &[u8]) -> Result<PublicKey, X509Error> {
    let mut fields = Der::new(contents);
    let algorithm = fields.read(SEQUENCE)?;
    let key = bit_string(fields.read(BIT_STRING)?)?;
    fields.finish()?;
    let mut algorithm = Der::new(algorithm);
    let id = algorithm.read(OBJECT_IDENTIFIER)?;
    if id == RSA_ENCRYPTION {
        algorithm.optional(NULL)?;
        algorithm.finish()?;
        return match kera_rsa::PublicKey::from_der(key) {
            Ok(key) => Ok(PublicKey::Rsa(key)),
            Err(_) => Err(malformed("the RSA public key is malformed or shorter than 512 bits")),
        };
    }
    if id == EC_PUBLIC_KEY {
        let curve = algorithm.read(OBJECT_IDENTIFIER)?;
        algorithm.finish()?;
        if curve == PRIME256V1 {
            return match P256PublicKey::from_sec1(key) {
                Ok(key) => Ok(PublicKey::P256(key)),
                Err(_) => Err(malformed("the P-256 public key is not an uncompressed point on the curve")),
            };
        }
        if curve == SECP384R1 {
            return match P384PublicKey::from_sec1(key) {
                Ok(key) => Ok(PublicKey::P384(key)),
                Err(_) => Err(malformed("the P-384 public key is not an uncompressed point on the curve")),
            };
        }
        return Ok(PublicKey::Unsupported);
    }
    Ok(PublicKey::Unsupported)
}

fn basic_constraints(value: &[u8]) -> Result<BasicConstraints, X509Error> {
    let mut wrapper = Der::new(value);
    let mut fields = Der::new(wrapper.read(SEQUENCE)?);
    wrapper.finish()?;
    let is_ca = match fields.optional(BOOLEAN)? {
        Some(contents) => der::boolean(contents)?,
        None => false,
    };
    let path_length = match fields.optional(INTEGER)? {
        Some(contents) => Some(der::small_unsigned(contents)?),
        None => None,
    };
    fields.finish()?;
    Ok(BasicConstraints { is_ca, path_length })
}

fn key_usage(value: &[u8]) -> Result<u16, X509Error> {
    let mut wrapper = Der::new(value);
    let bits = wrapper.read(BIT_STRING)?;
    wrapper.finish()?;
    if bits.is_empty() || bits[0] > 7 {
        return Err(malformed("the keyUsage BIT STRING is malformed"));
    }
    let mut usage = 0u16;
    for (index, &byte) in bits[1..].iter().take(2).enumerate() {
        for bit in 0..8 {
            if byte & (0x80 >> bit) != 0 {
                usage |= 1 << (index * 8 + bit);
            }
        }
    }
    Ok(usage)
}

fn allows_server_auth(value: &[u8]) -> Result<bool, X509Error> {
    let mut wrapper = Der::new(value);
    let mut purposes = Der::new(wrapper.read(SEQUENCE)?);
    wrapper.finish()?;
    let mut allows = false;
    while !purposes.is_empty() {
        let id = purposes.read(OBJECT_IDENTIFIER)?;
        if id == SERVER_AUTH || id == ANY_EXTENDED_KEY_USAGE {
            allows = true;
        }
    }
    Ok(allows)
}
