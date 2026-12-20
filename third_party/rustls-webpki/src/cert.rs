#[cfg(feature = "alloc")]
use pki_types::SubjectPublicKeyInfoDer;
use pki_types::{CertificateDer, DnsName};

use crate::der::{self, CONSTRUCTED, CONTEXT_SPECIFIC, DerIterator, FromDer, Tag};
use crate::error::{DerTypeId, Error};
use crate::public_values_eq;
use crate::signed_data::SignedData;
use crate::subject_name::{GeneralName, NameIterator, WildcardDnsNameRef};
use crate::x509::{
    DistributionPointName, Extension, ExtensionOid, UnknownExtensionPolicy, remember_extension,
    set_extension_once,
};

/// A parsed X509 certificate.
pub struct Cert<'a> {
    pub(crate) serial: untrusted::Input<'a>,
    pub(crate) signed_data: SignedData<'a>,
    pub(crate) issuer: untrusted::Input<'a>,
    pub(crate) validity: untrusted::Input<'a>,
    pub(crate) subject: untrusted::Input<'a>,
    pub(crate) spki: untrusted::Input<'a>,

    pub(crate) basic_constraints: Option<untrusted::Input<'a>>,
    // key usage (KU) extension (if any). When validating certificate revocation lists (CRLs) this
    // field will be consulted to determine if the cert is allowed to sign CRLs. For cert validation
    // this field is ignored (for more detail see in `verify_cert.rs` and
    // `check_issuer_independent_properties`).
    pub(crate) key_usage: Option<untrusted::Input<'a>>,
    pub(crate) eku: Option<untrusted::Input<'a>>,
    pub(crate) name_constraints: Option<untrusted::Input<'a>>,
    pub(crate) subject_alt_name: Option<untrusted::Input<'a>>,
    pub(crate) crl_distribution_points: Option<untrusted::Input<'a>>,
    pub(crate) scts: Option<untrusted::Input<'a>>,

    der: CertificateDer<'a>,
}

impl<'a> Cert<'a> {
    pub(crate) fn for_trust_anchor(cert_der: untrusted::Input<'a>) -> Result<Self, Error> {
        Self::from_input(cert_der, UnknownExtensionPolicy::IgnoreCritical, None)
    }

    pub(crate) fn from_der(cert_der: untrusted::Input<'a>) -> Result<Self, Error> {
        Self::from_input(cert_der, UnknownExtensionPolicy::default(), None)
    }

    pub(crate) fn from_der_for_subject(
        cert_der: untrusted::Input<'a>,
        subject: untrusted::Input<'_>,
    ) -> Result<Self, Error> {
        Self::from_input(cert_der, UnknownExtensionPolicy::default(), Some(subject))
    }

    fn from_input(
        cert_der: untrusted::Input<'a>,
        ext_policy: UnknownExtensionPolicy,
        desired_subject: Option<untrusted::Input<'_>>,
    ) -> Result<Self, Error> {
        let (tbs, signed_data) =
            cert_der.read_all(Error::TrailingData(DerTypeId::Certificate), |cert_der| {
                der::nested(
                    cert_der,
                    Tag::Sequence,
                    Error::TrailingData(DerTypeId::SignedData),
                    |der| {
                        // limited to SEQUENCEs of size 2^16 or less.
                        SignedData::from_der(der, der::TWO_BYTE_DER_SIZE)
                    },
                )
            })?;

        tbs.read_all(
            Error::TrailingData(DerTypeId::CertificateTbsCertificate),
            |tbs| {
                version3(tbs)?;

                let serial = lenient_certificate_serial_number(tbs)?;

                let signature = der::expect_tag(tbs, Tag::Sequence)?;
                // TODO: In mozilla::pkix, the comparison is done based on the
                // normalized value (ignoring whether or not there is an optional NULL
                // parameter for RSA-based algorithms), so this may be too strict.
                if !public_values_eq(signature, signed_data.algorithm) {
                    return Err(Error::SignatureAlgorithmMismatch);
                }

                let issuer = der::expect_tag(tbs, Tag::Sequence)?;
                let validity = der::expect_tag(tbs, Tag::Sequence)?;
                let subject = der::expect_tag(tbs, Tag::Sequence)?;
                if let Some(desired_subject) = desired_subject {
                    if !public_values_eq(subject, desired_subject) {
                        return Err(Error::UnknownIssuer);
                    }
                }

                let spki = der::expect_tag(tbs, Tag::Sequence)?;

                // In theory there could be fields [1] issuerUniqueID and [2]
                // subjectUniqueID, but in practice there never are, and to keep the
                // code small and simple we don't accept any certificates that do
                // contain them.

                let mut cert = Cert {
                    signed_data,
                    serial,
                    issuer,
                    validity,
                    subject,
                    spki,

                    basic_constraints: None,
                    key_usage: None,
                    eku: None,
                    name_constraints: None,
                    subject_alt_name: None,
                    crl_distribution_points: None,
                    scts: None,

                    der: CertificateDer::from(cert_der.as_slice_less_safe()),
                };

                // Skip over optional and unhandled:
                //
                // issuerUniqueID  [1]  IMPLICIT UniqueIdentifier OPTIONAL,
                //                      -- If present, version MUST be v2 or v3
                // subjectUniqueID [2]  IMPLICIT UniqueIdentifier OPTIONAL,
                //                      -- If present, version MUST be v2 or v3
                for (tag, id) in [
                    (Tag::ContextSpecificPrimitive1, DerTypeId::IssuerUniqueId),
                    (Tag::ContextSpecificPrimitive2, DerTypeId::SubjectUniqueId),
                ] {
                    if tbs.peek(tag.into()) {
                        der::nested(tbs, tag, Error::TrailingData(id), |tagged| {
                            tagged.skip_to_end();
                            Ok(())
                        })?;
                    }
                }

                // When used to read X509v3 Certificate.tbsCertificate.extensions, we allow
                // the extensions to be empty.  This is in spite of RFC5280:
                //
                //   "If present, this field is a SEQUENCE of one or more certificate extensions."
                //
                // Unfortunately other implementations don't get this right, eg:
                // - https://github.com/golang/go/issues/52319
                // - https://github.com/openssl/openssl/issues/20877
                const ALLOW_EMPTY: bool = true;

                if !tbs.at_end() {
                    der::nested(
                        tbs,
                        Tag::ContextSpecificConstructed3,
                        Error::TrailingData(DerTypeId::CertificateExtensions),
                        |tagged| {
                            der::nested_of_mut(
                                tagged,
                                Tag::Sequence,
                                Tag::Sequence,
                                Error::TrailingData(DerTypeId::Extension),
                                ALLOW_EMPTY,
                                |extension| {
                                    remember_cert_extension(
                                        &mut cert,
                                        &Extension::from_der(extension)?,
                                        ext_policy,
                                    )
                                },
                            )
                        },
                    )?;
                }

                Ok(cert)
            },
        )
    }

    /// Returns a list of valid DNS names provided in the subject alternative names extension
    ///
    /// This function must not be used to implement custom DNS name verification.
    /// Checking that a certificate is valid for a given subject name should always be done with
    /// [EndEntityCert::verify_is_valid_for_subject_name].
    ///
    /// [EndEntityCert::verify_is_valid_for_subject_name]: crate::EndEntityCert::verify_is_valid_for_subject_name
    pub fn valid_dns_names(&self) -> impl Iterator<Item = &'a str> {
        NameIterator::new(self.subject_alt_name).filter_map(|result| {
            let GeneralName::DnsName(presented_id) = result.ok()? else {
                return None;
            };

            // if the name could be converted to a DNS name, return it; otherwise,
            // keep going.
            let dns_str = core::str::from_utf8(presented_id.as_slice_less_safe()).ok()?;
            match DnsName::try_from(dns_str) {
                Ok(_) => Some(dns_str),
                Err(_) => {
                    match WildcardDnsNameRef::try_from_ascii(presented_id.as_slice_less_safe()) {
                        Ok(wildcard_dns_name) => Some(wildcard_dns_name.as_str()),
                        Err(_) => None,
                    }
                }
            }
        })
    }

    /// Returns a list of valid URI names provided in the subject alternative names extension
    ///
    /// This function returns URIs as strings without performing validation beyond checking that
    /// they are valid UTF-8.
    pub fn valid_uri_names(&self) -> impl Iterator<Item = &'a str> {
        NameIterator::new(self.subject_alt_name).filter_map(|result| {
            let GeneralName::UniformResourceIdentifier(presented_id) = result.ok()? else {
                return None;
            };

            // if the URI can be converted to a valid UTF-8 string, return it; otherwise,
            // keep going.
            core::str::from_utf8(presented_id.as_slice_less_safe()).ok()
        })
    }

    /// Raw certificate serial number.
    ///
    /// This is in big-endian byte order, in twos-complement encoding.
    ///
    /// If the caller were to add an `INTEGER` tag and suitable length, this
    /// would become a valid DER encoding.
    pub fn serial(&self) -> &[u8] {
        self.serial.as_slice_less_safe()
    }

    /// Raw DER-encoded certificate issuer.
    ///
    /// This does not include the outer `SEQUENCE` tag or length.
    pub fn issuer(&self) -> &[u8] {
        self.issuer.as_slice_less_safe()
    }

    /// Raw DER encoded certificate subject.
    ///
    /// This does not include the outer `SEQUENCE` tag or length.
    pub fn subject(&self) -> &[u8] {
        self.subject.as_slice_less_safe()
    }

    /// Get the RFC 5280-compliant [`SubjectPublicKeyInfoDer`] (SPKI) of this [`Cert`].
    ///
    /// This **does** include the outer `SEQUENCE` tag and length.
    #[cfg(feature = "alloc")]
    pub fn subject_public_key_info(&self) -> SubjectPublicKeyInfoDer<'static> {
        // Our SPKI representation contains only the content of the RFC 5280 SEQUENCE
        // So we wrap the SPKI contents back into a properly-encoded ASN.1 SEQUENCE
        SubjectPublicKeyInfoDer::from(der::asn1_wrap(
            Tag::Sequence,
            self.spki.as_slice_less_safe(),
        ))
    }

    /// Returns an iterator over the certificate's cRLDistributionPoints extension values, if any.
    pub(crate) fn crl_distribution_points(
        &self,
    ) -> Option<impl Iterator<Item = Result<CrlDistributionPoint<'a>, Error>>> {
        self.crl_distribution_points.map(DerIterator::new)
    }

    /// Raw DER-encoded representation of the certificate.
    pub fn der(&self) -> CertificateDer<'a> {
        self.der.clone() // This is cheap, just cloning a reference.
    }
}

// mozilla::pkix supports v1, v2, v3, and v4, including both the implicit
// (correct) and explicit (incorrect) encoding of v1. We allow only v3.
fn version3(input: &mut untrusted::Reader<'_>) -> Result<(), Error> {
    der::nested(
        input,
        Tag::ContextSpecificConstructed0,
        Error::UnsupportedCertVersion,
        |input| {
            let version = u8::from_der(input)?;
            if version != 2 {
                // v3
                return Err(Error::UnsupportedCertVersion);
            }
            Ok(())
        },
    )
}

pub(crate) fn lenient_certificate_serial_number<'a>(
    input: &mut untrusted::Reader<'a>,
) -> Result<untrusted::Input<'a>, Error> {
    // https://www.rfc-editor.org/info/rfc5280/#section-4.1.2.2:
    // * Conforming CAs MUST NOT use serialNumber values longer than 20 octets."
    // * "The serial number MUST be a positive integer [...]"
    //
    // However, we don't enforce these constraints, as there are widely-deployed trust anchors
    // and many X.509 implementations in common use that violate these constraints. This is called
    // out by the same section of RFC 5280 as cited above:
    //   Note: Non-conforming CAs may issue certificates with serial numbers
    //   that are negative or zero.  Certificate users SHOULD be prepared to
    //   gracefully handle such certificates.
    der::expect_tag(input, Tag::Integer)
}

fn remember_cert_extension<'a>(
    cert: &mut Cert<'a>,
    extension: &Extension<'a>,
    ext_policy: UnknownExtensionPolicy,
) -> Result<(), Error> {
    // We don't do anything with certificate policies so we can safely ignore
    // all policy-related stuff. We assume that the policy-related extensions
    // are not marked critical.

    use ExtensionOid::*;

    remember_extension(extension, ext_policy, |id| {
        let out = match id {
            // id-ce-keyUsage 2.5.29.15.
            Standard(15) => &mut cert.key_usage,

            // id-ce-subjectAltName 2.5.29.17
            Standard(17) => &mut cert.subject_alt_name,

            // id-ce-basicConstraints 2.5.29.19
            Standard(19) => &mut cert.basic_constraints,

            // id-ce-nameConstraints 2.5.29.30
            Standard(30) => &mut cert.name_constraints,

            // id-ce-cRLDistributionPoints 2.5.29.31
            Standard(31) => &mut cert.crl_distribution_points,

            // id-ce-extKeyUsage 2.5.29.37
            Standard(37) => &mut cert.eku,

            // signedCertificateTimestampList 1.3.6.1.4.1.11129.2.4.2
            SignedCertificateTimestampList => &mut cert.scts,

            // Unsupported extension
            _ => return extension.unsupported(ext_policy),
        };

        set_extension_once(out, || {
            extension.value.read_all(
                Error::TrailingData(DerTypeId::Extension),
                |value| match id {
                    // Unlike the other extensions we remember KU is a BitString and not a Sequence. We
                    // read the raw bytes here and parse at the time of use.
                    Standard(15) => Ok(value.read_bytes_to_end()),

                    // signedCertificateTimestampList is an OCTET STRING
                    SignedCertificateTimestampList => der::expect_tag(value, Tag::OctetString),

                    // CRLDistributionPoints is defined as a SEQUENCE SIZE (1..MAX).
                    Standard(31) => {
                        let dps = der::expect_tag(value, Tag::Sequence)?;
                        if dps.is_empty() {
                            return Err(Error::MalformedExtensions);
                        }
                        Ok(dps)
                    }

                    // All other remembered certificate extensions are wrapped in a Sequence.
                    _ => der::expect_tag(value, Tag::Sequence),
                },
            )
        })
    })
}

/// A certificate revocation list (CRL) distribution point, describing a source of
/// CRL information for a given certificate as described in RFC 5280 section 4.2.1.13[^1].
///
/// [^1]: <https://datatracker.ietf.org/doc/html/rfc5280#section-4.2.1.13>
pub(crate) struct CrlDistributionPoint<'a> {
    /// distributionPoint describes the location of CRL information.
    distribution_point: Option<untrusted::Input<'a>>,

    /// reasons holds a bit flag set of certificate revocation reasons associated with the
    /// CRL distribution point.
    pub(crate) reasons: Option<der::BitStringFlags<'a>>,

    /// when the CRL issuer is not the certificate issuer, crl_issuer identifies the issuer of the
    /// CRL.
    pub(crate) crl_issuer: Option<untrusted::Input<'a>>,
}

impl<'a> CrlDistributionPoint<'a> {
    /// Return the distribution point names (if any).
    pub(crate) fn names(&self) -> Result<Option<DistributionPointName<'a>>, Error> {
        untrusted::read_all_optional(
            self.distribution_point,
            Error::TrailingData(DerTypeId::DistributionPointName),
            |reader| {
                let Some(reader) = reader else {
                    return Ok(None);
                };

                Ok(Some(DistributionPointName::from_der(reader)?))
            },
        )
    }
}

impl<'a> FromDer<'a> for CrlDistributionPoint<'a> {
    fn from_der(reader: &mut untrusted::Reader<'a>) -> Result<Self, Error> {
        // RFC 5280 section §4.2.1.13:
        //   A DistributionPoint consists of three fields, each of which is optional:
        //   distributionPoint, reasons, and cRLIssuer.
        let mut result = CrlDistributionPoint {
            distribution_point: None,
            reasons: None,
            crl_issuer: None,
        };

        der::nested(
            reader,
            Tag::Sequence,
            Error::TrailingData(Self::TYPE_ID),
            |der| {
                const DISTRIBUTION_POINT_TAG: u8 = CONTEXT_SPECIFIC | CONSTRUCTED;
                const REASONS_TAG: u8 = CONTEXT_SPECIFIC | 1;
                const CRL_ISSUER_TAG: u8 = CONTEXT_SPECIFIC | CONSTRUCTED | 2;

                while !der.at_end() {
                    let (tag, value) = der::read_tag_and_get_value(der)?;
                    match tag {
                        DISTRIBUTION_POINT_TAG => {
                            set_extension_once(&mut result.distribution_point, || Ok(value))?
                        }
                        REASONS_TAG => set_extension_once(&mut result.reasons, || {
                            der::bit_string_flags(value)
                        })?,
                        CRL_ISSUER_TAG => set_extension_once(&mut result.crl_issuer, || Ok(value))?,
                        _ => return Err(Error::BadDer),
                    }
                }

                // RFC 5280 section §4.2.1.13:
                //   a DistributionPoint MUST NOT consist of only the reasons field; either distributionPoint or
                //   cRLIssuer MUST be present.
                match (result.distribution_point, result.crl_issuer) {
                    (None, None) => Err(Error::MalformedExtensions),
                    _ => Ok(result),
                }
            },
        )
    }

    const TYPE_ID: DerTypeId = DerTypeId::CrlDistributionPoint;
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "alloc")]
    use alloc::vec::Vec;

    use super::*;
    #[cfg(feature = "alloc")]
    use crate::crl::RevocationReason;

    #[test]
    // Note: cert::parse_cert is crate-local visibility, and EndEntityCert doesn't expose the
    //       inner Cert, or the serial number. As a result we test that the raw serial value
    //       is read correctly here instead of in tests/integration.rs.
    fn test_serial_read() {
        let ee = /* bytes of ../tests/misc/serial_neg_ee.der */ b"0\x82\x03\x130\x82\x01\xfb\xa0\x03\x02\x01\x02\x02\x05\xff!RA\x110\x0d\x06\x09*\x86H\x86\xf7\x0d\x01\
            \x01\x0b\x05\x000\x1d1\x1b0\x19\x06\x03U\x04\x03\x0c\x12demo.serialneg.com0\x1e\x17\x0d221102150009Z\
            \x17\x0d320801150009Z0\x1d1\x1b0\x19\x06\x03U\x04\x03\x0c\x12demo.serialneg.com0\x82\x01\"0\x0d\x06\x09\
            *\x86H\x86\xf7\x0d\x01\x01\x01\x05\x00\x03\x82\x01\x0f\x000\x82\x01\n\
            \x02\x82\x01\x01\x00\xba\x06\xda\xb6\xf968\x0b\x93\xa8\x1e\x1d\xda&=\xab\xf8S|(\x08\x1c$\x03\x9d0\xb2\
            \xcf-#\x1dU\xa3H\xaa\x93e@Y\x03O\xeds\xc3]\xceO\xf1L\xb6\x02R\xf2\x1e\xc8\xe9r\xc7\x97$Q@\xa3'a $\x9d\
            Z\x85ol\xb4j\xa9\x98.\xe5-\x98\x8b\xda\x7f\n\
            \xad^tcF\x15\x85\xc8Hr\x16s\xb7j\xbe\xa6{ikMZ\x13\xa2\x86W\xaf\x8d>\xf96\"\xd2\xb5h\xb0\xb1\x87\xe6\x8c\
            j\xaa\xc7\xedeL\x01\xe3\x94\xda\xc6\x16\x9a\x9d\x80$eK\xb9\xeb\xe1\x83\xbb\x01\x91\x8a\xd9\xe8\xa8\xcd\
            \x9b\x8c\xcf\xef\x97\"\x10\xb3\x13\xbffB\x1d$(\xcd\x9c\xf9\xfc\xd1\xd03\x8d-\xd4\xebrY|k\x15\xfe\xe0\
            \xd6v\xb7\xed\xf0\xdf n\x0e\xa8\xb8e\xd8\xda\x1d\x8f\xdb\x0ea\xb2\xf8u\xa6Jp\x86\x1e\x00!~&t\xab\xd7\
            '\xfcz\xc7\xe8hlm\xafc\xb5\xb8\\ix\xa9\xae\xdf\x1a\xb9\xden%*s\x96\xf3-\x05\x83\x12x\x08/\xddQ\x02\x03\
            \x01\x00\x01\xa3Z0X0\x1f\x06\x03U\x1d#\x04\x180\x16\x80\x14\xa4\x88\x9d\xc1\xed\xf3|00\xd8\xeb\xec\x84\
            mt\x9dd\xd1F\xe50\x09\x06\x03U\x1d\x13\x04\x020\x000\x0b\x06\x03U\x1d\x0f\x04\x04\x03\x02\x04\xf00\x1d\
            \x06\x03U\x1d\x11\x04\x160\x14\x82\x12demo.serialneg.com0\x0d\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x0b\x05\
            \x00\x03\x82\x01\x01\x00f\xe9\xfdI\x80\x80\xf9%\x93\xe2~\xf4\x836%\x85\x88\xa9D\x92qv\xaf\xb1\x86W\x97\
            y\x83\xe0\x1c\x98Kc\x11~K\x8f\x08i\xc5\x1d\xed\x18\x88+\xf1\xd8s\x11\x9e\x81+\xdc\x9f\xa5*q\xce4\xac\
            \x8cp\x0d\x9b\x8a+\x85\x8d\x17y\xa2nn\x0e/\xf6\xf9\x0d\xdb\x8c\xc3\xc2\x09\xe8\xa3@I\xd6\xf3\xb4iN\x0f\
            \xf75\xc7\"\xfa\x1c\xed\x1e\xd6\xd6\x1d\x1b\xf2y\x12\x97GK\x18\xcak\x19\xef\xf4{K\xbd\xf4\x9a\x9c\xe0\
            \xfc\xd7\xc2\x96\x98\xb4a\x9cQ\x0b,\xb5|\x16\xe6\xfd\xe6\xb1\x90U=\xe3\xb0\n\
            \xfcK\xbe\x803\x8a\xa3\xf1G\x01Or\x95\x83g\xe5D\xa2\x1f\xf8K\x1dH18*\xf0\xb2\x8a\xab\xb6\xd7\x97g\x85\
            \x1a14\x92\xa8a{?\xb4\xb0\xf1?2\xa5\xe1\xb2\xa9$\xb0\xe8\xe9\xc9\xbd\x1d\x17\x187\x12\xf4\xf0\x81\x11\
            :\xea/\x92+\x94U\x0br\xfbzkf\xfc\xa5Q\x98\xcagP\x19\xc3\xeeE\xadI\x80\xdd\xb9Z\x155Q\xd2Q\x14\xccJ.\xa7";
        let cert = Cert::from_der(untrusted::Input::from(ee)).expect("failed to parse certificate");
        assert_eq!(cert.serial.as_slice_less_safe(), &[255, 33, 82, 65, 17]);

        let ee = /* bytes of ../tests/misc/serial_large_positive.der */ b"0\x82\x03q0\x82\x02Y\xa0\x03\x02\x01\x02\x02\x15\x00\xe6\x09\xfez\xea\x00h\x8c\xe0$\xb4\xed \x1b\x1f\
            \xefR\xb4D\xd10\x0d\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x05\x05\x000P1\x0b0\x09\x06\x03U\x04\x06\x13\x02\
            PL1(0&\x06\x03U\x04\n\
            \x0c\x1fKrajowa Izba Rozliczeniowa S.A.1\x170\x15\x06\x03U\x04\x03\x0c\x0eSZAFIR ROOT CA0\x1e\x17\x0d\
            111206111057Z\x17\x0d311206111057Z0P1\x0b0\x09\x06\x03U\x04\x06\x13\x02PL1(0&\x06\x03U\x04\n\
            \x0c\x1fKrajowa Izba Rozliczeniowa S.A.1\x170\x15\x06\x03U\x04\x03\x0c\x0eSZAFIR ROOT CA0\x82\x01\"0\
            \x0d\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x01\x05\x00\x03\x82\x01\x0f\x000\x82\x01\n\
            \x02\x82\x01\x01\x00\xacG/\x8fY19\xa5\xea\x0d\xf0\xa5\x8c+\xbd\x02\xa4\xbd\xcd\n\
            s\xaa\x09\xe6\xcc_\x82ju\xa9\x97\xe5\xbb\x06\xef\xf3\xc0]\xa1\xc1\xd2\x89yX\xf0\xdc\xebU\x8c\xeeX\x1a\
            {'\xffJP\xb3\x00\xa1j\x13#3\x90\xe8/S6n\x18l\x0f@\xd67W\xd7\x06\x0d/\x90$\xcaW\xfc[\x92\xff#\x80W\x85\
            ?J\x9eR:\xc7\xe6\xbb\x05P&\x9e\xbf\xd3\xb6_\xae\xb5?\xc0\xb2k6}\x17\xc4\xb0]\xafd\xf31\x1f\x85\x05\xa8\
            \xe0!\x16<S\x92bV\x7f`\xae\xe2{\xd1@\x91\xdc\xb6\xd0~p@(j\x0f\xe1\x11\x1b\x7f\xfa\xdc\xe8\xe1Ds\xeb\x1e\
            \xab\xd7\xdbhblq\xe0X\xe3\x06E!Y\x0c5_mk{\xff\xc7\xa1\xfd\xbe\xd1\x88\"\xc1\x84\xfc\xe32\xdbz\xa0\xea\
            \x08\xe3\x0e_\x1b\xc7\xe3\xcd2\x189!\xfd\n\
            \x1a\xcde\xf7S\xbeG@LS\xfe\"e\xc2{\xbb#Uz\x1d|\xed(\x8c\x02\x06;1}\xf6\xc7\xde3\xac\x84\"m\xcb\x07\x02\
            \x03\x01\x00\x01\xa3B0@0\x0f\x06\x03U\x1d\x13\x01\x01\xff\x04\x050\x03\x01\x01\xff0\x0e\x06\x03U\x1d\
            \x0f\x01\x01\xff\x04\x04\x03\x02\x01\x060\x1d\x06\x03U\x1d\x0e\x04\x16\x04\x14S\x92\xa3}\xff\x82v\xf0\
            3\xd4\xeb\x92gGa3\x1bh;*0\x0d\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x05\x05\x00\x03\x82\x01\x01\x009PU\x9d\
            \xe4B\xff\xa4\x1b\xe2 \xc9\xb5\xcc=\x89-@\xa9\xa7I\x89\x1b\xb2d\xc39\xc8;6\xb0\x84i\x85\x15\xacF\xa3\
            \x10!@\x11 \x85\xa3\xfe\x13B\x91\xeb\xaa\x00\xc1P\xba\xc5\xed\xf6AER\x1d\xf5\xaaZwsl\xe0\xf3,\x1f2\x8f\
            \xb5\x80GG\x033\x8eY\x9e\x04\x81<\x1b\x85\x13u\xae\x18\xb2W\xf6\x0dt\xd0D\xdf!\x7f\xb8`\x14\x7f\xe0\xd4\
            \x7f\xba\xf4\xe7\xa6w}z\xd7\xbbZ\x19te\xf6=\xe3+\xae\xe3\x14*\x07\x94\x05\xbf\xe3\xfb!u\xd5\x953\xa3\
            \x92;\x86\\G2@\x08\xd0\xcd\xb1ZO\xdb\xc8\x00\x14\x9bx%\xd6\x05\xb8\xef9{\xa4'.\x96\x80\x08\x9c\x971\x8d\
            I\x8ak\xad\xef\x11\xcb']~h\xd6\xf4r\x06\xc2\xc2\x0e\xd3q%v+\xef\xa8F\x0b\xd4{\xf5\xc3\xf3\xee\xaf\xee\
            \x85PC\x9a/\xaf\x0f\x10\x85(\xbd\xf80 \x1d\x81\x03\x0f\xafd;\xb0p}&_\x9e<>\x88\xc6\xca\x0e7\xe1\xc0\xe3\
            \x91%\xda\xdea\xc5";
        let cert = Cert::from_der(untrusted::Input::from(ee)).expect("failed to parse certificate");
        assert_eq!(
            cert.serial.as_slice_less_safe(),
            &[
                0, 230, 9, 254, 122, 234, 0, 104, 140, 224, 36, 180, 237, 32, 27, 31, 239, 82, 180,
                68, 209
            ]
        )
    }

    #[cfg(feature = "alloc")]
    #[test]
    fn test_spki_read() {
        let ee = /* bytes of ../tests/ed25519/ee.der */ b"0\x82\x01\xdf0\x82\x01\x91\xa0\x03\x02\x01\x02\x02\x02\x10\x000\x05\x06\x03+ep0Y1\x0b0\x09\x06\x03U\x04\
            \x06\x13\x02AU1\x130\x11\x06\x03U\x04\x08\x0c\n\
            Some-State1!0\x1f\x06\x03U\x04\n\
            \x0c\x18Internet Widgits Pty Ltd1\x120\x10\x06\x03U\x04\x03\x0c\x09ROOT TEST0\x1e\x17\x0d19011307035\
            2Z\x17\x0d211008070352Z0[1\x0b0\x09\x06\x03U\x04\x06\x13\x02AU1\x130\x11\x06\x03U\x04\x08\x0c\n\
            Some-State1!0\x1f\x06\x03U\x04\n\
            \x0c\x18Internet Widgits Pty Ltd1\x140\x12\x06\x03U\x04\x03\x0c\x0bCLIENT TEST0*0\x05\x06\x03+ep\x03\
            !\x00\xfeZ\x1e6l\x17'[\xf1X\x1e:\x0e\xe6V)\x8d\x9e\x1b?\xd3?\x96F\xef\xbf\x04k\xc7=G\\\xa3{0y0\x09\x06\
            \x03U\x1d\x13\x04\x020\x000,\x06\x09`\x86H\x01\x86\xf8B\x01\x0d\x04\x1f\x16\x1dOpenSSL Generated Cer\
            tificate0\x1d\x06\x03U\x1d\x0e\x04\x16\x04\x14M\x9d\xc9]\x80\xff\x82U\xd68\x1d0\x01\xbbB\xd9\x80\xc3\
            \x10\xe20\x1f\x06\x03U\x1d#\x04\x180\x16\x80\x14\\$\xedXN\x09\xa5\x9a\xa2e\xb7\x96\xf2c'\x932i\xde\x0d\
            0\x05\x06\x03+ep\x03A\x00\xbb\xa4*\x1eYz\x1c\x04N\x9c\xd7\xb0x\x02\x80\xc2\x1eeUL\x8bt\x93\xc2\xe2U\xa8\
            \xb8v\x9a\x8c\x92\xf9\xc2\x8c\x86\xb3\xe65&\x86\xaa\x86/`\xc9$\xc9fG\xe1\xd53\xb2\xc0ZB\xfc\x87\x02\xfa\
            '\xa8\x00";
        let cert = Cert::from_der(untrusted::Input::from(ee)).expect("failed to parse certificate");
        // How did I get this lovely string of hex bytes?
        // openssl x509 -in tests/ed25519/ee.der -pubkey -noout > pubkey.pem
        // openssl ec -pubin -in pubkey.pem -outform DER -out pubkey.der
        // xxd -plain -cols 1 pubkey.der
        let expected_spki = [
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00, 0xfe, 0x5a,
            0x1e, 0x36, 0x6c, 0x17, 0x27, 0x5b, 0xf1, 0x58, 0x1e, 0x3a, 0x0e, 0xe6, 0x56, 0x29,
            0x8d, 0x9e, 0x1b, 0x3f, 0xd3, 0x3f, 0x96, 0x46, 0xef, 0xbf, 0x04, 0x6b, 0xc7, 0x3d,
            0x47, 0x5c,
        ];
        assert_eq!(expected_spki, *cert.subject_public_key_info())
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn test_crl_distribution_point_netflix() {
        let ee = /* bytes of ../tests/netflix/ee.der */ b"0\x82\x06\xe80\x82\x05\xd0\xa0\x03\x02\x01\x02\x02\x10L\xbdd.#Li'\x92\xa1P\xb9\x8ci\xe1)0\x0d\x06\x09\
            *\x86H\x86\xf7\x0d\x01\x01\x0b\x05\x000~1\x0b0\x09\x06\x03U\x04\x06\x13\x02US1\x1d0\x1b\x06\x03U\x04\
            \n\
            \x13\x14Symantec Corporation1\x1f0\x1d\x06\x03U\x04\x0b\x13\x16Symantec Trust Network1/0-\x06\x03U\x04\
            \x03\x13&Symantec Class 3 Secure Server CA - G40\x1e\x17\x0d161108000000Z\x17\x0d181102235959Z0}1\x0b\
            0\x09\x06\x03U\x04\x06\x13\x02US1\x130\x11\x06\x03U\x04\x08\x0c\n\
            California1\x120\x10\x06\x03U\x04\x07\x0c\x09los gatos1\x160\x14\x06\x03U\x04\n\
            \x0c\x0dNetflix, Inc.1\x130\x11\x06\x03U\x04\x0b\x0c\n\
            Operations1\x180\x16\x06\x03U\x04\x03\x0c\x0fwww.netflix.com0\x82\x01\"0\x0d\x06\x09*\x86H\x86\xf7\x0d\
            \x01\x01\x01\x05\x00\x03\x82\x01\x0f\x000\x82\x01\n\
            \x02\x82\x01\x01\x00\xbf\n\
            {}\xc3\xd6ZP\xc1\x8d#\x0e\x9f\xcfO\xadY\x9aP\xc9\xfa\xf8\xfb\xcdf\x0f\xc7^av\xff\xfe(_\x89\x98v\xcb\x82\
            \x9fN\xe2mC\xa5\xb1^\x90\xa1@\xfc\xd9S\x0c\x90\x99\xb8\xd5\xb8n\xe9\xc1\xa5\xeb\xa6nzm\xaa\x90&\xce\x9b\
            3e\xe5\x11\xaa3V\xbeZ\xdd\x1a\xf2u\x1a^\xa5e\x17\x8e\x9b\xb07\x81\xd9\xe2\xf6K\xd1\x04(^\xf9Y\xe5\x05\
            \xe4\x14\x84\x8d\xd4\xa4\x09\xaf\xaa\x16\xc7\"\xd0\xd91\xf1{\x9b\x05\xb4C\x0cNr\xf4\x9aNC\xe9\x95\x94\
            ,<\xb5z\xe1C\xa9\xd6$v\x82z\x0f\x90\x1b\x9dF\x80ou\xcd\xf6\x98\xcc\xde.\xfdw\x97\xa9\x12\xa3\xb2YK\xbc\
            k\x9dK\xb1W\x8c(\xee\xbb\xb3\x0b\xd2b\x02\x90\x06|\xaa\xb9\xa5A\x0b\xfa\xef\xe5\x9c\xbb\xcc\\\xfb\xc6\
            \x11N\xc0X\xb5-\xfd\xa2\x86\xf2.\xb1\xe8\xc35[\x98\xb4\xdeU\x93\xa7H\x87\x07\x94%\xeb\xc2\x8d\xbb\xee\
            \xa7\x13\xed\xa1$\x03\n\
            \x0f\xb1+\x87\xa5.}K\x12\x80{\x02\x03\x01\x00\x01\xa3\x82\x03a0\x82\x03]0\x81\xea\x06\x03U\x1d\x11\x04\
            \x81\xe20\x81\xdf\x82\x13account.netflix.com\x82\x0eca.netflix.com\x82\n\
            netflix.ca\x82\x0bnetflix.com\x82\x12signup.netflix.com\x82\x0ewww.netflix.ca\x82\x10www1.netflix.co\
            m\x82\x10www2.netflix.com\x82\x10www3.netflix.com\x82\x19develop-stage.netflix.com\x82\x19release-st\
            age.netflix.com\x82\x0fwww.netflix.com0\x09\x06\x03U\x1d\x13\x04\x020\x000\x0e\x06\x03U\x1d\x0f\x01\x01\
            \xff\x04\x04\x03\x02\x05\xa00\x1d\x06\x03U\x1d%\x04\x160\x14\x06\x08+\x06\x01\x05\x05\x07\x03\x01\x06\
            \x08+\x06\x01\x05\x05\x07\x03\x020a\x06\x03U\x1d \x04Z0X0V\x06\x06g\x81\x0c\x01\x02\x020L0#\x06\x08+\
            \x06\x01\x05\x05\x07\x02\x01\x16\x17https://d.symcb.com/cps0%\x06\x08+\x06\x01\x05\x05\x07\x02\x020\x19\
            \x0c\x17https://d.symcb.com/rpa0\x1f\x06\x03U\x1d#\x04\x180\x16\x80\x14_`\xcfa\x90U\xdf\x84C\x14\x8a\
            `*\xb2\xf5z\xf4C\x18\xef0/\x06\x08+\x06\x01\x05\x05\x07\x01\x01\x04#0!0\x1f\x06\x08+\x06\x01\x05\x05\
            \x070\x01\x86\x13http://ss.symcd.com0\x82\x01}\x06\n\
            +\x06\x01\x04\x01\xd6y\x02\x04\x02\x04\x82\x01m\x04\x82\x01i\x01g\x00u\x00\xdd\xeb\x1d+z\x0dO\xa6 \x8b\
            \x81\xad\x81hp~.\x8e\x9d\x01\xd5\\\x88\x8d=\x11\xc4\xcd\xb6\xec\xbe\xcc\x00\x00\x01XEI\xe2|\x00\x00\x04\
            \x03\x00F0D\x02 `\x90\x0c<\xeb\xf6\xceFS\x18\xa5\xd41]Z@\xe8\xfb|\x9fE\xb9\xa5\x97\x84\xb4\xe7R\xa4\x97\
            \x86\n\
            \x02 j>H\x05\x17\x18\x00\xde)Y\xb1\xb6\xcb\xa2\xf1\xc9\xe8\x08j8%\xe52\x13\x05d\xbb\x1e\xc5&\x91\xcc\
            \x00v\x00h\xf6\x98\xf8\x1fd\x82\xbe:\x8c\xee\xb9(\x1dL\xfcqQ]g\x93\xd4D\xd1\n\
            g\xac\xbbOO\xfb\xc4\x00\x00\x01XEI\xe2\xba\x00\x00\x04\x03\x00G0E\x02!\x00\xfc\x07o\x10\xd8Z\xf5\x07\
            \xd3\x92\xf5/\xfec\x13\x9b\x1b\x07e`\xe2\xcb\x18\x963s\x02\xc5\x7f4m\x99\x02 7'\xe2\n\
            \x00\xc5u\x9e\xeb\xac\x0b\xd0\xf8\xcc\xdc\xd9v\xcc\xc5\xbd\xc9\x04\xe8\x91\xc9F\x04`\xb1\x98U|\x00v\x00\
            \xeeK\xbd\xb7u\xce`\xba\xe1Bi\x1f\xab\xe1\x9ef\xa3\x0f~_\xb0r\xd8\x83\x00\xc4{\x89z\xa8\xfd\xcb\x00\x00\
            \x01XEI\xe2\xc6\x00\x00\x04\x03\x00G0E\x02 d\xf1}\xb0\xad\xaf\xb3\x0f\x1f\xea\x92\xaf\xe8h\xf0Hf\xf8\
            \xf1\xf5@\xb5a\xe4x\xc9U\x02\xa9\xd9\xd1\xd2\x02!\x00\xff\xcf\xf8\xbc@.S\xc5\x8c\n\
            \xd2\xa0\xc2\xf3\x94\x94\xa58y9g\xac{\xc7\x9d\xcf\xc1\xb5\xcb,\xa410\x0d\x06\x09*\x86H\x86\xf7\x0d\x01\
            \x01\x0b\x05\x00\x03\x82\x01\x01\x00\xab3\\\x1annR\xd5*\xd0B\xd4\x0dk\x98wm6\xa8'C\\h\xb9\x8b\xac\x1e\
            \x18FY<\x94\xde\xdc\xaf\xb4'\xa1\xaf\xb0\x86\x9eG\x9cW\x9b\xdb\xaa\xee\xb9P{\x07\x97\x02\xfe\xea\xa7\
            \xb09^\xe7\x0e\x03\x0e\xa1\xc6/\xe0l\x1bD\xfd7\x16\xdd\x0ch\x81mx\x8e\x9c\x80\x0doR\\\x97c3\x08\xfa\xf1\
            1\xc3\xf4\xd2yn\x07\x9d9\x99\xe7\xb6\x8b\x09\xfe\xa9L\xda\x05\x93u\xf8\x7fk\x03&\xd2\x99\xd3\xf8\x8d\
            \x9f\x01)\x82\x9d+\xbb\x8a^\x0bhB\xa8\xef\xc5\"\xc0\xfc\xda\xc95\xe00(\x9b\x17\x82\xef\xad?\xdb\xb7\xd8\
            4\xa0\x81zf?\x9d\x81\x1d<\xf3\xcf\x9fT*1\xf7\x00x\x11\x0eJ\x8a\x9c+r\x15\xfb\xda\xd9\xc7\xf9\xcb\x84\
            \xa7l\x822\xb0~\xeb\xdfS\xf2\x0cx\xa0dW\"\xber\x10e3\xd9\xc2f\xba)\xb9g\x0fj\xcdQ[\xf0\xc1\xcd\x06\xc0\
            i\xb2\x9e\x08\xcc\x9d\xea\x91\xc9V\x8d5\xc0\xc2\xa5\x96\xc1>\xc6\xa8_\xd3\x0c\xc9\x82Z";
        let inter = /* bytes of ../tests/netflix/inter.der */ b"0\x82\x05\x150\x82\x03\xfd\xa0\x03\x02\x01\x02\x02\x10(.'\x91y3\x92\xe4(\xf2!\xa7N\xc97\xae0\x0d\x06\
            \x09*\x86H\x86\xf7\x0d\x01\x01\x0b\x05\x000\x81\xca1\x0b0\x09\x06\x03U\x04\x06\x13\x02US1\x170\x15\x06\
            \x03U\x04\n\
            \x13\x0eVeriSign, Inc.1\x1f0\x1d\x06\x03U\x04\x0b\x13\x16VeriSign Trust Network1:08\x06\x03U\x04\x0b\
            \x131(c) 1999 VeriSign, Inc. - For authorized use only1E0C\x06\x03U\x04\x03\x13<VeriSign Class 3 Pub\
            lic Primary Certification Authority - G30\x1e\x17\x0d131031000000Z\x17\x0d231030235959Z0~1\x0b0\x09\x06\
            \x03U\x04\x06\x13\x02US1\x1d0\x1b\x06\x03U\x04\n\
            \x13\x14Symantec Corporation1\x1f0\x1d\x06\x03U\x04\x0b\x13\x16Symantec Trust Network1/0-\x06\x03U\x04\
            \x03\x13&Symantec Class 3 Secure Server CA - G40\x82\x01\"0\x0d\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x01\
            \x05\x00\x03\x82\x01\x0f\x000\x82\x01\n\
            \x02\x82\x01\x01\x00\xb2\xd8\x05\xca\x1ct-\xb5\x17V9\xc5JR\x09\x96\xe8K\xd8\x0c\xf1h\x9f\x9aB(b\xc3\xa5\
            0S~U\x11\x82[\x03z\x0d/\xe1y\x04\xc9\xb4\x96w\x19\x81\x01\x94Y\xf9\xbc\xf7z\x99'\x82-\xb7\x83\xddZ'\x7f\
            \xb2\x03z\x9cS%\xe9H\x1fFO\xc8\x9d)\xf8\xbeyV\xf6\xf7\xfd\xd9:h\xda\x8bK\x823A\x12\xc3\xc8<\xcc\xd6\x96\
            z\x84!\x1a\"\x04\x03'\x17\x8b\x1cha\x93\x0f\x0eQ\x803\x1d\xb4\xb5\xce\xeb~\xd0b\xac\xee\xb3{\x01t\xef\
            i5\xeb\xca\xd5=\xa9\xee\x97\x98\xca\x8d\xaaD\x0e%\x99J\x15\x96\xa4\xcem\x02T\x1f*j&\xe2\x06:cH\xac\xb4\
            L\xd1u\x93P\xff\x13/\xd6\xda\xe1\xc6\x18\xf5\x9f\xc9%]\xf3\x00:\xde&M\xb4)\x09\xcd\x0f=#o\x16J\x81\x16\
            \xfb\xf2\x83\x10\xc3\xb8\xd6\xd8U2=\xf1\xbd\x0f\xbd\x8cR\x95J\x16\x97zR!cu/\x16\xf9\xc4f\xbe\xf5\xb5\
            \x09\xd8\xff'\x00\xcdD|oK?\xb0\xf7\x02\x03\x01\x00\x01\xa3\x82\x01@0\x82\x01<0\x1d\x06\x03U\x1d\x0e\x04\
            \x16\x04\x14_`\xcfa\x90U\xdf\x84C\x14\x8a`*\xb2\xf5z\xf4C\x18\xef0\x12\x06\x03U\x1d\x13\x01\x01\xff\x04\
            \x080\x06\x01\x01\xff\x02\x01\x000k\x06\x03U\x1d \x04d0b0`\x06\n\
            `\x86H\x01\x86\xf8E\x01\x0760R0&\x06\x08+\x06\x01\x05\x05\x07\x02\x01\x16\x1ahttp://www.symauth.com/\
            cps0(\x06\x08+\x06\x01\x05\x05\x07\x02\x020\x1c\x1a\x1ahttp://www.symauth.com/rpa0/\x06\x03U\x1d\x1f\
            \x04(0&0$\xa0\"\xa0 \x86\x1ehttp://s.symcb.com/pca3-g3.crl0\x0e\x06\x03U\x1d\x0f\x01\x01\xff\x04\x04\
            \x03\x02\x01\x060)\x06\x03U\x1d\x11\x04\"0 \xa4\x1e0\x1c1\x1a0\x18\x06\x03U\x04\x03\x13\x11SymantecP\
            KI-1-5340.\x06\x08+\x06\x01\x05\x05\x07\x01\x01\x04\"0 0\x1e\x06\x08+\x06\x01\x05\x05\x070\x01\x86\x12\
            http://s.symcd.com0\x0d\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x0b\x05\x00\x03\x82\x01\x01\x00[\x17R\xbe\xd6\
            V{\xf4\xf74\x09K\x96\xca\xc7\xf6!\xd0i\x80\xef\xe7\x9a\x19\xe8$\xe2\x7f\xd9/a\xdd\x13\xebZe\xe4\xe1j\
            \x90\xcbN*\xe9\x8a\x16\xe7R\x8d\xf6C\x1bG\x05\x0d\x80\xa3\xa8\x9a\xfe)\xd3\xbc\x1d(\xd5\xa5J\xd4q<\x0f\
            u\xc5\x0bs?\x00Hey\x0d\xabj\x1e%\x0c\xc0\x02\xdef\xac\xbdK\x06k\x9aW\x8a*\x81~g\x9b\xbaR`s\xc4\x15\xf7\
            \xbb\xc1P\xc9\x08\xa5\xbaWJ:\x1b\x10s\x1c\xe1{\xb6\x94\x03K\xaeQ\xb0\x82@:Z$\x9c\xee\x0dX]\xae\xba)z\
            \xca3\x9e\xb2\x81\xc2/\x8e\xc1'\xcf@\xf0\x04\xa1?\xf57\xc2\xca\xfc\xacSm\xa9SiO\xe1vd\x0c%\x81\xa97\x03\
            \xf29s4\xd2\xc1|x\x18\x1c\xa8k\x16\xe7\xe7\xe0\x9d)\xaf\xd8\xe4i9y\x95i\xb9{\\]\x01\x9c\xd4\xf7\xf3H\
            E\x13d\x95\xd7\n\
            nr\xdaC\"$o>Zp\xdc\xc0\x92\xe0-\xe5W\xf8\xe4+'\xee\xf5\xff\x1b\xb3\x01\x83z";
        let ee_cert = Cert::from_der(untrusted::Input::from(ee)).expect("failed to parse EE cert");
        let cert =
            Cert::from_der(untrusted::Input::from(inter)).expect("failed to parse certificate");

        // The end entity certificate shouldn't have a distribution point.
        assert!(ee_cert.crl_distribution_points.is_none());

        // We expect to be able to parse the intermediate certificate's CRL distribution points.
        let crl_distribution_points = cert
            .crl_distribution_points()
            .expect("missing distribution points extension")
            .collect::<Result<Vec<_>, Error>>()
            .expect("failed to parse distribution points");

        // There should be one distribution point present.
        assert_eq!(crl_distribution_points.len(), 1);
        let crl_distribution_point = crl_distribution_points
            .first()
            .expect("missing distribution point");

        // The distribution point shouldn't have revocation reasons listed.
        assert!(crl_distribution_point.reasons.is_none());

        // The distribution point shouldn't have a CRL issuer listed.
        assert!(crl_distribution_point.crl_issuer.is_none());

        // We should be able to parse the distribution point name.
        let distribution_point_name = crl_distribution_point
            .names()
            .expect("failed to parse distribution point names")
            .expect("missing distribution point name");

        // We expect the distribution point name to be a sequence of GeneralNames, not a name
        // relative to the CRL issuer.
        let names = match distribution_point_name {
            DistributionPointName::NameRelativeToCrlIssuer => {
                panic!("unexpected name relative to crl issuer")
            }
            DistributionPointName::FullName(names) => names,
        };

        // The general names should parse.
        let names = names
            .collect::<Result<Vec<_>, Error>>()
            .expect("failed to parse general names");

        // There should be one general name.
        assert_eq!(names.len(), 1);
        let name = names.first().expect("missing general name");

        // The general name should be a URI matching the expected value.
        match name {
            GeneralName::UniformResourceIdentifier(uri) => {
                assert_eq!(
                    uri.as_slice_less_safe(),
                    "http://s.symcb.com/pca3-g3.crl".as_bytes()
                );
            }
            _ => panic!("unexpected general name type"),
        }
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn test_crl_distribution_point_with_reasons() {
        let der = /* bytes of ../tests/crl_distrib_point/with_reasons.der */ b"0\x82\x01\xbd0\x82\x01c\xa0\x03\x02\x01\x02\x02\x14\x0fED\xd2\xb0\x7f\x03M\xfaQt\xeb\x12R\x7f\x88\x12\
            \xdd\xcb\xed0\n\
            \x06\x08*\x86H\xce=\x04\x03\x020D1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x150\
            \x13\x06\x03U\x04\n\
            \x0c\x0cwith_reasons0\x1e\x17\x0d861223015911Z\x17\x0d861223020011Z0D1+0)\x06\x03U\x04\x03\x0c\"crl-\
            distrib-point-test.example.com1\x150\x13\x06\x03U\x04\n\
            \x0c\x0cwith_reasons0Y0\x13\x06\x07*\x86H\xce=\x02\x01\x06\x08*\x86H\xce=\x03\x01\x07\x03B\x00\x04A \
            \xd9\xee\x94`XNO\x9a\xd0\x9b\x1b\xadS\xe1xD\xbf\"\x04\xd2V/%\x13~\xb4\xf5F\x1c\"\xe7\xf1JhY\xf1\xa6\xd4\
            \x80\x05\x87L\xea@\xe9\xdf\xdd\xd7\xc9\x11\x1e\\\x9b\xbe\\OG\xd1\x82>H\xfd\xa33010/\x06\x03U\x1d\x1f\
            \x04(0&0$\xa0\x1e\xa0\x1c\x86\x1ahttp://example.com/crl.der\x81\x02\x04P0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02 E)\xc1\x17\xef2\xf3b\xed\x80\x89Y\xd0\xbd\xda\xc4!\xca\
            3\x1f8\xaclI!\xff\xe4\xcaJ&-\xfe\x02!\x00\xe8y\x85y\xab\x14r\x00\x01\xf7\x84\x11\xcd\xe0\x94$;Bv\xce\
            $\x84O\x19~\xfa\xfe\xa2\x89^eo";
        let cert =
            Cert::from_der(untrusted::Input::from(der)).expect("failed to parse certificate");

        // We expect to be able to parse the intermediate certificate's CRL distribution points.
        let crl_distribution_points = cert
            .crl_distribution_points()
            .expect("missing distribution points extension")
            .collect::<Result<Vec<_>, Error>>()
            .expect("failed to parse distribution points");

        // There should be one distribution point present.
        assert_eq!(crl_distribution_points.len(), 1);
        let crl_distribution_point = crl_distribution_points
            .first()
            .expect("missing distribution point");

        // The distribution point should include the expected revocation reasons, and no others.
        let reasons = crl_distribution_point
            .reasons
            .as_ref()
            .expect("missing revocation reasons");
        let expected = &[
            RevocationReason::KeyCompromise,
            RevocationReason::AffiliationChanged,
        ];
        for reason in RevocationReason::iter() {
            #[expect(clippy::as_conversions)]
            // revocation reason is u8, infallible to convert to usize.
            match expected.contains(&reason) {
                true => assert!(reasons.bit_set(reason as usize)),
                false => assert!(!reasons.bit_set(reason as usize)),
            }
        }
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn test_crl_distribution_point_with_crl_issuer() {
        let der = /* bytes of ../tests/crl_distrib_point/with_crl_issuer.der */ b"0\x82\x01\xd30\x82\x01x\xa0\x03\x02\x01\x02\x02\x14\x11\xa9\xe5\x8e\xa9\x18r\xe5\x01wXv@\xd5k%\x13(r\
            n0\n\
            \x06\x08*\x86H\xce=\x04\x03\x020G1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x180\
            \x16\x06\x03U\x04\n\
            \x0c\x0fwith_crl_issuer0\x1e\x17\x0d861223015911Z\x17\x0d861223020011Z0G1+0)\x06\x03U\x04\x03\x0c\"c\
            rl-distrib-point-test.example.com1\x180\x16\x06\x03U\x04\n\
            \x0c\x0fwith_crl_issuer0Y0\x13\x06\x07*\x86H\xce=\x02\x01\x06\x08*\x86H\xce=\x03\x01\x07\x03B\x00\x04\
            A \xd9\xee\x94`XNO\x9a\xd0\x9b\x1b\xadS\xe1xD\xbf\"\x04\xd2V/%\x13~\xb4\xf5F\x1c\"\xe7\xf1JhY\xf1\xa6\
            \xd4\x80\x05\x87L\xea@\xe9\xdf\xdd\xd7\xc9\x11\x1e\\\x9b\xbe\\OG\xd1\x82>H\xfd\xa3B0@0>\x06\x03U\x1d\
            \x1f\x0470503\xa21\xa4/0-1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03I\x000F\x02!\x00\xd0\xee\x8e\xfcg\xbe_(\xca\xec\xa5\xee.\x0e\x96k\
            \xf7\x15.\xb2\x9b\xc4\xf2\xd8\xc5&v\xabW5Eb\x02!\x00\xe5\xee\xb9\xb7aV\x8a\x99\xae\xf4\x16\x1c\xf8\xa2\
            f\x98\xd3\xa4P\xde\xff\xa6\xfc\xeb\xdf\x03\xa9\x1bU\x8d\x1d\x89";
        let cert =
            Cert::from_der(untrusted::Input::from(der)).expect("failed to parse certificate");

        // We expect to be able to parse the intermediate certificate's CRL distribution points.
        let crl_distribution_points = cert
            .crl_distribution_points()
            .expect("missing distribution points extension")
            .collect::<Result<Vec<_>, Error>>()
            .expect("failed to parse distribution points");

        // There should be one distribution point present.
        assert_eq!(crl_distribution_points.len(), 1);
        let crl_distribution_point = crl_distribution_points
            .first()
            .expect("missing distribution point");

        // The CRL issuer should be present, but not anything else.
        assert!(crl_distribution_point.crl_issuer.is_some());
        assert!(crl_distribution_point.distribution_point.is_none());
        assert!(crl_distribution_point.reasons.is_none());
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn test_crl_distribution_point_bad_der() {
        // Created w/
        //   ascii2der -i tests/crl_distrib_point/unknown_tag.der.txt -o tests/crl_distrib_point/unknown_tag.der
        let der = /* bytes of ../tests/crl_distrib_point/unknown_tag.der */ b"0\x82\x01\xbc0\x82\x01c\xa0\x03\x02\x01\x02\x02\x14y.\xb0\xfd\xb7}\xc8\xe8\xf4\x84\x88*\xe3\xfdo\x85\
            \x9f\x15\x03\x100\n\
            \x06\x08*\x86H\xce=\x04\x03\x020D1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x150\
            \x13\x06\x03U\x04\n\
            \x0c\x0cwith_reasons0\x1e\x17\x0d861223015911Z\x17\x0d861223020011Z0D1+0)\x06\x03U\x04\x03\x0c\"crl-\
            distrib-point-test.example.com1\x150\x13\x06\x03U\x04\n\
            \x0c\x0cwith_reasons0Y0\x13\x06\x07*\x86H\xce=\x02\x01\x06\x08*\x86H\xce=\x03\x01\x07\x03B\x00\x04\xe1\
            \xb9.\xeah\xad\x8c\x89D\x83\xe1\xbc\xfd\xa4X\xc4\xeb\x16\xb6L\xcfE\xfba\xab\xb5G\xbb\xdf{\x92&l\xf4X\
            ok],\xc2K\x8aa\xc5'\x9f\xc2\xf3\xc5\x9d\xb8\xbe\xc3\x13\xcfR\xa8[\xb48\xc3\xf8L\xf7\xa33010/\x06\x03\
            U\x1d\x1f\x04(0&0$\xa0\x1e\xa0\x1c\x86\x1ahttp://example.com/crl.der\x84\x02\x04P0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03G\x000D\x02 \x02\x96\xeb\xa3.\x15^\xbe \xd1\xb1\xc0\x92\xc0\xe6f\x97\
            \x19T\xe7\x13\xee\xab>r?\x15\xad3\x14\x92\xb9\x02 p\x17\xab\xb3\xfc\xdc\x1a\xbd\xbe\x1c8\x97\xe7mI\x01\
            >SA_\xd2\x13\xf4\x8d\xf8@\x18\xc9\xe0\xee\x98^";
        let cert =
            Cert::from_der(untrusted::Input::from(der)).expect("failed to parse certificate");

        // We expect there to be a distribution point extension, but parsing it should fail
        // due to the unknown tag in the SEQUENCE.
        let result = cert
            .crl_distribution_points()
            .expect("missing distribution points extension")
            .collect::<Result<Vec<_>, Error>>();
        assert!(matches!(result, Err(Error::BadDer)));
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn test_crl_distribution_point_only_reasons() {
        // Created w/
        //   ascii2der -i tests/crl_distrib_point/only_reasons.der.txt -o tests/crl_distrib_point/only_reasons.der
        let der = /* bytes of ../tests/crl_distrib_point/only_reasons.der */ b"0\x82\x01\x9c0\x82\x01C\xa0\x03\x02\x01\x02\x02\x14y.\xb0\xfd\xb7}\xc8\xe8\xf4\x84\x88*\xe3\xfdo\x85\
            \x9f\x15\x03\x100\n\
            \x06\x08*\x86H\xce=\x04\x03\x020D1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x150\
            \x13\x06\x03U\x04\n\
            \x0c\x0cwith_reasons0\x1e\x17\x0d861223015911Z\x17\x0d861223020011Z0D1+0)\x06\x03U\x04\x03\x0c\"crl-\
            distrib-point-test.example.com1\x150\x13\x06\x03U\x04\n\
            \x0c\x0cwith_reasons0Y0\x13\x06\x07*\x86H\xce=\x02\x01\x06\x08*\x86H\xce=\x03\x01\x07\x03B\x00\x04\xe1\
            \xb9.\xeah\xad\x8c\x89D\x83\xe1\xbc\xfd\xa4X\xc4\xeb\x16\xb6L\xcfE\xfba\xab\xb5G\xbb\xdf{\x92&l\xf4X\
            ok],\xc2K\x8aa\xc5'\x9f\xc2\xf3\xc5\x9d\xb8\xbe\xc3\x13\xcfR\xa8[\xb48\xc3\xf8L\xf7\xa3\x130\x110\x0f\
            \x06\x03U\x1d\x1f\x04\x080\x060\x04\x81\x02\x04P0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03G\x000D\x02 \x02\x96\xeb\xa3.\x15^\xbe \xd1\xb1\xc0\x92\xc0\xe6f\x97\
            \x19T\xe7\x13\xee\xab>r?\x15\xad3\x14\x92\xb9\x02 p\x17\xab\xb3\xfc\xdc\x1a\xbd\xbe\x1c8\x97\xe7mI\x01\
            >SA_\xd2\x13\xf4\x8d\xf8@\x18\xc9\xe0\xee\x98^";
        let cert =
            Cert::from_der(untrusted::Input::from(der)).expect("failed to parse certificate");

        // We expect there to be a distribution point extension, but parsing it should fail
        // because no distribution points or cRLIssuer are set in the SEQUENCE, just reason codes.
        let result = cert
            .crl_distribution_points()
            .expect("missing distribution points extension")
            .collect::<Result<Vec<_>, Error>>();
        assert!(matches!(result, Err(Error::MalformedExtensions)));
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn test_crl_distribution_point_name_relative_to_issuer() {
        let der = /* bytes of ../tests/crl_distrib_point/dp_name_relative_to_issuer.der */ b"0\x82\x01\xcc0\x82\x01s\xa0\x03\x02\x01\x02\x02\x14b\xfa6b?\x8f<\x1b5\xe6\x16R\xbc\xec\xe2aN\xfc\xdf\
            \x160\n\
            \x06\x08*\x86H\xce=\x04\x03\x020R1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1#0!\x06\
            \x03U\x04\n\
            \x0c\x1adp_name_relative_to_issuer0\x1e\x17\x0d861223015911Z\x17\x0d861223020011Z0R1+0)\x06\x03U\x04\
            \x03\x0c\"crl-distrib-point-test.example.com1#0!\x06\x03U\x04\n\
            \x0c\x1adp_name_relative_to_issuer0Y0\x13\x06\x07*\x86H\xce=\x02\x01\x06\x08*\x86H\xce=\x03\x01\x07\x03\
            B\x00\x04A \xd9\xee\x94`XNO\x9a\xd0\x9b\x1b\xadS\xe1xD\xbf\"\x04\xd2V/%\x13~\xb4\xf5F\x1c\"\xe7\xf1J\
            hY\xf1\xa6\xd4\x80\x05\x87L\xea@\xe9\xdf\xdd\xd7\xc9\x11\x1e\\\x9b\xbe\\OG\xd1\x82>H\xfd\xa3'0%0#\x06\
            \x03U\x1d\x1f\x04\x1c0\x1a0\x18\xa0\x16\xa1\x140\x12\x06\x03U\x04\x03\x0c\x0bexample.com0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03G\x000D\x02 |\xe2\xdf|Q\xda\xea\xe8\x16\xbf\xf7|Q/g\xc5\x01\xa6+\x99\
            w<_\x8f\xee-A\x0dj\xf2\xa2X\x02 n?\x99\xf1\xf7\xc2\xf3\xd4n\xeb\x9eCY\xabo6t\xe0{xUv\x07\x98\xedr(t@\
            R\xd5N";
        let cert =
            Cert::from_der(untrusted::Input::from(der)).expect("failed to parse certificate");

        // We expect to be able to parse the intermediate certificate's CRL distribution points.
        let crl_distribution_points = cert
            .crl_distribution_points()
            .expect("missing distribution points extension")
            .collect::<Result<Vec<_>, Error>>()
            .expect("failed to parse distribution points");

        // There should be one distribution point present.
        assert_eq!(crl_distribution_points.len(), 1);
        let crl_distribution_point = crl_distribution_points
            .first()
            .expect("missing distribution point");

        assert!(crl_distribution_point.crl_issuer.is_none());
        assert!(crl_distribution_point.reasons.is_none());

        // We should be able to parse the distribution point name.
        let distribution_point_name = crl_distribution_point
            .names()
            .expect("failed to parse distribution point names")
            .expect("missing distribution point name");

        // We expect the distribution point name to be a name relative to the CRL issuer.
        assert!(matches!(
            distribution_point_name,
            DistributionPointName::NameRelativeToCrlIssuer
        ));
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn test_crl_distribution_point_unknown_name_tag() {
        // Created w/
        //   ascii2der -i tests/crl_distrib_point/unknown_dp_name_tag.der.txt > tests/crl_distrib_point/unknown_dp_name_tag.der
        let der = /* bytes of ../tests/crl_distrib_point/unknown_dp_name_tag.der */ b"0\x82\x01\xb50\x82\x01[\xa0\x03\x02\x01\x02\x02\x14J1\x83\x83\xd8_\xcb\x01V\xf0n,k\x9fu\xdb\xcc\xa8\x93\
            p0\n\
            \x06\x08*\x86H\xce=\x04\x03\x020D1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x150\
            \x13\x06\x03U\x04\n\
            \x0c\x0cwith_reasons0\x1e\x17\x0d861223015911Z\x17\x0d861223020011Z0D1+0)\x06\x03U\x04\x03\x0c\"crl-\
            distrib-point-test.example.com1\x150\x13\x06\x03U\x04\n\
            \x0c\x0cwith_reasons0Y0\x13\x06\x07*\x86H\xce=\x02\x01\x06\x08*\x86H\xce=\x03\x01\x07\x03B\x00\x04\x98\
            3:\x0ba\xbb\xb1&\xbc\xb1?\x9f8.\xa1\x15\xa0~\x87\xce\x0d\xa5\xb7\x9eX\xde\xa9\x81\x7f\xb8\x1eT\x93\x1c\
            \x9f\x1f\x13\xb9\xfa\x15\xae,^/\x1bc\xa5\x92`\xca\x90\xfe\xd2\x83\xc1Y\xa6\xc2;\xce'J\x1e&\xa3+0)0'\x06\
            \x03U\x1d\x1f\x04 0\x1e0\x1c\xa0\x1a\xa4\x180\x16\x06\x03U\x04\x03\x0c\x0fcryptography.io0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02 \x16\xf9\xb5\x7f\xfe\x9aDt\xeea\xa2\xdcH\x1e0H\xc7\x0c\
            \xdb\xce\"\xb1\xe1\x12\xa4\xb6Ae{\x0e*\x7f\x02!\x00\xc8\xc9)U\xdc\x85\xfct\x1a\x9e\x80\xce1Ce\xb34\x85\
            \xe5\xad\xd1RX\xfax\xad\x8a\x9b\x0d\xc01\"";
        let cert =
            Cert::from_der(untrusted::Input::from(der)).expect("failed to parse certificate");

        // We expect to be able to parse the intermediate certificate's CRL distribution points.
        let crl_distribution_points = cert
            .crl_distribution_points()
            .expect("missing distribution points extension")
            .collect::<Result<Vec<_>, Error>>()
            .expect("failed to parse distribution points");

        // There should be one distribution point present.
        assert_eq!(crl_distribution_points.len(), 1);
        let crl_distribution_point = crl_distribution_points
            .first()
            .expect("missing distribution point");

        // Parsing the distribution point names should fail due to the unknown name tag.
        let result = crl_distribution_point.names();
        assert!(matches!(result, Err(Error::BadDer)))
    }

    #[test]
    #[cfg(feature = "alloc")]
    fn test_crl_distribution_point_multiple() {
        let der = /* bytes of ../tests/crl_distrib_point/multiple_distribution_points.der */ b"0\x82\x02\x1d0\x82\x01\xc3\xa0\x03\x02\x01\x02\x02\x14'\xec\xe2\xdf\x18%\xc2\xae\xac\x95\xaa\x8f\xcc\
            J>s\xd7\xb7\x0f\x140\n\
            \x06\x08*\x86H\xce=\x04\x03\x020T1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1%0#\x06\
            \x03U\x04\n\
            \x0c\x1cmultiple_distribution_points0\x1e\x17\x0d861223015911Z\x17\x0d861223020011Z0T1+0)\x06\x03U\x04\
            \x03\x0c\"crl-distrib-point-test.example.com1%0#\x06\x03U\x04\n\
            \x0c\x1cmultiple_distribution_points0Y0\x13\x06\x07*\x86H\xce=\x02\x01\x06\x08*\x86H\xce=\x03\x01\x07\
            \x03B\x00\x04A \xd9\xee\x94`XNO\x9a\xd0\x9b\x1b\xadS\xe1xD\xbf\"\x04\xd2V/%\x13~\xb4\xf5F\x1c\"\xe7\xf1\
            JhY\xf1\xa6\xd4\x80\x05\x87L\xea@\xe9\xdf\xdd\xd7\xc9\x11\x1e\\\x9b\xbe\\OG\xd1\x82>H\xfd\xa3s0q0o\x06\
            \x03U\x1d\x1f\x04h0f0\"\xa0 \xa0\x1e\x86\x1chttp://example.com/crl.1.der0@\xa0>\xa0<\x86\x1chttp://e\
            xample.com/crl.2.der\x86\x1chttp://example.com/crl.3.der0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02!\x00\x9fF3F\x84$b\xcfa]\xfd\x95>\x99\xc5\xf4S\x13\xa7\
            Z3A\x9f\xf4\xb0\x82\x80\xb7\xd8\x8eT#\x02 qe\x7fA\x02\"'\xee\xcf\x13^1\xb0\xd2E\xd5\xb1Z,l\x18\xb5$\xad\
            \xe6\x01\xb5\xe1R\xebL\xac";
        let cert =
            Cert::from_der(untrusted::Input::from(der)).expect("failed to parse certificate");

        // We expect to be able to parse the intermediate certificate's CRL distribution points.
        let crl_distribution_points = cert
            .crl_distribution_points()
            .expect("missing distribution points extension")
            .collect::<Result<Vec<_>, Error>>()
            .expect("failed to parse distribution points");

        // There should be two distribution points present.
        let (point_a, point_b) = (
            crl_distribution_points
                .first()
                .expect("missing first distribution point"),
            crl_distribution_points
                .get(1)
                .expect("missing second distribution point"),
        );

        fn get_names<'a>(
            point: &'a CrlDistributionPoint<'a>,
        ) -> impl Iterator<Item = Result<GeneralName<'a>, Error>> {
            match point
                .names()
                .expect("failed to parse distribution point names")
                .expect("missing distribution point name")
            {
                DistributionPointName::NameRelativeToCrlIssuer => {
                    panic!("unexpected relative name")
                }
                DistributionPointName::FullName(names) => names,
            }
        }

        fn uri_bytes<'a>(name: &'a GeneralName<'a>) -> &'a [u8] {
            match name {
                GeneralName::UniformResourceIdentifier(uri) => uri.as_slice_less_safe(),
                _ => panic!("unexpected name type"),
            }
        }

        // We expect to find three URIs across the two distribution points.
        let expected_names = [
            "http://example.com/crl.1.der".as_bytes(),
            "http://example.com/crl.2.der".as_bytes(),
            "http://example.com/crl.3.der".as_bytes(),
        ];
        let all_names = get_names(point_a)
            .chain(get_names(point_b))
            .collect::<Result<Vec<_>, Error>>()
            .expect("failed to parse names");

        assert_eq!(
            all_names.iter().map(uri_bytes).collect::<Vec<_>>(),
            expected_names
        );
    }
}
