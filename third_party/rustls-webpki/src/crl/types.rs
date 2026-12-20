#[cfg(feature = "alloc")]
use alloc::collections::BTreeMap;
#[cfg(feature = "alloc")]
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::fmt::Debug;

use pki_types::{SignatureVerificationAlgorithm, UnixTime};

use crate::cert::lenient_certificate_serial_number;
use crate::crl::crl_signature_err;
use crate::der::{self, CONSTRUCTED, CONTEXT_SPECIFIC, DerIterator, FromDer, Tag};
use crate::error::{DerTypeId, Error};
use crate::public_values_eq;
#[cfg(feature = "alloc")]
use crate::signed_data::OwnedSignedData;
use crate::signed_data::SignedData;
use crate::subject_name::GeneralName;
use crate::verify_cert::{Budget, PathNode, Role};
use crate::x509::{
    DistributionPointName, Extension, UnknownExtensionPolicy, remember_extension,
    set_extension_once,
};

/// A RFC 5280[^1] profile Certificate Revocation List (CRL).
///
/// May be either an owned, or a borrowed representation.
///
/// [^1]: <https://www.rfc-editor.org/rfc/rfc5280#section-5>
#[derive(Debug, Hash)]
pub enum CertRevocationList<'a> {
    /// An owned representation of a CRL.
    #[cfg(feature = "alloc")]
    Owned(OwnedCertRevocationList),
    /// A borrowed representation of a CRL.
    Borrowed(BorrowedCertRevocationList<'a>),
}

#[cfg(feature = "alloc")]
impl From<OwnedCertRevocationList> for CertRevocationList<'_> {
    fn from(crl: OwnedCertRevocationList) -> Self {
        Self::Owned(crl)
    }
}

impl<'a> From<BorrowedCertRevocationList<'a>> for CertRevocationList<'a> {
    fn from(crl: BorrowedCertRevocationList<'a>) -> Self {
        Self::Borrowed(crl)
    }
}

impl CertRevocationList<'_> {
    /// Return the DER encoded issuer of the CRL.
    pub fn issuer(&self) -> &[u8] {
        match self {
            #[cfg(feature = "alloc")]
            CertRevocationList::Owned(crl) => crl.issuer.as_ref(),
            CertRevocationList::Borrowed(crl) => crl.issuer.as_slice_less_safe(),
        }
    }

    /// Return the DER encoded issuing distribution point of the CRL, if any.
    pub fn issuing_distribution_point(&self) -> Option<&[u8]> {
        match self {
            #[cfg(feature = "alloc")]
            CertRevocationList::Owned(crl) => crl.issuing_distribution_point.as_deref(),
            CertRevocationList::Borrowed(crl) => crl
                .issuing_distribution_point
                .map(|idp| idp.as_slice_less_safe()),
        }
    }

    /// Try to find a revoked certificate in the CRL by DER encoded serial number. This
    /// may yield an error if the CRL has malformed revoked certificates.
    pub fn find_serial(&self, serial: &[u8]) -> Result<Option<BorrowedRevokedCert<'_>>, Error> {
        match self {
            #[cfg(feature = "alloc")]
            CertRevocationList::Owned(crl) => crl.find_serial(serial),
            CertRevocationList::Borrowed(crl) => crl.find_serial(serial),
        }
    }

    /// Returns true if the CRL can be considered authoritative for the given certificate.
    ///
    /// A CRL is considered authoritative for a certificate when:
    ///   * The certificate issuer matches the CRL issuer and,
    ///     * The certificate has no CRL distribution points, and the CRL has no issuing distribution
    ///       point extension.
    ///     * Or, the certificate has no CRL distribution points, but the CRL has an issuing
    ///       distribution point extension with a scope that includes the certificate.
    ///     * Or, the certificate has CRL distribution points, and the CRL has an issuing
    ///       distribution point extension with a scope that includes the certificate, and at least
    ///       one distribution point full name is a URI type general name that can also be found in
    ///       the CRL issuing distribution point full name general name sequence.
    ///     * Or, the certificate has CRL distribution points, and the CRL has no issuing
    ///       distribution point extension.
    ///
    /// In all other circumstances the CRL is not considered authoritative.
    pub(crate) fn authoritative(&self, path: &PathNode<'_>) -> bool {
        // In all cases we require that the authoritative CRL have the same issuer
        // as the certificate. Recall we do not support indirect CRLs.
        if self.issuer() != path.cert.issuer() {
            return false;
        }

        let crl_idp = match self.issuing_distribution_point() {
            // If the CRL has an issuing distribution point, parse it so we can consider its scope
            // and compare against the cert CRL distribution points, if present.
            Some(crl_idp) => {
                match IssuingDistributionPoint::from_der(untrusted::Input::from(crl_idp)) {
                    Ok(crl_idp) => crl_idp,
                    Err(_) => return false, // Note: shouldn't happen - we verify IDP at CRL-load.
                }
            }
            // If the CRL has no issuing distribution point we assume the CRL scope
            // to be "everything" and consider the CRL authoritative for the cert based on the
            // issuer matching. We do not need to consider the certificate's CRL distribution point
            // extension (see also https://github.com/rustls/webpki/issues/228).
            None => return true,
        };

        crl_idp.authoritative_for(path)
    }

    /// Verify the CRL signature using the issuer certificate and a list of supported signature
    /// verification algorithms, consuming signature operations from the [`Budget`].
    pub(crate) fn verify_signature(
        &self,
        supported_sig_algs: &[&dyn SignatureVerificationAlgorithm],
        issuer_spki: untrusted::Input<'_>,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        match self {
            #[cfg(feature = "alloc")]
            CertRevocationList::Owned(crl) => crl.signed_data.borrow(),
            CertRevocationList::Borrowed(crl) => SignedData {
                data: crl.signed_data.data,
                algorithm: crl.signed_data.algorithm,
                signature: crl.signed_data.signature,
            },
        }
        .verify(supported_sig_algs, issuer_spki, budget)
        .map_err(crl_signature_err)
    }

    /// Checks `time` against the CRL `thisUpdate` and `nextUpdate` fields.
    pub(crate) fn check_expiration(&self, time: UnixTime) -> Result<(), Error> {
        let (this_update, next_update) = match self {
            #[cfg(feature = "alloc")]
            CertRevocationList::Owned(crl) => (crl.this_update, crl.next_update),
            CertRevocationList::Borrowed(crl) => (crl.this_update, crl.next_update),
        };

        if time < this_update {
            return Err(Error::CrlNotValidYet { time, this_update });
        }

        if time >= next_update {
            return Err(Error::CrlExpired { time, next_update });
        }

        Ok(())
    }

    pub(crate) fn crl_number(&self) -> CrlNumber<'_> {
        match self {
            #[cfg(feature = "alloc")]
            CertRevocationList::Owned(crl) => CrlNumber {
                value: &crl.crl_number,
            },
            CertRevocationList::Borrowed(crl) => CrlNumber {
                value: crl.crl_number.as_slice_less_safe(),
            },
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct CrlNumber<'a> {
    /// Parsed nonnegative INTEGER bytes.
    /// It has no DER sign padding, and no unnecessary leading zeroes.
    value: &'a [u8],
}

impl PartialOrd for CrlNumber<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(
            self.value
                .len()
                .cmp(&other.value.len())
                .then_with(|| self.value.cmp(other.value)),
        )
    }
}

/// Owned representation of a RFC 5280[^1] profile Certificate Revocation List (CRL).
///
/// [^1]: <https://www.rfc-editor.org/rfc/rfc5280#section-5>
#[cfg(feature = "alloc")]
#[derive(Debug, Clone, Hash)]
pub struct OwnedCertRevocationList {
    /// A map of the revoked certificates contained in the CRL, keyed by the DER encoding
    /// of the revoked cert's serial number.
    revoked_certs: BTreeMap<Vec<u8>, OwnedRevokedCert>,

    issuer: Vec<u8>,

    issuing_distribution_point: Option<Vec<u8>>,

    signed_data: OwnedSignedData,

    this_update: UnixTime,

    next_update: UnixTime,

    crl_number: Vec<u8>,
}

#[cfg(feature = "alloc")]
impl OwnedCertRevocationList {
    /// Try to parse the given bytes as a RFC 5280[^1] profile Certificate Revocation List (CRL).
    ///
    /// Webpki does not support:
    ///   * CRL versions other than version 2.
    ///   * CRLs missing the next update field.
    ///   * CRLs missing certificate revocation list extensions.
    ///   * Delta CRLs.
    ///   * CRLs larger than (2^32)-1 bytes in size.
    ///
    /// See [BorrowedCertRevocationList::from_der] for more details.
    ///
    /// [^1]: <https://www.rfc-editor.org/rfc/rfc5280#section-5>
    pub fn from_der(crl_der: &[u8]) -> Result<Self, Error> {
        BorrowedCertRevocationList::from_der(crl_der)?.to_owned()
    }

    fn find_serial(&self, serial: &[u8]) -> Result<Option<BorrowedRevokedCert<'_>>, Error> {
        // note: this is infallible for the owned representation because we process all
        // revoked certificates at the time of construction to build the `revoked_certs` map,
        // returning any encountered errors at that time.
        Ok(self
            .revoked_certs
            .get(serial)
            .map(|owned_revoked_cert| owned_revoked_cert.borrow()))
    }
}

/// Borrowed representation of a RFC 5280[^1] profile Certificate Revocation List (CRL).
///
/// [^1]: <https://www.rfc-editor.org/rfc/rfc5280#section-5>
#[derive(Debug)]
pub struct BorrowedCertRevocationList<'a> {
    /// A `SignedData` structure that can be passed to `verify_signed_data`.
    signed_data: SignedData<'a>,

    /// Identifies the entity that has signed and issued this
    /// CRL.
    issuer: untrusted::Input<'a>,

    /// An optional CRL extension that identifies the CRL distribution point and scope for the CRL.
    issuing_distribution_point: Option<untrusted::Input<'a>>,

    /// List of certificates revoked by the issuer in this CRL.
    revoked_certs: untrusted::Input<'a>,

    this_update: UnixTime,

    next_update: UnixTime,

    crl_number: untrusted::Input<'a>,
}

impl<'a> BorrowedCertRevocationList<'a> {
    /// Try to parse the given bytes as a RFC 5280[^1] profile Certificate Revocation List (CRL).
    ///
    /// Webpki does not support:
    ///   * CRL versions other than version 2.
    ///   * CRLs missing the next update field.
    ///   * CRLs missing certificate revocation list extensions.
    ///   * Delta CRLs.
    ///   * CRLs larger than (2^32)-1 bytes in size.
    ///
    /// [^1]: <https://www.rfc-editor.org/rfc/rfc5280#section-5>
    pub fn from_der(crl_der: &'a [u8]) -> Result<Self, Error> {
        der::read_all(untrusted::Input::from(crl_der))
    }

    /// Convert the CRL to an [`OwnedCertRevocationList`]. This may error if any of the revoked
    /// certificates in the CRL are malformed or contain unsupported features.
    #[cfg(feature = "alloc")]
    pub fn to_owned(&self) -> Result<OwnedCertRevocationList, Error> {
        // Parse and collect the CRL's revoked cert entries, ensuring there are no errors. With
        // the full set in-hand, create a lookup map by serial number for fast revocation checking.
        let revoked_certs = self
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .map(|revoked_cert| (revoked_cert.serial_number.to_vec(), revoked_cert.to_owned()))
            .collect::<BTreeMap<_, _>>();

        Ok(OwnedCertRevocationList {
            signed_data: self.signed_data.to_owned(),
            issuer: self.issuer.as_slice_less_safe().to_vec(),
            issuing_distribution_point: self
                .issuing_distribution_point
                .map(|idp| idp.as_slice_less_safe().to_vec()),
            revoked_certs,
            this_update: self.this_update,
            next_update: self.next_update,
            crl_number: self.crl_number.as_slice_less_safe().to_vec(),
        })
    }

    fn remember_extension(&mut self, extension: &Extension<'a>) -> Result<(), Error> {
        use crate::x509::ExtensionOid::*;

        remember_extension(extension, UnknownExtensionPolicy::default(), |id| {
            match id {
                // id-ce-cRLNumber 2.5.29.20 - RFC 5280 §5.2.3
                Standard(20) => {
                    // Duplicate cRLNumber extensions are invalid.
                    if !self.crl_number.is_empty() {
                        return Err(Error::ExtensionValueInvalid);
                    }

                    // RFC 5280 §5.2.3:
                    //   CRL verifiers MUST be able to handle CRLNumber values
                    //   up to 20 octets.  Conforming CRL issuers MUST NOT use CRLNumber
                    //   values longer than 20 octets.
                    //
                    self.crl_number = extension.value.read_all(Error::InvalidCrlNumber, |der| {
                        let crl_number =
                            der::nonnegative_integer(der).map_err(|_| Error::InvalidCrlNumber)?;
                        if crl_number.len() <= 20 {
                            Ok(crl_number)
                        } else {
                            Err(Error::InvalidCrlNumber)
                        }
                    })?;

                    Ok(())
                }

                // id-ce-deltaCRLIndicator 2.5.29.27 - RFC 5280 §5.2.4
                // We explicitly do not support delta CRLs.
                Standard(27) => Err(Error::UnsupportedDeltaCrl),

                // id-ce-issuingDistributionPoint 2.5.29.28 - RFC 5280 §5.2.5
                // We recognize the extension and retain its value for use.
                Standard(28) => {
                    set_extension_once(&mut self.issuing_distribution_point, || Ok(extension.value))
                }

                // id-ce-authorityKeyIdentifier 2.5.29.35 - RFC 5280 §5.2.1, §4.2.1.1
                // We recognize the extension but don't retain its value for use.
                Standard(35) => Ok(()),

                // Unsupported extension
                _ => extension.unsupported(UnknownExtensionPolicy::default()),
            }
        })
    }

    fn find_serial(&self, serial: &[u8]) -> Result<Option<BorrowedRevokedCert<'_>>, Error> {
        for revoked_cert_result in self {
            let revoked_cert = revoked_cert_result?;
            if revoked_cert.serial_number.eq(serial) {
                return Ok(Some(revoked_cert));
            }
        }

        Ok(None)
    }
}

impl<'a> FromDer<'a> for BorrowedCertRevocationList<'a> {
    /// Try to parse the given bytes as a RFC 5280[^1] profile Certificate Revocation List (CRL).
    ///
    /// Webpki does not support:
    ///   * CRL versions other than version 2.
    ///   * CRLs missing the next update field.
    ///   * CRLs missing certificate revocation list extensions.
    ///   * Delta CRLs.
    ///   * CRLs larger than (2^32)-1 bytes in size.
    ///
    /// [^1]: <https://www.rfc-editor.org/rfc/rfc5280#section-5>
    fn from_der(reader: &mut untrusted::Reader<'a>) -> Result<Self, Error> {
        let (tbs_cert_list, signed_data) = der::nested_limited(
            reader,
            Tag::Sequence,
            Error::TrailingData(Self::TYPE_ID),
            |signed_der| SignedData::from_der(signed_der, der::MAX_DER_SIZE),
            der::MAX_DER_SIZE,
        )?;

        let crl = tbs_cert_list.read_all(Error::BadDer, |tbs_cert_list| {
            // RFC 5280 §5.1.2.1:
            //   This optional field describes the version of the encoded CRL.  When
            //   extensions are used, as required by this profile, this field MUST be
            //   present and MUST specify version 2 (the integer value is 1).
            // RFC 5280 §5.2:
            //   Conforming CRL issuers are REQUIRED to include the authority key
            //   identifier (Section 5.2.1) and the CRL number (Section 5.2.3)
            //   extensions in all CRLs issued.
            // As a result of the above we parse this as a required section, not OPTIONAL.
            // NOTE: Encoded value of version 2 is 1.
            if u8::from_der(tbs_cert_list)? != 1 {
                return Err(Error::UnsupportedCrlVersion);
            }

            // RFC 5280 §5.1.2.2:
            //   This field MUST contain the same algorithm identifier as the
            //   signatureAlgorithm field in the sequence CertificateList
            let signature = der::expect_tag(tbs_cert_list, Tag::Sequence)?;
            if !public_values_eq(signature, signed_data.algorithm) {
                return Err(Error::SignatureAlgorithmMismatch);
            }

            // RFC 5280 §5.1.2.3:
            //   The issuer field MUST contain a non-empty X.500 distinguished name (DN).
            let issuer = der::expect_tag(tbs_cert_list, Tag::Sequence)?;

            // RFC 5280 §5.1.2.4:
            //    This field indicates the issue date of this CRL.  thisUpdate may be
            //    encoded as UTCTime or GeneralizedTime.
            // We do not presently enforce the correct choice of UTCTime or GeneralizedTime based on
            // whether the date is post 2050.
            let this_update = UnixTime::from_der(tbs_cert_list)?;

            // While OPTIONAL in the ASN.1 module, RFC 5280 §5.1.2.5 says:
            //   Conforming CRL issuers MUST include the nextUpdate field in all CRLs.
            // We do not presently enforce the correct choice of UTCTime or GeneralizedTime based on
            // whether the date is post 2050.
            let next_update = UnixTime::from_der(tbs_cert_list)?;

            // RFC 5280 §5.1.2.6:
            //   When there are no revoked certificates, the revoked certificates list
            //   MUST be absent
            // TODO(@cpu): Do we care to support empty CRLs if we don't support delta CRLs?
            let revoked_certs = if tbs_cert_list.peek(Tag::Sequence.into()) {
                der::expect_tag_and_get_value_limited(
                    tbs_cert_list,
                    Tag::Sequence,
                    der::MAX_DER_SIZE,
                )?
            } else {
                untrusted::Input::from(&[])
            };

            let mut crl = BorrowedCertRevocationList {
                signed_data,
                issuer,
                revoked_certs,
                issuing_distribution_point: None,
                this_update,
                next_update,
                crl_number: untrusted::Input::from(&[]),
            };

            // RFC 5280 §5.1.2.7:
            //   This field may only appear if the version is 2 (Section 5.1.2.1).  If
            //   present, this field is a sequence of one or more CRL extensions.
            // RFC 5280 §5.2:
            //   Conforming CRL issuers are REQUIRED to include the authority key
            //   identifier (Section 5.2.1) and the CRL number (Section 5.2.3)
            //   extensions in all CRLs issued.
            // As a result of the above we parse this as a required section, not OPTIONAL.
            der::nested(
                tbs_cert_list,
                Tag::ContextSpecificConstructed0,
                Error::MalformedExtensions,
                |tagged| {
                    der::nested_of_mut(
                        tagged,
                        Tag::Sequence,
                        Tag::Sequence,
                        Error::TrailingData(DerTypeId::CertRevocationListExtension),
                        false,
                        |extension| {
                            // RFC 5280 §5.2:
                            //   If a CRL contains a critical extension
                            //   that the application cannot process, then the application MUST NOT
                            //   use that CRL to determine the status of certificates.  However,
                            //   applications may ignore unrecognized non-critical extensions.
                            crl.remember_extension(&Extension::from_der(extension)?)
                        },
                    )
                },
            )?;

            // From RFC 5280, Section 5.2.3:
            //    CRL issuers conforming to this profile MUST include this extension in all
            //    CRLs and MUST mark this extension as non-critical.
            if crl.crl_number.is_empty() {
                return Err(Error::MissingCrlNumber);
            }

            Ok(crl)
        })?;

        // If an issuing distribution point extension is present, parse it up-front to validate
        // that it only uses well-formed and supported features.
        if let Some(der) = crl.issuing_distribution_point {
            IssuingDistributionPoint::from_der(der)?;
        }

        Ok(crl)
    }

    const TYPE_ID: DerTypeId = DerTypeId::CertRevocationList;
}

impl<'a> IntoIterator for &'a BorrowedCertRevocationList<'a> {
    type Item = Result<BorrowedRevokedCert<'a>, Error>;
    type IntoIter = DerIterator<'a, BorrowedRevokedCert<'a>>;

    fn into_iter(self) -> Self::IntoIter {
        DerIterator::new(self.revoked_certs)
    }
}

impl core::hash::Hash for BorrowedCertRevocationList<'_> {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        let Self {
            signed_data,
            issuer,
            issuing_distribution_point,
            revoked_certs,
            this_update,
            next_update,
            crl_number,
        } = self;
        signed_data.hash(state);
        issuer.as_slice_less_safe().hash(state);
        issuing_distribution_point
            .map(|i| i.as_slice_less_safe())
            .hash(state);
        revoked_certs.as_slice_less_safe().hash(state);
        this_update.hash(state);
        next_update.hash(state);
        crl_number.as_slice_less_safe().hash(state);
    }
}

pub(crate) struct IssuingDistributionPoint<'a> {
    distribution_point: Option<untrusted::Input<'a>>,
    pub(crate) only_contains_user_certs: bool,
    pub(crate) only_contains_ca_certs: bool,
    pub(crate) only_some_reasons: Option<der::BitStringFlags<'a>>,
    pub(crate) indirect_crl: bool,
    pub(crate) only_contains_attribute_certs: bool,
}

impl<'a> IssuingDistributionPoint<'a> {
    pub(crate) fn from_der(der: untrusted::Input<'a>) -> Result<Self, Error> {
        const DISTRIBUTION_POINT_TAG: u8 = CONTEXT_SPECIFIC | CONSTRUCTED;
        const ONLY_CONTAINS_USER_CERTS_TAG: u8 = CONTEXT_SPECIFIC | 1;
        const ONLY_CONTAINS_CA_CERTS_TAG: u8 = CONTEXT_SPECIFIC | 2;
        const ONLY_CONTAINS_SOME_REASONS_TAG: u8 = CONTEXT_SPECIFIC | 3;
        const INDIRECT_CRL_TAG: u8 = CONTEXT_SPECIFIC | 4;
        const ONLY_CONTAINS_ATTRIBUTE_CERTS_TAG: u8 = CONTEXT_SPECIFIC | 5;

        let mut result = IssuingDistributionPoint {
            distribution_point: None,
            only_contains_user_certs: false,
            only_contains_ca_certs: false,
            only_some_reasons: None,
            indirect_crl: false,
            only_contains_attribute_certs: false,
        };

        // Note: we can't use der::optional_boolean here because the distribution point
        //       booleans are context specific primitives and der::optional_boolean expects
        //       to unwrap a Tag::Boolean constructed value.
        fn decode_bool(value: untrusted::Input<'_>) -> Result<bool, Error> {
            let mut reader = untrusted::Reader::new(value);
            let value = reader.read_byte().map_err(der::end_of_input_err)?;
            if !reader.at_end() {
                return Err(Error::BadDer);
            }
            match value {
                0xFF => Ok(true),
                0x00 => Ok(false), // non-conformant explicit encoding allowed for compat.
                _ => Err(Error::BadDer),
            }
        }

        // RFC 5280 §5.2.5:
        der::nested(
            &mut untrusted::Reader::new(der),
            Tag::Sequence,
            Error::TrailingData(DerTypeId::IssuingDistributionPoint),
            |der| {
                while !der.at_end() {
                    let (tag, value) = der::read_tag_and_get_value(der)?;
                    match tag {
                        DISTRIBUTION_POINT_TAG => {
                            set_extension_once(&mut result.distribution_point, || Ok(value))?
                        }
                        ONLY_CONTAINS_USER_CERTS_TAG => {
                            result.only_contains_user_certs = decode_bool(value)?
                        }
                        ONLY_CONTAINS_CA_CERTS_TAG => {
                            result.only_contains_ca_certs = decode_bool(value)?
                        }
                        ONLY_CONTAINS_SOME_REASONS_TAG => {
                            set_extension_once(&mut result.only_some_reasons, || {
                                der::bit_string_flags(value)
                            })?
                        }
                        INDIRECT_CRL_TAG => result.indirect_crl = decode_bool(value)?,
                        ONLY_CONTAINS_ATTRIBUTE_CERTS_TAG => {
                            result.only_contains_attribute_certs = decode_bool(value)?
                        }
                        _ => return Err(Error::BadDer),
                    }
                }

                Ok(())
            },
        )?;

        // RFC 5280 §5.2.5:
        //   Conforming CRLs issuers MUST set the onlyContainsAttributeCerts boolean to FALSE.
        if result.only_contains_attribute_certs {
            return Err(Error::MalformedExtensions);
        }

        // We don't support indirect CRLs.
        if result.indirect_crl {
            return Err(Error::UnsupportedIndirectCrl);
        }

        // We don't support CRLs partitioned by revocation reason.
        if result.only_some_reasons.is_some() {
            return Err(Error::UnsupportedRevocationReasonsPartitioning);
        }

        // We require a distribution point, and it must be a full name.
        use DistributionPointName::*;
        match result.names() {
            Ok(Some(FullName(_))) => Ok(result),
            Ok(Some(NameRelativeToCrlIssuer)) | Ok(None) => {
                Err(Error::UnsupportedCrlIssuingDistributionPoint)
            }
            Err(_) => Err(Error::MalformedExtensions),
        }
    }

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

    /// Returns true if the CRL can be considered authoritative for the given certificate. We make
    /// this determination using the certificate and CRL issuers, and the distribution point names
    /// that may be present in extensions found on both.
    ///
    /// We consider the CRL authoritative for the certificate if the CRL issuing distribution point
    /// has a scope that could include the cert and if the cert has CRL distribution points, that
    /// at least one CRL DP has a valid distribution point full name where one of the general names
    /// is a Uniform Resource Identifier (URI) general name that can also be found in the CRL
    /// issuing distribution point.
    ///
    /// We do not consider:
    /// * Distribution point names relative to an issuer.
    /// * General names of a type other than URI.
    /// * Malformed names or invalid IDP or CRL DP extensions.
    pub(crate) fn authoritative_for(&self, node: &PathNode<'a>) -> bool {
        assert!(!self.only_contains_attribute_certs); // We check this at time of parse.

        // Check that the scope of the CRL issuing distribution point could include the cert.
        if self.only_contains_ca_certs && node.role() != Role::Issuer
            || self.only_contains_user_certs && node.role() != Role::EndEntity
        {
            return false; // CRL scope excludes this cert's role.
        }

        let Some(cert_dps) = node.cert.crl_distribution_points() else {
            // If the certificate has no distribution points, then the CRL can be authoritative
            // based on the issuer matching and the scope including the cert.
            return true;
        };

        for cert_dp in cert_dps {
            let Ok(cert_dp) = cert_dp else {
                continue; // Malformed DP, try next cert DP.
            };

            // If the certificate CRL DP was for an indirect CRL, or a CRL
            // sharded by revocation reason, it can't match.
            if cert_dp.crl_issuer.is_some() || cert_dp.reasons.is_some() {
                continue; // Indirect CRL or reason-partitioned DP, try next cert DP.
            }

            let Ok(Some(DistributionPointName::FullName(dp_general_names))) = cert_dp.names()
            else {
                continue; // No full names or malformed, try next cert DP.
            };

            // At least one URI type name in the IDP full names must match a URI type name in the
            // DP full names.
            for dp_name in dp_general_names {
                let dp_uri = match dp_name {
                    Ok(GeneralName::UniformResourceIdentifier(dp_uri)) => dp_uri,
                    Ok(_) => continue,  // Not a URI type name, skip.
                    Err(_) => continue, // Malformed general name, try next name.
                };

                let Ok(Some(DistributionPointName::FullName(idp_general_names))) = self.names()
                else {
                    return false; // IDP has no full names or is malformed.
                };

                for idp_name in idp_general_names.flatten() {
                    match idp_name {
                        GeneralName::UniformResourceIdentifier(idp_uri)
                            if dp_uri.as_slice_less_safe() == idp_uri.as_slice_less_safe() =>
                        {
                            return true; // DP URI matches IDP URI.
                        }
                        _ => continue, // Not a matching URI, try next IDP name.
                    }
                }
            }
        }

        false
    }
}

/// Owned representation of a RFC 5280[^1] profile Certificate Revocation List (CRL) revoked
/// certificate entry.
///
/// Only available when the "alloc" feature is enabled.
///
/// [^1]: <https://www.rfc-editor.org/rfc/rfc5280#section-5>
#[cfg(feature = "alloc")]
#[derive(Clone, Debug, Hash)]
pub struct OwnedRevokedCert {
    /// Serial number of the revoked certificate.
    pub serial_number: Vec<u8>,

    /// The date at which the CA processed the revocation.
    pub revocation_date: UnixTime,

    /// Identifies the reason for the certificate revocation. When absent, the revocation reason
    /// is assumed to be RevocationReason::Unspecified. For consistency with other extensions
    /// and to ensure only one revocation reason extension may be present we maintain this field
    /// as optional instead of defaulting to unspecified.
    pub reason_code: Option<RevocationReason>,

    /// Provides the date on which it is known or suspected that the private key was compromised or
    /// that the certificate otherwise became invalid. This date may be earlier than the revocation
    /// date which is the date at which the CA processed the revocation.
    pub invalidity_date: Option<UnixTime>,
}

#[cfg(feature = "alloc")]
impl OwnedRevokedCert {
    /// Convert the owned representation of this revoked cert to a borrowed version.
    pub fn borrow(&self) -> BorrowedRevokedCert<'_> {
        BorrowedRevokedCert {
            serial_number: &self.serial_number,
            revocation_date: self.revocation_date,
            reason_code: self.reason_code,
            invalidity_date: self.invalidity_date,
        }
    }
}

/// Borrowed representation of a RFC 5280[^1] profile Certificate Revocation List (CRL) revoked
/// certificate entry.
///
/// [^1]: <https://www.rfc-editor.org/rfc/rfc5280#section-5>
#[derive(Debug)]
pub struct BorrowedRevokedCert<'a> {
    /// Serial number of the revoked certificate.
    pub serial_number: &'a [u8],

    /// The date at which the CA processed the revocation.
    pub revocation_date: UnixTime,

    /// Identifies the reason for the certificate revocation. When absent, the revocation reason
    /// is assumed to be RevocationReason::Unspecified. For consistency with other extensions
    /// and to ensure only one revocation reason extension may be present we maintain this field
    /// as optional instead of defaulting to unspecified.
    pub reason_code: Option<RevocationReason>,

    /// Provides the date on which it is known or suspected that the private key was compromised or
    /// that the certificate otherwise became invalid. This date may be earlier than the revocation
    /// date which is the date at which the CA processed the revocation.
    pub invalidity_date: Option<UnixTime>,
}

impl<'a> BorrowedRevokedCert<'a> {
    /// Construct an owned representation of the revoked certificate.
    #[cfg(feature = "alloc")]
    pub fn to_owned(&self) -> OwnedRevokedCert {
        OwnedRevokedCert {
            serial_number: self.serial_number.to_vec(),
            revocation_date: self.revocation_date,
            reason_code: self.reason_code,
            invalidity_date: self.invalidity_date,
        }
    }

    fn remember_extension(&mut self, extension: &Extension<'a>) -> Result<(), Error> {
        use crate::x509::ExtensionOid::*;

        remember_extension(extension, UnknownExtensionPolicy::default(), |id| {
            match id {
                // id-ce-cRLReasons 2.5.29.21 - RFC 5280 §5.3.1.
                Standard(21) => {
                    set_extension_once(&mut self.reason_code, || der::read_all(extension.value))
                }

                // id-ce-invalidityDate 2.5.29.24 - RFC 5280 §5.3.2.
                Standard(24) => set_extension_once(&mut self.invalidity_date, || {
                    extension.value.read_all(Error::BadDer, UnixTime::from_der)
                }),

                // id-ce-certificateIssuer 2.5.29.29 - RFC 5280 §5.3.3.
                //   This CRL entry extension identifies the certificate issuer associated
                //   with an entry in an indirect CRL, that is, a CRL that has the
                //   indirectCRL indicator set in its issuing distribution point
                //   extension.
                // We choose not to support indirect CRLs and so turn this into a more specific
                // error rather than simply letting it fail as an unsupported critical extension.
                Standard(29) => Err(Error::UnsupportedIndirectCrl),

                // Unsupported extension
                _ => extension.unsupported(UnknownExtensionPolicy::default()),
            }
        })
    }
}

impl<'a> FromDer<'a> for BorrowedRevokedCert<'a> {
    fn from_der(reader: &mut untrusted::Reader<'a>) -> Result<Self, Error> {
        der::nested(
            reader,
            Tag::Sequence,
            Error::TrailingData(DerTypeId::RevokedCertEntry),
            |der| {
                // RFC 5280 §4.1.2.2:
                //    Certificate users MUST be able to handle serialNumber values up to 20 octets.
                //    Conforming CAs MUST NOT use serialNumber values longer than 20 octets.
                //
                //    Note: Non-conforming CAs may issue certificates with serial numbers
                //    that are negative or zero.  Certificate users SHOULD be prepared to
                //    gracefully handle such certificates.
                // Like the handling in cert.rs we choose to be lenient here, not enforcing the length
                // of a CRL revoked certificate's serial number is less than 20 octets in encoded form.
                let serial_number = lenient_certificate_serial_number(der)
                    .map_err(|_| Error::InvalidSerialNumber)?
                    .as_slice_less_safe();

                let revocation_date = UnixTime::from_der(der)?;

                let mut revoked_cert = BorrowedRevokedCert {
                    serial_number,
                    revocation_date,
                    reason_code: None,
                    invalidity_date: None,
                };

                // RFC 5280 §5.3:
                //   Support for the CRL entry extensions defined in this specification is
                //   optional for conforming CRL issuers and applications.  However, CRL
                //   issuers SHOULD include reason codes (Section 5.3.1) and invalidity
                //   dates (Section 5.3.2) whenever this information is available.
                if der.at_end() {
                    return Ok(revoked_cert);
                }

                // It would be convenient to use der::nested_of_mut here to unpack a SEQUENCE of one or
                // more SEQUENCEs, however CAs have been mis-encoding the absence of extensions as an
                // empty SEQUENCE so we must be tolerant of that.
                let ext_seq = der::expect_tag(der, Tag::Sequence)?;
                if ext_seq.is_empty() {
                    return Ok(revoked_cert);
                }

                let mut reader = untrusted::Reader::new(ext_seq);
                loop {
                    der::nested(
                        &mut reader,
                        Tag::Sequence,
                        Error::TrailingData(DerTypeId::RevokedCertificateExtension),
                        |ext_der| {
                            // RFC 5280 §5.3:
                            //   If a CRL contains a critical CRL entry extension that the application cannot
                            //   process, then the application MUST NOT use that CRL to determine the
                            //   status of any certificates.  However, applications may ignore
                            //   unrecognized non-critical CRL entry extensions.
                            revoked_cert.remember_extension(&Extension::from_der(ext_der)?)
                        },
                    )?;
                    if reader.at_end() {
                        break;
                    }
                }

                Ok(revoked_cert)
            },
        )
    }

    const TYPE_ID: DerTypeId = DerTypeId::RevokedCertificate;
}

/// Identifies the reason a certificate was revoked.
/// See [RFC 5280 §5.3.1][1]
///
/// [1]: <https://www.rfc-editor.org/rfc/rfc5280#section-5.3.1>
#[derive(Debug, Clone, Copy, Hash, Eq, PartialEq)]
#[expect(missing_docs)] // Not much to add above the code name.
pub enum RevocationReason {
    /// Unspecified should not be used, and is instead assumed by the absence of a RevocationReason
    /// extension.
    Unspecified = 0,
    KeyCompromise = 1,
    CaCompromise = 2,
    AffiliationChanged = 3,
    Superseded = 4,
    CessationOfOperation = 5,
    CertificateHold = 6,
    // 7 is not used.
    /// RemoveFromCrl only appears in delta CRLs that are unsupported.
    RemoveFromCrl = 8,
    PrivilegeWithdrawn = 9,
    AaCompromise = 10,
}

impl RevocationReason {
    /// Return an iterator over all possible [RevocationReason] variants.
    pub fn iter() -> impl Iterator<Item = Self> {
        use RevocationReason::*;
        [
            Unspecified,
            KeyCompromise,
            CaCompromise,
            AffiliationChanged,
            Superseded,
            CessationOfOperation,
            CertificateHold,
            RemoveFromCrl,
            PrivilegeWithdrawn,
            AaCompromise,
        ]
        .into_iter()
    }
}

impl<'a> FromDer<'a> for RevocationReason {
    // RFC 5280 §5.3.1.
    fn from_der(reader: &mut untrusted::Reader<'a>) -> Result<Self, Error> {
        let input = der::expect_tag(reader, Tag::Enum)?;
        Self::try_from(input.read_all(Error::BadDer, |reason| {
            reason.read_byte().map_err(|_| Error::BadDer)
        })?)
    }

    const TYPE_ID: DerTypeId = DerTypeId::RevocationReason;
}

impl TryFrom<u8> for RevocationReason {
    type Error = Error;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        // See https://www.rfc-editor.org/rfc/rfc5280#section-5.3.1
        match value {
            0 => Ok(Self::Unspecified),
            1 => Ok(Self::KeyCompromise),
            2 => Ok(Self::CaCompromise),
            3 => Ok(Self::AffiliationChanged),
            4 => Ok(Self::Superseded),
            5 => Ok(Self::CessationOfOperation),
            6 => Ok(Self::CertificateHold),
            // 7 is not used.
            8 => Ok(Self::RemoveFromCrl),
            9 => Ok(Self::PrivilegeWithdrawn),
            10 => Ok(Self::AaCompromise),
            _ => Err(Error::UnsupportedRevocationReason),
        }
    }
}

#[cfg(feature = "alloc")]
#[cfg(test)]
mod tests {
    use core::hash::{Hash, Hasher};
    use core::time::Duration;
    use std::collections::hash_map::DefaultHasher;
    use std::println;

    use pki_types::CertificateDer;

    use super::*;
    use crate::cert::Cert;
    use crate::end_entity::EndEntityCert;
    use crate::verify_cert::PartialPath;

    #[test]
    fn parse_issuing_distribution_point_ext() {
        let crl = /* bytes of ../../tests/crls/crl.idp.valid.der */ b"0\x82\x03.0\x82\x02\x16\x02\x01\x010\x0d\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x0b\x05\x000[1\x0b0\x09\x06\
            \x03U\x04\x06\x13\x02PA1$0\"\x06\x03U\x04\n\
            \x0c\x1bTrustCor Systems S. de R.L.1&0$\x06\x03U\x04\x03\x0c\x1dTrustCor DV SSL CA - G2 - RSA\x17\x0d\
            230421132515Z\x17\x0d230425132514Z0\x82\x01\x120+\x02\x0cK\x1aD\n\
            \xb7\xd7\x9cg\x9a\xdf\x11\x00\x17\x0d220519141521Z0\x0c0\n\
            \x06\x03U\x1d\x15\x04\x03\n\
            \x01\x030+\x02\x0cU)\xa0t\xab\xaf$\x06\xd1\x85\xc1\x00\x17\x0d220611121807Z0\x0c0\n\
            \x06\x03U\x1d\x15\x04\x03\n\
            \x01\x030,\x02\x0d\x00\xe4\x8f\"';\"i\xbewl\xb0\x00\x17\x0d220601161710Z0\x0c0\n\
            \x06\x03U\x1d\x15\x04\x03\n\
            \x01\x030,\x02\x0d\x00\xf7i8\xb0\x14\xdb\xe0\x17\x1e\xb2\x8d\x00\x17\x0d220430004306Z0\x0c0\n\
            \x06\x03U\x1d\x15\x04\x03\n\
            \x01\x030,\x02\x0d\x00\xd0\x08\x9b0\xc8\x9f\xdf\xc6\xd9\xda^\x00\x17\x0d220807125515Z0\x0c0\n\
            \x06\x03U\x1d\x15\x04\x03\n\
            \x01\x030,\x02\x0d\x00\xde\n\
            =\xc1\x81\x1d)\xfd\x1eYK\x00\x17\x0d220522074846Z0\x0c0\n\
            \x06\x03U\x1d\x15\x04\x03\n\
            \x01\x03\xa0q0o0\x1f\x06\x03U\x1d#\x04\x180\x16\x80\x14\x12\xec\x1e\x9c\xb4\xff\xc3$\x17\x8b\x9e\xf0\
            \xbcp\xd5\x1e/`tW0\x0b\x06\x03U\x1d\x14\x04\x04\x02\x02\x0c\xab0?\x06\x03U\x1d\x1c\x01\x01\xff\x0450\
            3\xa01\xa0/\x86-http://crl.trustcor.ca/sub/dv-ssl-rsa-s-0.crl0\x0d\x06\x09*\x86H\x86\xf7\x0d\x01\x01\
            \x0b\x05\x00\x03\x82\x01\x01\x00\x9a\x0b\xb7\xe5\xe4\xc3\x84Ez\xbe\xa0h\x9b\xf2\xf3he\xad#i\x8fP\x10\
            \xa3]}\xf4\xa6L\xfd\x02\xee`\x08\xcfD\xd7l#\xf2qr\xbe\x05\x95\x0e\xd9\x14%F\xad\xcb\xaeYd}\x8d\xb8O\xd3\
            \xd0\xbc\xc3\x8b\xe4\xf0\xa8K\xe6\xf12\xd7\x1f\xa5:X\x85\x0ex\xb6\xc0e\xb8\xb4\x7f2]\x9c\x9b\x99P\xdc\
            ax,idY\x15zD\xd9\xc7s[+\x00\xe6\x9eF%\xd6\xcfb\x85\xe3\xebY\x84i \\\x83\xc8\x07v\x18\xf6\x0c\xfaY\x07\
            \\\x80\xc4\xc4?,\xf9\xf5\xb6\xd6\xdf\xfb\xff\xca\x81\x9d!\xbc\x0e\x11&5\xc1Y.\x94\xda\xbeAU\xae/\xf8\
            \x8e\xf8)\x92\x84\"R\xab\x9a\x8ajP\x18\xa0\xde\xcc\xe7[\xac\x83\x02\x90{\x18U\xe0\xa8P\x03*\x8c/\xe9\
            \x07i(\x1b\xb1\xec\x9c\xed|%@\xd5\xe8th\x06\xac9\x1e\xc8\x99\x0bB]\xeb$\x1c\xfb\x85E\x0c\x1a\xc0\x12\
            t/]\x83\xf2P\xe3\xe8\xe6\x05\xdf\x8f\xd5e\x02S\xe8#\xf9 \xddo\x15\x85";
        let crl = BorrowedCertRevocationList::from_der(&crl[..]).unwrap();

        // We should be able to parse the issuing distribution point extension.
        let crl_issuing_dp = crl
            .issuing_distribution_point
            .expect("missing crl distribution point DER");

        {
            // We should also be able to find the distribution point extensions bytes from
            // an owned representation of the CRL.
            let owned_crl = crl.to_owned().unwrap();
            assert!(owned_crl.issuing_distribution_point.is_some());
        }

        let crl_issuing_dp = IssuingDistributionPoint::from_der(untrusted::Input::from(
            crl_issuing_dp.as_slice_less_safe(),
        ))
        .expect("failed to parse issuing distribution point DER");

        // We don't expect any of the bool fields to have been set true.
        assert!(!crl_issuing_dp.only_contains_user_certs);
        assert!(!crl_issuing_dp.only_contains_ca_certs);
        assert!(!crl_issuing_dp.indirect_crl);

        // Since the issuing distribution point doesn't specify the optional onlySomeReasons field,
        // we shouldn't find that it was parsed.
        assert!(crl_issuing_dp.only_some_reasons.is_none());

        // We should find the expected URI distribution point name.
        let dp_name = crl_issuing_dp
            .names()
            .expect("failed to parse distribution point names")
            .expect("missing distribution point name");
        let uri = match dp_name {
            DistributionPointName::NameRelativeToCrlIssuer => {
                panic!("unexpected relative dp name")
            }
            DistributionPointName::FullName(general_names) => {
                general_names.map(|general_name| match general_name {
                    Ok(GeneralName::UniformResourceIdentifier(uri)) => uri.as_slice_less_safe(),
                    _ => panic!("unexpected general name type"),
                })
            }
        }
        .collect::<Vec<_>>();
        let expected = &["http://crl.trustcor.ca/sub/dv-ssl-rsa-s-0.crl".as_bytes()];
        assert_eq!(uri, expected);
    }

    #[test]
    fn test_issuing_distribution_point_only_user_certs() {
        let crl = /* bytes of ../../tests/crls/crl.idp.only_user_certs.der */ b"0\x82\x01$0\x81\xcc\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x020G1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x180\
            \x16\x06\x03U\x04\n\
            \x0c\x0fonly_user_certs\x17\x0d861223015911Z\x17\x0d861223020011Z\xa0T0R0\x1d\x06\x03U\x1d\x14\x04\x16\
            \x02\x14~!k\xf5>\x1d\x80L;\x98\x8d\xa2\xd5MSAd\x19\xa1\x9401\x06\x03U\x1d\x1c\x01\x01\xff\x04'0%\xa0\
            \x20\xa0\x1e\x86\x1chttp://example.com/crl.1.der\x81\x01\xff0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03G\x000D\x02 \x0b\x1d\xc8\xc6\xaet\xb3\x92a\xb2H`\"i\xe9\x1cK\xda\xad\
            Q\xae\xe6 Qm-\xaeq\x16\xb5cW\x02 w\xd8\x0c\xcaK\x87\xa7[Z1\xa4\x99\x05\x1e)\xff\xe4\x0du\xe4vpd!\x1f\
            \xe4\xab\xaa\xc8\x12B\xea";
        let crl = BorrowedCertRevocationList::from_der(&crl[..]).unwrap();

        // We should be able to parse the issuing distribution point extension.
        let crl_issuing_dp = crl
            .issuing_distribution_point
            .expect("missing crl distribution point DER");
        let crl_issuing_dp = IssuingDistributionPoint::from_der(crl_issuing_dp)
            .expect("failed to parse issuing distribution point DER");

        // We should find the expected bool state.
        assert!(crl_issuing_dp.only_contains_user_certs);

        // The IDP shouldn't be considered authoritative for a CA Cert.
        let ee = CertificateDer::from(
            &/* bytes of ../../tests/client_auth_revocation/no_crl_ku_chain.ee.der */ b"0\x82\x02N0\x82\x01\xf5\xa0\x03\x02\x01\x02\x02\x14AyFx\xd0!]\x0e\xc6\xae),d{\x0f\xd8\xde\x8d\x8c\xd7\
                0\n\
                \x06\x08*\x86H\xce=\x04\x03\x020=1\x1b0\x19\x06\x03U\x04\x03\x0c\x12issuer.example.com1\x1e0\x1c\x06\
                \x03U\x04\n\
                \x0c\x15int.a.no_crl_ku_chain0\x1e\x17\x0d861223015911Z\x17\x0d861223020011Z051\x190\x17\x06\x03U\x04\
                \x03\x0c\x10test.example.com1\x180\x16\x06\x03U\x04\n\
                \x0c\x0fno_crl_ku_chain0\x82\x01\"0\x0d\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x01\x05\x00\x03\x82\x01\x0f\
                \x000\x82\x01\n\
                \x02\x82\x01\x01\x00\xdb\xfc\x92.\xc3\xccJ\xa8\x1a\xc8\xc2\xe1\xa3uS\xd0\xbcp\xe5#\x03n\x18~\xde\xab\
                g\x8f\xf0\xc1%\xfd\x82\xc3\x9f\x81m\xdb;6l\xff\xe3\xcawA\"6\xd52\xe4P\x16\xb9\xc1\xe3\xecx6k\xd6=\x86\
                =\x1c\n\
                \xd7\x8a\xc5$\x17\x1cu#\\Gk\xa2z9K\xe8\xf1\xfc\x03\xb3\x84n\xb1i\x08!<\xf0\x00\"\xb3\x1c\xbe\x8b\x8a\
                \xe66{/\xa9z\xf7\xe8\xad\n\
                ]\xc9S-H\xf5\x88\xe8\xa4\xc9\x93\x90\xc9\xe2D<\xe3\x92:\x9d\x1f\xc4|*}\x80\xca\xd4\xa8\xf8v\x12\x08U\
                \xfa\xb1\xd5\xa7\x878u\x13\xf4\x1b\x05cr!\xddur\x05\xb5\x09m&\x16n\xd6\xe1X\xa3}\xc3\x9f\x0e/\xeet\x9a\
                ;\x103\xd8(\xa9\x0fu\xe3\xaclpw\xc9\xabwntfdA\x19\xa5\x88\x08DYI\xa8\xb8c1\xdf\xcbc\x10\x18\xa5M\xaf\
                2\x11\xeeDrM|\x15\x0d\xec_\xe0\x1b\xfc\x12b \x99\x9d\xe6sl[\xc1\xc5\x7f6\x99\xff\xb6\xdd\x90cS\xab\x02\
                \x03\x01\x00\x01\xa3\x100\x0e0\x0c\x06\x03U\x1d\x13\x01\x01\xff\x04\x020\x000\n\
                \x06\x08*\x86H\xce=\x04\x03\x02\x03G\x000D\x02 b\xdaF\x98\x07H\x8e\xef\x16UD{\xfd\xae\xd7\xad\x99\xe1\
                [I0xK6\xa0\x84\xa1\xb7\x98\x09*s\x02 \x1f\x81\xf9\xce\xba0&/\x0d\x09r\xc9\x17\x9e\n\
                \x1f\xaeT\xad\xe4\xd4\xa6\xc8\xc8v\x0ey5.\x06\xe8\xdb"[..],
        );
        let ee = EndEntityCert::try_from(&ee).unwrap();
        let ca = /* bytes of ../../tests/client_auth_revocation/no_crl_ku_chain.int.a.ca.der */ b"0\x82\x01\x9f0\x82\x01E\xa0\x03\x02\x01\x02\x02\x14\x04\xd6!\x1eQ\xc1\xcd\x15\xf2\xe09\xee\xdf\x09 \x0b\
            0\xbe\x1840\n\
            \x06\x08*\x86H\xce=\x04\x03\x020=1\x1b0\x19\x06\x03U\x04\x03\x0c\x12issuer.example.com1\x1e0\x1c\x06\
            \x03U\x04\n\
            \x0c\x15int.b.no_crl_ku_chain0\x1e\x17\x0d861223015911Z\x17\x0d861223020011Z0=1\x1b0\x19\x06\x03U\x04\
            \x03\x0c\x12issuer.example.com1\x1e0\x1c\x06\x03U\x04\n\
            \x0c\x15int.a.no_crl_ku_chain0Y0\x13\x06\x07*\x86H\xce=\x02\x01\x06\x08*\x86H\xce=\x03\x01\x07\x03B\x00\
            \x045i\xa4s(:\"|\xf3\xb4\x94u-\x13Mc\x94NGC:\xf5\xd2\x8a\x1a\xfd\x84\xaf b\xeb\xe6\xb2\x9f\xcc9o\xc4\
            j\x0e\xc5\xac~\xd9Y\x02\xbb\xa8K#\xd7\xd9\x9a\xb8(\xba\xe9\x0b\xcdZ\xcaJ#\xc0\xa3#0!0\x0f\x06\x03U\x1d\
            \x13\x01\x01\xff\x04\x050\x03\x01\x01\xff0\x0e\x06\x03U\x1d\x0f\x01\x01\xff\x04\x04\x03\x02\x02\x840\
            \n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02 J\x93\xf6x\xc6\x08\xeb\x1en^\xdbi\x19g\xd4k\x18\xdf\xa4\
            N^b\x0b2\xea\xb7\x1d\x8e-\xc5\x1e\xc5\x02!\x00\xd5`\xda\x06\x86ShF\xb1\x08$\x14\xee\x99mr\x9b<\x13\x17\
            \xdc\x88\x09q\n\
            \xc9\xac)\x15#)]";
        let ca = Cert::from_der(untrusted::Input::from(&ca[..])).unwrap();

        let mut path = PartialPath::new(&ee);
        path.push(ca).unwrap();

        assert!(!crl_issuing_dp.authoritative_for(&path.node()));
    }

    #[test]
    fn test_issuing_distribution_point_only_ca_certs() {
        let crl = /* bytes of ../../tests/crls/crl.idp.only_ca_certs.der */ b"0\x82\x01#0\x81\xca\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x020E1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x160\
            \x14\x06\x03U\x04\n\
            \x0c\x0donly_ca_certs\x17\x0d861223015911Z\x17\x0d861223020011Z\xa0T0R0\x1d\x06\x03U\x1d\x14\x04\x16\
            \x02\x14=\xb9&\xc6n\x97G\xdbY\xfb\x97\xe6\x86\x97'!\x95\xf8\x95\x0601\x06\x03U\x1d\x1c\x01\x01\xff\x04\
            '0%\xa0 \xa0\x1e\x86\x1chttp://example.com/crl.1.der\x82\x01\xff0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02 Z3\xcb^L\xd5\xb2y5\xcb\x1b\x83\xb7\x06,L\x18@\xe6\x9f\
            \xfc\xf9\x05\xbb8n\xe4\x91v\xed\xc6#\x02!\x00\xfc\x964\xe4\xf4\x1aV\x83\x05\xa5\x87\xfb\xa2\xc1\x1es\
            \x91\xc0\xb0\xa1\x19\x9b\x02\x1dT\x0c\xc6\xa2\xa5\x04\xbb\x9c";
        let crl = BorrowedCertRevocationList::from_der(&crl[..]).unwrap();

        // We should be able to parse the issuing distribution point extension.
        let crl_issuing_dp = crl
            .issuing_distribution_point
            .expect("missing crl distribution point DER");
        let crl_issuing_dp = IssuingDistributionPoint::from_der(crl_issuing_dp)
            .expect("failed to parse issuing distribution point DER");

        // We should find the expected bool state.
        assert!(crl_issuing_dp.only_contains_ca_certs);

        // The IDP shouldn't be considered authoritative for an EE Cert.
        let ee = CertificateDer::from(
            &/* bytes of ../../tests/client_auth_revocation/no_crl_ku_chain.ee.der */ b"0\x82\x02N0\x82\x01\xf5\xa0\x03\x02\x01\x02\x02\x14AyFx\xd0!]\x0e\xc6\xae),d{\x0f\xd8\xde\x8d\x8c\xd7\
                0\n\
                \x06\x08*\x86H\xce=\x04\x03\x020=1\x1b0\x19\x06\x03U\x04\x03\x0c\x12issuer.example.com1\x1e0\x1c\x06\
                \x03U\x04\n\
                \x0c\x15int.a.no_crl_ku_chain0\x1e\x17\x0d861223015911Z\x17\x0d861223020011Z051\x190\x17\x06\x03U\x04\
                \x03\x0c\x10test.example.com1\x180\x16\x06\x03U\x04\n\
                \x0c\x0fno_crl_ku_chain0\x82\x01\"0\x0d\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x01\x05\x00\x03\x82\x01\x0f\
                \x000\x82\x01\n\
                \x02\x82\x01\x01\x00\xdb\xfc\x92.\xc3\xccJ\xa8\x1a\xc8\xc2\xe1\xa3uS\xd0\xbcp\xe5#\x03n\x18~\xde\xab\
                g\x8f\xf0\xc1%\xfd\x82\xc3\x9f\x81m\xdb;6l\xff\xe3\xcawA\"6\xd52\xe4P\x16\xb9\xc1\xe3\xecx6k\xd6=\x86\
                =\x1c\n\
                \xd7\x8a\xc5$\x17\x1cu#\\Gk\xa2z9K\xe8\xf1\xfc\x03\xb3\x84n\xb1i\x08!<\xf0\x00\"\xb3\x1c\xbe\x8b\x8a\
                \xe66{/\xa9z\xf7\xe8\xad\n\
                ]\xc9S-H\xf5\x88\xe8\xa4\xc9\x93\x90\xc9\xe2D<\xe3\x92:\x9d\x1f\xc4|*}\x80\xca\xd4\xa8\xf8v\x12\x08U\
                \xfa\xb1\xd5\xa7\x878u\x13\xf4\x1b\x05cr!\xddur\x05\xb5\x09m&\x16n\xd6\xe1X\xa3}\xc3\x9f\x0e/\xeet\x9a\
                ;\x103\xd8(\xa9\x0fu\xe3\xaclpw\xc9\xabwntfdA\x19\xa5\x88\x08DYI\xa8\xb8c1\xdf\xcbc\x10\x18\xa5M\xaf\
                2\x11\xeeDrM|\x15\x0d\xec_\xe0\x1b\xfc\x12b \x99\x9d\xe6sl[\xc1\xc5\x7f6\x99\xff\xb6\xdd\x90cS\xab\x02\
                \x03\x01\x00\x01\xa3\x100\x0e0\x0c\x06\x03U\x1d\x13\x01\x01\xff\x04\x020\x000\n\
                \x06\x08*\x86H\xce=\x04\x03\x02\x03G\x000D\x02 b\xdaF\x98\x07H\x8e\xef\x16UD{\xfd\xae\xd7\xad\x99\xe1\
                [I0xK6\xa0\x84\xa1\xb7\x98\x09*s\x02 \x1f\x81\xf9\xce\xba0&/\x0d\x09r\xc9\x17\x9e\n\
                \x1f\xaeT\xad\xe4\xd4\xa6\xc8\xc8v\x0ey5.\x06\xe8\xdb"[..],
        );
        let ee = EndEntityCert::try_from(&ee).unwrap();
        let path = PartialPath::new(&ee);

        assert!(!crl_issuing_dp.authoritative_for(&path.node()));
    }

    #[test]
    fn test_issuing_distribution_point_indirect() {
        let crl = /* bytes of ../../tests/crls/crl.idp.indirect_crl.der */ b"0\x82\x01\"0\x81\xc9\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x020D1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x150\
            \x13\x06\x03U\x04\n\
            \x0c\x0cindirect_crl\x17\x0d861223015911Z\x17\x0d861223020011Z\xa0T0R0\x1d\x06\x03U\x1d\x14\x04\x16\x02\
            \x14]\x82\x9c\xff+\xeb8\x03n\xb1\xe4\x96>\x13\xa8\xf3W\xa51901\x06\x03U\x1d\x1c\x01\x01\xff\x04'0%\xa0\
            \x20\xa0\x1e\x86\x1chttp://example.com/crl.1.der\x84\x01\xff0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02!\x00\xe71\x91t\x04\x8a\x87\xb3\xb1\xf8>]\x880(N\xfc\x1f\
            \xb6\xf6\x17v\x8a\x1b\xed\x13\x00\xfflI8\xea\x02 F\x0fQW\x07V\x83\xe4g\x80nGXu\x0c\xbb?%6G\xfc\xc0\x87\
            n=\x9b\xfc'#\x9cI\xcb";
        // We should encounter an error parsing a CRL with an IDP extension that indicates it's an
        // indirect CRL.
        let result = BorrowedCertRevocationList::from_der(&crl[..]);
        assert!(matches!(result, Err(Error::UnsupportedIndirectCrl)));
    }

    #[test]
    fn test_issuing_distribution_only_attribute_certs() {
        let crl = /* bytes of ../../tests/crls/crl.idp.only_attribute_certs.der */ b"0\x82\x01)0\x81\xd1\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x020L1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x1d0\
            \x1b\x06\x03U\x04\n\
            \x0c\x14only_attribute_certs\x17\x0d861223015911Z\x17\x0d861223020011Z\xa0T0R0\x1d\x06\x03U\x1d\x14\x04\
            \x16\x02\x14p>\x9f\"\xf7\xcc\x00e)?\x9e\x0bc9/\xa2&\xd4\xee\xf001\x06\x03U\x1d\x1c\x01\x01\xff\x04'0\
            %\xa0 \xa0\x1e\x86\x1chttp://example.com/crl.1.der\x85\x01\xff0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03G\x000D\x02 \x1d\xce\x0e\x04\x8c\xa0\xb7~u\"\x0e\xa2\x14b,\xb8\x14\
            \xb7\xcc\x93\xd3\x10\xb3&\xba\x10T\x921~\xb8=\x02 g4\xd1\x7f\xaf\xd6\xaf\xf6*T^k\x91\x00%z\xcd\xd3`\xcb\
            \xb6b\xdb#\xe1q\xf6\xfc\xc0\xd87\xae";
        // We should find an error when we parse a CRL with an IDP extension that indicates it only
        // contains attribute certs.
        let result = BorrowedCertRevocationList::from_der(&crl[..]);
        assert!(matches!(result, Err(Error::MalformedExtensions)));
    }

    #[test]
    fn test_issuing_distribution_only_some_reasons() {
        let crl = /* bytes of ../../tests/crls/crl.idp.only_some_reasons.der */ b"0\x82\x01'0\x81\xcf\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x020I1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x1a0\
            \x18\x06\x03U\x04\n\
            \x0c\x11only_some_reasons\x17\x0d861223015911Z\x17\x0d861223020011Z\xa0U0S0\x1d\x06\x03U\x1d\x14\x04\
            \x16\x02\x14!c\x9a\x89\x06C\xfd'K\x09\xc6\xce*tp\xdd\x85U\xcfV02\x06\x03U\x1d\x1c\x01\x01\xff\x04(0&\
            \xa0 \xa0\x1e\x86\x1chttp://example.com/crl.1.der\x83\x02\x04P0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03G\x000D\x02 \x16M6\xbc\x9fs\x99\x97\xbd\xb3\x9d(0\x876 \xce\xb9M\xda\
            \xa7.~;\x8bH\xacCt\xd7n\xa1\x02 X\xf2\x9a\xa8\xaa\xec\\\xee\x07e_\xe6\x1b\xfb\xe6\x0c\xc4\xf0\xdd\x9c\
            \xa8\xa9 \x88\x9e\x0f\x04n\x8a\xda\xb2\x01";
        // We should encounter an error parsing a CRL with an IDP extension that indicates it's
        // partitioned by revocation reason.
        let result = BorrowedCertRevocationList::from_der(&crl[..]);
        assert!(matches!(
            result,
            Err(Error::UnsupportedRevocationReasonsPartitioning)
        ));
    }

    #[test]
    fn test_issuing_distribution_invalid_bool() {
        // Created w/
        //   ascii2der -i tests/crls/crl.idp.invalid.bool.der.txt -o tests/crls/crl.idp.invalid.bool.der
        let crl = /* bytes of ../../tests/crls/crl.idp.invalid.bool.der */ b"0\x82\x01\"0\x81\xca\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x020E1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x160\
            \x14\x06\x03U\x04\n\
            \x0c\x0donly_ca_certs\x17\x0d861223015911Z\x17\x0d861223020011Z\xa0T0R0\x1d\x06\x03U\x1d\x14\x04\x16\
            \x02\x14\x1a}\\W\xc1\xaa9\x92\x08\xf8\xe2A\x97\xden\xf96\x1a\xaf\x0701\x06\x03U\x1d\x1c\x01\x01\xff\x04\
            '0%\xa0 \xa0\x1e\x86\x1chttp://example.com/crl.1.der\x82\x01\xab0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03G\x000D\x02 j\xa6\x80\xa8\x80_9\x02T\x04d\xb9>K\xe1\xf4\xda\xa8\x18\
            \x20\xef\x92\xca\x86\x00aD:l\xb3~\x91\x02 2\x9f\x8f\xcf\x98\xfe\xe4Apz\xbfz\xa3\xf6\x86\x99\xff\\\xd4\
            \x8a\xb7\xc10\xab\x8d<\xdd.Z\xf0\xe6\xa3";
        // We should encounter an error parsing a CRL with an IDP extension with an invalid encoded boolean.
        let result = BorrowedCertRevocationList::from_der(&crl[..]);
        assert!(matches!(result, Err(Error::BadDer)))
    }

    #[test]
    fn test_issuing_distribution_explicit_false_bool() {
        // Created w/
        //   ascii2der -i tests/crls/crl.idp.explicit.false.bool.der.txt -o tests/crls/crl.idp.explicit.false.bool.der
        let crl = /* bytes of ../../tests/crls/crl.idp.explicit.false.bool.der */ b"0\x82\x01%0\x81\xcc\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x020G1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x180\
            \x16\x06\x03U\x04\n\
            \x0c\x0fonly_user_certs\x17\x0d861223015911Z\x17\x0d861223020011Z\xa0T0R0\x1d\x06\x03U\x1d\x14\x04\x16\
            \x02\x14a\x1ft\x03\x18zMP\xadd\xb1\xb1\x02\xe4*%\x06\xb2\x9ez01\x06\x03U\x1d\x1c\x01\x01\xff\x04'0%\xa0\
            \x20\xa0\x1e\x86\x1chttp://example.com/crl.1.der\x81\x01\x000\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02!\x00\xa0\xe6{f~\xd4g?>\x90*\xc3\xfa\xbd\x8b'\xe9w\xdb\
            \xb2\xea\xf7\x13b\xd1\xf6\x87\x9a1E\xd7\xc8\x02 \x10\xcd\xea\x16\xc5X\xab3F\x921\x84\xc4\xa6\xaf\x96\
            \x98\xde\xc9\xe9R\xd7#\xbc\xdb\x02\xbd\xb9\x1bi\xce\x11";
        let crl = BorrowedCertRevocationList::from_der(&crl[..]).unwrap();

        // We should be able to parse the issuing distribution point extension.
        let crl_issuing_dp = crl
            .issuing_distribution_point
            .expect("missing crl distribution point DER");
        assert!(IssuingDistributionPoint::from_der(crl_issuing_dp).is_ok());
    }

    #[test]
    fn test_issuing_distribution_unknown_tag() {
        // Created w/
        //   ascii2der -i tests/crls/crl.idp.unknown.tag.der.txt -o tests/crls/crl.idp.unknown.tag.der
        let crl = /* bytes of ../../tests/crls/crl.idp.unknown.tag.der */ b"0\x82\x01%0\x81\xcc\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x020G1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x180\
            \x16\x06\x03U\x04\n\
            \x0c\x0fonly_user_certs\x17\x0d861223015911Z\x17\x0d861223020011Z\xa0T0R0\x1d\x06\x03U\x1d\x14\x04\x16\
            \x02\x14a\x1ft\x03\x18zMP\xadd\xb1\xb1\x02\xe4*%\x06\xb2\x9ez01\x06\x03U\x1d\x1c\x01\x01\xff\x04'0%\xa0\
            \x20\xa0\x1e\x86\x1chttp://example.com/crl.1.der\x89\x01\xff0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02!\x00\xa0\xe6{f~\xd4g?>\x90*\xc3\xfa\xbd\x8b'\xe9w\xdb\
            \xb2\xea\xf7\x13b\xd1\xf6\x87\x9a1E\xd7\xc8\x02 \x10\xcd\xea\x16\xc5X\xab3F\x921\x84\xc4\xa6\xaf\x96\
            \x98\xde\xc9\xe9R\xd7#\xbc\xdb\x02\xbd\xb9\x1bi\xce\x11";
        // We should encounter an error parsing a CRL with an invalid IDP extension.
        let result = BorrowedCertRevocationList::from_der(&crl[..]);
        assert!(matches!(result, Err(Error::BadDer)));
    }

    #[test]
    fn test_issuing_distribution_invalid_name() {
        // Created w/
        //   ascii2der -i tests/crls/crl.idp.invalid.name.der.txt -o tests/crls/crl.idp.invalid.name.der
        let crl = /* bytes of ../../tests/crls/crl.idp.invalid.name.der */ b"0\x82\x01%0\x81\xcc\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x020G1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1\x180\
            \x16\x06\x03U\x04\n\
            \x0c\x0fonly_user_certs\x17\x0d861223015911Z\x17\x0d861223020011Z\xa0T0R0\x1d\x06\x03U\x1d\x14\x04\x16\
            \x02\x14a\x1ft\x03\x18zMP\xadd\xb1\xb1\x02\xe4*%\x06\xb2\x9ez01\x06\x03U\x1d\x1c\x01\x01\xff\x04'0%\xa0\
            \x20\xa8\x1e\x86\x1chttp://example.com/crl.1.der\x81\x01\xff0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02!\x00\xa0\xe6{f~\xd4g?>\x90*\xc3\xfa\xbd\x8b'\xe9w\xdb\
            \xb2\xea\xf7\x13b\xd1\xf6\x87\x9a1E\xd7\xc8\x02 \x10\xcd\xea\x16\xc5X\xab3F\x921\x84\xc4\xa6\xaf\x96\
            \x98\xde\xc9\xe9R\xd7#\xbc\xdb\x02\xbd\xb9\x1bi\xce\x11";

        // We should encounter an error parsing a CRL with an invalid issuing distribution point name.
        let result = BorrowedCertRevocationList::from_der(&crl[..]);
        assert!(matches!(result, Err(Error::MalformedExtensions)))
    }

    #[test]
    fn test_issuing_distribution_relative_name() {
        let crl = /* bytes of ../../tests/crls/crl.idp.name_relative_to_issuer.der */ b"0\x82\x01 0\x81\xc7\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x020O1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1 0\x1e\
            \x06\x03U\x04\n\
            \x0c\x17name_relative_to_issuer\x17\x0d861223015911Z\x17\x0d861223020011Z\xa0G0E0\x1d\x06\x03U\x1d\x14\
            \x04\x16\x02\x14\x1fs\x15\xfc\xec\xfc*U\x85\x0f\"\xf7\x93\xd7qi-D^d0$\x06\x03U\x1d\x1c\x01\x01\xff\x04\
            \x1a0\x18\xa0\x16\xa1\x140\x12\x06\x03U\x04\x03\x0c\x0bexample.com0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02!\x00\x9c\x04\xe9\xa4\xc7\x03F\xe3P\x89\x07\xf7\xde\xa3\
            n\xdd\xd1\x0f2\xdb.Q\x89M\x8b?\xaf\x0f#\xd8HQ\x02 \x07@{\xa9\x93\x02X\xff&hs\xf3\xfemm\xc7\xdaK\xa2t\
            \x88\x92A\x07\xce\x9f\xc8DO\xf1\xb6p";
        // We should encounter an error parsing a CRL with an issuing distribution point extension
        // that has a distribution point name relative to an issuer.
        let result = BorrowedCertRevocationList::from_der(&crl[..]);
        assert!(matches!(
            result,
            Err(Error::UnsupportedCrlIssuingDistributionPoint)
        ))
    }

    #[test]
    fn test_issuing_distribution_no_name() {
        let crl = /* bytes of ../../tests/crls/crl.idp.no_distribution_point_name.der */ b"0\x82\x01\x0e0\x81\xb5\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x020R1+0)\x06\x03U\x04\x03\x0c\"crl-distrib-point-test.example.com1#0!\x06\
            \x03U\x04\n\
            \x0c\x1ano_distribution_point_name\x17\x0d861223015911Z\x17\x0d861223020011Z\xa02000\x1d\x06\x03U\x1d\
            \x14\x04\x16\x02\x14Z%\xe2\x88C\x1f0.o\xd6\x838\xf1\\\xa5\xb4\xba\x00E\xac0\x0f\x06\x03U\x1d\x1c\x01\
            \x01\xff\x04\x050\x03\x81\x01\xff0\n\
            \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02 \x1e\xa2\xe0\x13Q)XU\x98\x15\xe3+\x94\x06\x07\x874\xf9\
            \xee\xa3\xdd\xe5$\xc6\xceA[\x88>\xf3\xee\x1d\x02!\x00\x87\x10,\xcd\"BF\x16\xba7P\x9c3\x9f0\x8d\xce\xa4\
            \xfe^\n\
            \xe35)g\xe0\xdfa\x14\xa7\x92\xbd";
        // We should encounter an error parsing a CRL with an issuing distribution point extension
        // that has no distribution point name.
        let result = BorrowedCertRevocationList::from_der(&crl[..]);
        assert!(matches!(
            result,
            Err(Error::UnsupportedCrlIssuingDistributionPoint)
        ))
    }

    #[test]
    fn revocation_reasons() {
        // Test that we can convert the allowed u8 revocation reason code values into the expected
        // revocation reason variant.
        let testcases: Vec<(u8, RevocationReason)> = vec![
            (0, RevocationReason::Unspecified),
            (1, RevocationReason::KeyCompromise),
            (2, RevocationReason::CaCompromise),
            (3, RevocationReason::AffiliationChanged),
            (4, RevocationReason::Superseded),
            (5, RevocationReason::CessationOfOperation),
            (6, RevocationReason::CertificateHold),
            // Note: 7 is unused.
            (8, RevocationReason::RemoveFromCrl),
            (9, RevocationReason::PrivilegeWithdrawn),
            (10, RevocationReason::AaCompromise),
        ];
        for tc in testcases.iter() {
            let (id, expected) = tc;
            let actual = <u8 as TryInto<RevocationReason>>::try_into(*id)
                .expect("unexpected reason code conversion error");
            assert_eq!(actual, *expected);
            {
                // revocation reasons should be Debug.
                println!("{actual:?}");
            }
        }

        // Unsupported/unknown revocation reason codes should produce an error.
        let res = <u8 as TryInto<RevocationReason>>::try_into(7);
        assert!(matches!(res, Err(Error::UnsupportedRevocationReason)));

        // The iterator should produce all possible revocation reason variants.
        let expected = testcases
            .iter()
            .map(|(_, reason)| *reason)
            .collect::<Vec<_>>();
        let actual = RevocationReason::iter().collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    // redundant clone, clone_on_copy allowed to verify derived traits.
    #[expect(clippy::redundant_clone)]
    fn test_derived_traits() {
        let crl =
            BorrowedCertRevocationList::from_der(/* bytes of ../../tests/crls/crl.valid.der */ b"0\x82\x01\x980\x82\x01\x1f\x02\x01\x010\n\
                \x06\x08*\x86H\xce=\x04\x03\x030I1\x0b0\x09\x06\x03U\x04\x06\x13\x02XX1\x150\x13\x06\x03U\x04\n\
                \x13\x0cBoulder Test1#0!\x06\x03U\x04\x03\x13\x1a(TEST) Elegant Elephant E1\x17\x0d221010201207Z\x17\
                \x0d221019201206Z0)0'\x02\x08\x03\xaeQ\xdbQ\x15Z<\x17\x0d221010191207Z0\x0c0\n\
                \x06\x03U\x1d\x15\x04\x03\n\
                \x01\x01\xa0z0x0\x1f\x06\x03U\x1d#\x04\x180\x16\x80\x14\x01\xda\xbbz\xcb% \x8e^y\xd6\xf9\x96B/\x02A)\
                \x07\xbe0\x11\x06\x03U\x1d\x14\x04\n\
                \x02\x08\x17\x1c\xce=\xe4\x82\xbaa0B\x06\x03U\x1d\x1c\x01\x01\xff\x04806\xa01\xa0/\x86-http://c.boul\
                der.test/66283756913588288/0.crl\x81\x01\xff0\n\
                \x06\x08*\x86H\xce=\x04\x03\x03\x03g\x000d\x020/\x0eB\x14\x9d6\x1a\xbc\x9e\xa1\xf3\xad:0<\x85\x87k\xb0\
                \xfd\xc1~9Y\xcc\xe2\xc1<\x9dGF\xcbE\xd8\x83HF}\xb4x1\x8f\xa4G\x14Pk\"\x020W\x90>\x97)\"\xbd3\x81zO\xea\
                U\x17SJ\xdc-+\xda\xb6\xe6\x9eA%k\xdb\x89\xc6\x8d\x9e\xcf\xcbK\xdc\xf7\x8c4\x9f\xb8\x9dg\xcc#{\x9f\xbf\
                3")
                .unwrap();
        println!("{crl:?}"); // BorrowedCertRevocationList should be debug.

        let owned_crl = crl.to_owned().unwrap();
        println!("{owned_crl:?}"); // OwnedCertRevocationList should be debug.
        let _ = owned_crl.clone(); // OwnedCertRevocationList should be clone.

        let mut revoked_certs = crl.into_iter();
        println!("{revoked_certs:?}"); // RevokedCert should be debug.

        let revoked_cert = revoked_certs.next().unwrap().unwrap();
        println!("{revoked_cert:?}"); // BorrowedRevokedCert should be debug.

        let owned_revoked_cert = revoked_cert.to_owned();
        println!("{owned_revoked_cert:?}"); // OwnedRevokedCert should be debug.
        let _ = owned_revoked_cert.clone(); // OwnedRevokedCert should be clone.
    }

    #[test]
    fn test_borrowed_crl_hash() {
        fn hash(crl: &BorrowedCertRevocationList<'_>) -> u64 {
            let mut hasher = DefaultHasher::new();
            crl.hash(&mut hasher);
            hasher.finish()
        }

        let crl =
            BorrowedCertRevocationList::from_der(/* bytes of ../../tests/crls/crl.valid.der */ b"0\x82\x01\x980\x82\x01\x1f\x02\x01\x010\n\
                \x06\x08*\x86H\xce=\x04\x03\x030I1\x0b0\x09\x06\x03U\x04\x06\x13\x02XX1\x150\x13\x06\x03U\x04\n\
                \x13\x0cBoulder Test1#0!\x06\x03U\x04\x03\x13\x1a(TEST) Elegant Elephant E1\x17\x0d221010201207Z\x17\
                \x0d221019201206Z0)0'\x02\x08\x03\xaeQ\xdbQ\x15Z<\x17\x0d221010191207Z0\x0c0\n\
                \x06\x03U\x1d\x15\x04\x03\n\
                \x01\x01\xa0z0x0\x1f\x06\x03U\x1d#\x04\x180\x16\x80\x14\x01\xda\xbbz\xcb% \x8e^y\xd6\xf9\x96B/\x02A)\
                \x07\xbe0\x11\x06\x03U\x1d\x14\x04\n\
                \x02\x08\x17\x1c\xce=\xe4\x82\xbaa0B\x06\x03U\x1d\x1c\x01\x01\xff\x04806\xa01\xa0/\x86-http://c.boul\
                der.test/66283756913588288/0.crl\x81\x01\xff0\n\
                \x06\x08*\x86H\xce=\x04\x03\x03\x03g\x000d\x020/\x0eB\x14\x9d6\x1a\xbc\x9e\xa1\xf3\xad:0<\x85\x87k\xb0\
                \xfd\xc1~9Y\xcc\xe2\xc1<\x9dGF\xcbE\xd8\x83HF}\xb4x1\x8f\xa4G\x14Pk\"\x020W\x90>\x97)\"\xbd3\x81zO\xea\
                U\x17SJ\xdc-+\xda\xb6\xe6\x9eA%k\xdb\x89\xc6\x8d\x9e\xcf\xcbK\xdc\xf7\x8c4\x9f\xb8\x9dg\xcc#{\x9f\xbf\
                3")
                .unwrap();
        let same_crl =
            BorrowedCertRevocationList::from_der(/* bytes of ../../tests/crls/crl.valid.der */ b"0\x82\x01\x980\x82\x01\x1f\x02\x01\x010\n\
                \x06\x08*\x86H\xce=\x04\x03\x030I1\x0b0\x09\x06\x03U\x04\x06\x13\x02XX1\x150\x13\x06\x03U\x04\n\
                \x13\x0cBoulder Test1#0!\x06\x03U\x04\x03\x13\x1a(TEST) Elegant Elephant E1\x17\x0d221010201207Z\x17\
                \x0d221019201206Z0)0'\x02\x08\x03\xaeQ\xdbQ\x15Z<\x17\x0d221010191207Z0\x0c0\n\
                \x06\x03U\x1d\x15\x04\x03\n\
                \x01\x01\xa0z0x0\x1f\x06\x03U\x1d#\x04\x180\x16\x80\x14\x01\xda\xbbz\xcb% \x8e^y\xd6\xf9\x96B/\x02A)\
                \x07\xbe0\x11\x06\x03U\x1d\x14\x04\n\
                \x02\x08\x17\x1c\xce=\xe4\x82\xbaa0B\x06\x03U\x1d\x1c\x01\x01\xff\x04806\xa01\xa0/\x86-http://c.boul\
                der.test/66283756913588288/0.crl\x81\x01\xff0\n\
                \x06\x08*\x86H\xce=\x04\x03\x03\x03g\x000d\x020/\x0eB\x14\x9d6\x1a\xbc\x9e\xa1\xf3\xad:0<\x85\x87k\xb0\
                \xfd\xc1~9Y\xcc\xe2\xc1<\x9dGF\xcbE\xd8\x83HF}\xb4x1\x8f\xa4G\x14Pk\"\x020W\x90>\x97)\"\xbd3\x81zO\xea\
                U\x17SJ\xdc-+\xda\xb6\xe6\x9eA%k\xdb\x89\xc6\x8d\x9e\xcf\xcbK\xdc\xf7\x8c4\x9f\xb8\x9dg\xcc#{\x9f\xbf\
                3")
                .unwrap();

        assert_eq!(hash(&crl), hash(&same_crl));
    }

    #[test]
    fn test_enum_conversions() {
        let crl =
            /* bytes of ../../tests/client_auth_revocation/ee_revoked_crl_ku_ee_depth.crl.der */ b"0\x82\x01\x180\x81\xbf\x02\x01\x010\n\
                \x06\x08*\x86H\xce=\x04\x03\x02061\x1b0\x19\x06\x03U\x04\x03\x0c\x12issuer.example.com1\x170\x15\x06\
                \x03U\x04\n\
                \x0c\x0eint.a.ku_chain\x17\x0d861223015911Z\x17\x0d861223020011Z0503\x02\x14\x0cD\xd0\xcfV\xe2\xf49(\
                \xe3\xf5Z\x04Q\x8ffj\xfep1\x17\x0d861223015911Z0\x0c0\n\
                \x06\x03U\x1d\x15\x04\x03\n\
                \x01\x01\xa0!0\x1f0\x1d\x06\x03U\x1d\x14\x04\x16\x02\x14N\x1ei\x82I\x87\xcb\x84\x03-\x84\xc0\xc5\x8c\
                \xbb0\xf3)O\xbc0\n\
                \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02!\x00\xc4/\xb0\xa4\x0d\x8f\xb6?\xe4\xf8Tr]\xc5\xee\xc7\
                \xe1\xb2Rx\x06\x1aa\xdd\xfb\x92\xaeC\xde\xc1\xa9;\x02 \x0e\xd6\xf2\x11\xaa4\xbf6\xaa-\x01\x1f\x8d\x08\
                \xc0=:T\xe4+\x09;MT\xbf\xcbL4n\x0eR\xa9";
        let borrowed_crl = BorrowedCertRevocationList::from_der(&crl[..]).unwrap();
        let owned_crl = borrowed_crl.to_owned().unwrap();

        // It should be possible to convert a BorrowedCertRevocationList to a CertRevocationList.
        let _crl = CertRevocationList::from(borrowed_crl);
        // And similar for an OwnedCertRevocationList.
        let _crl = CertRevocationList::from(owned_crl);
    }

    #[test]
    fn test_crl_authoritative_issuer_mismatch() {
        let crl = /* bytes of ../../tests/crls/crl.valid.der */ b"0\x82\x01\x980\x82\x01\x1f\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x030I1\x0b0\x09\x06\x03U\x04\x06\x13\x02XX1\x150\x13\x06\x03U\x04\n\
            \x13\x0cBoulder Test1#0!\x06\x03U\x04\x03\x13\x1a(TEST) Elegant Elephant E1\x17\x0d221010201207Z\x17\
            \x0d221019201206Z0)0'\x02\x08\x03\xaeQ\xdbQ\x15Z<\x17\x0d221010191207Z0\x0c0\n\
            \x06\x03U\x1d\x15\x04\x03\n\
            \x01\x01\xa0z0x0\x1f\x06\x03U\x1d#\x04\x180\x16\x80\x14\x01\xda\xbbz\xcb% \x8e^y\xd6\xf9\x96B/\x02A)\
            \x07\xbe0\x11\x06\x03U\x1d\x14\x04\n\
            \x02\x08\x17\x1c\xce=\xe4\x82\xbaa0B\x06\x03U\x1d\x1c\x01\x01\xff\x04806\xa01\xa0/\x86-http://c.boul\
            der.test/66283756913588288/0.crl\x81\x01\xff0\n\
            \x06\x08*\x86H\xce=\x04\x03\x03\x03g\x000d\x020/\x0eB\x14\x9d6\x1a\xbc\x9e\xa1\xf3\xad:0<\x85\x87k\xb0\
            \xfd\xc1~9Y\xcc\xe2\xc1<\x9dGF\xcbE\xd8\x83HF}\xb4x1\x8f\xa4G\x14Pk\"\x020W\x90>\x97)\"\xbd3\x81zO\xea\
            U\x17SJ\xdc-+\xda\xb6\xe6\x9eA%k\xdb\x89\xc6\x8d\x9e\xcf\xcbK\xdc\xf7\x8c4\x9f\xb8\x9dg\xcc#{\x9f\xbf\
            3";
        let crl = CertRevocationList::from(BorrowedCertRevocationList::from_der(&crl[..]).unwrap());

        let ee = CertificateDer::from(
            &/* bytes of ../../tests/client_auth_revocation/no_ku_chain.ee.der */ b"0\x82\x02F0\x82\x01\xed\xa0\x03\x02\x01\x02\x02\x14\x0c\x92\xda\x9d\xa5\xad\xd3\x98\xc2\xd0\xd1x\x9f\
                |\x1cY%q\x93\x8e0\n\
                \x06\x08*\x86H\xce=\x04\x03\x02091\x1b0\x19\x06\x03U\x04\x03\x0c\x12issuer.example.com1\x1a0\x18\x06\
                \x03U\x04\n\
                \x0c\x11int.a.no_ku_chain0\x1e\x17\x0d861223015911Z\x17\x0d861223020011Z011\x190\x17\x06\x03U\x04\x03\
                \x0c\x10test.example.com1\x140\x12\x06\x03U\x04\n\
                \x0c\x0bno_ku_chain0\x82\x01\"0\x0d\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x01\x05\x00\x03\x82\x01\x0f\x00\
                0\x82\x01\n\
                \x02\x82\x01\x01\x00\x95\xc9M\xac\xe3p\x19\x97\xef58(\xe4\xbaE\x12\xdb'\x02\x81\xeb\n\
                \x04B\xf2\xf9\x9d\xefoT\x07\x849\xbf\xc9cHF\xef\xd6\xa4I\x97\xe4\xca\x90\x09/\xd7U\x1f\x02=\xd4i\x9c\
                \xd5m\x05*0\xc9,\xc7\xc4\xf1QR;\x96d\xd0q\x05\x9e23\n\
                \x95\x9f\x9d\x07r`\x0fk\xb5w\xed\xb1\xd0\xa0W=\x039\xbcP#\xaaP8\x8e.\x02\x91l:\xbf\xce\x14\x05s\xfa\xe2\
                \xb7\x15\xd9\xf3~c=\x89\xc2\x04A\xd5\xa5\n\
                \xee\xf2@\x0b\x17\xa8}\x91\xf27<\xa3\x90\x95\x1e'\xfb\xb9h\xe5\xe1'!\x85\xfc~\xf4pv7:\xf8:\xbf\x10&\xa7\
                u\xf37\xf8\x03\xe1Z2\xb0 \xba\x8c\xaf\xc2\x9b\x19\x98\x0eB\xae\x02\x87w\x10\x0fo\x1e\x95lgQ\xd1s\x16\
                \xe0{\x09\xc3\xa0\xc1\x01o\x90\x09\x1c,\x1cp4\xce\xb3\xb6\x9b\xcbh\x02\xbc\xf9Z\x81U\xfd9\xd3\xe8g\x14\
                \xa1K\x8b\x14\x16z\xf9\xb2\xcd\xdd\xbey\x01]\xbf\xb6\xe3\xf6\xb8\x94\xb6mI\x02\x03\x01\x00\x01\xa3\x10\
                0\x0e0\x0c\x06\x03U\x1d\x13\x01\x01\xff\x04\x020\x000\n\
                \x06\x08*\x86H\xce=\x04\x03\x02\x03G\x000D\x02 9\x800\xbb\x0d\\\x17i-\xb2)\x00\x98\x07\x10r\x02V\xb8\
                \x12\x95(0 o\xe8w@1\x89y\xd3\x02 s$p\xdbr#i\xaeV\xbc1:8yV\xf6z=.\xe9\x8f\xae\x17\xb9\xe3\xa7\xb3\xd5\
                \x92\x89\x0e\\"[..],
        );
        let ee = EndEntityCert::try_from(&ee).unwrap();
        let path = PartialPath::new(&ee);

        // The CRL should not be authoritative for an EE issued by a different issuer.
        assert!(!crl.authoritative(&path.node()));
    }

    #[test]
    fn test_crl_authoritative_no_idp_no_cert_dp() {
        let crl =
            /* bytes of ../../tests/client_auth_revocation/ee_revoked_crl_ku_ee_depth.crl.der */ b"0\x82\x01\x180\x81\xbf\x02\x01\x010\n\
                \x06\x08*\x86H\xce=\x04\x03\x02061\x1b0\x19\x06\x03U\x04\x03\x0c\x12issuer.example.com1\x170\x15\x06\
                \x03U\x04\n\
                \x0c\x0eint.a.ku_chain\x17\x0d861223015911Z\x17\x0d861223020011Z0503\x02\x14\x0cD\xd0\xcfV\xe2\xf49(\
                \xe3\xf5Z\x04Q\x8ffj\xfep1\x17\x0d861223015911Z0\x0c0\n\
                \x06\x03U\x1d\x15\x04\x03\n\
                \x01\x01\xa0!0\x1f0\x1d\x06\x03U\x1d\x14\x04\x16\x02\x14N\x1ei\x82I\x87\xcb\x84\x03-\x84\xc0\xc5\x8c\
                \xbb0\xf3)O\xbc0\n\
                \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02!\x00\xc4/\xb0\xa4\x0d\x8f\xb6?\xe4\xf8Tr]\xc5\xee\xc7\
                \xe1\xb2Rx\x06\x1aa\xdd\xfb\x92\xaeC\xde\xc1\xa9;\x02 \x0e\xd6\xf2\x11\xaa4\xbf6\xaa-\x01\x1f\x8d\x08\
                \xc0=:T\xe4+\x09;MT\xbf\xcbL4n\x0eR\xa9";
        let crl = CertRevocationList::from(BorrowedCertRevocationList::from_der(&crl[..]).unwrap());

        let ee = CertificateDer::from(
            &/* bytes of ../../tests/client_auth_revocation/ku_chain.ee.der */ b"0\x82\x02@0\x82\x01\xe7\xa0\x03\x02\x01\x02\x02\x14\x0cD\xd0\xcfV\xe2\xf49(\xe3\xf5Z\x04Q\x8ffj\xfep\
                10\n\
                \x06\x08*\x86H\xce=\x04\x03\x02061\x1b0\x19\x06\x03U\x04\x03\x0c\x12issuer.example.com1\x170\x15\x06\
                \x03U\x04\n\
                \x0c\x0eint.a.ku_chain0\x1e\x17\x0d861223015911Z\x17\x0d861223020011Z0.1\x190\x17\x06\x03U\x04\x03\x0c\
                \x10test.example.com1\x110\x0f\x06\x03U\x04\n\
                \x0c\x08ku_chain0\x82\x01\"0\x0d\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x01\x05\x00\x03\x82\x01\x0f\x000\x82\
                \x01\n\
                \x02\x82\x01\x01\x00\xce\xa3{\x06\x80\xd4\x083An\"\xf6\xa3\xd35\x11\xd5\x163\xfa\x81\xe9\xba=\xc1\x95\
                \x16.7\xad=8\xe9\x005\xf4\xdd\x0e\xab\x89\xe2\xd4\xdb\xce\x89*\x7f\xbd*P\xfeL\x91X\x0f\xfe5\x08K*\xbe\
                \xe2i\x0f\xf2\xf7\x12\xab\xbf\xc6\x8f\xb7\x19\x81\xcb\x03[\xf4J\xb7\xa3\xd9\xd3q\x9a\x8au\x9b\xdc\x7f\
                \xed\xb7\x0bHb*\x86\x93\xf9\xa7Lq\xb0\x84\xb4^bJ\x1f\xc8\x13\x8a\x0b\xf0v\xdaR\xcc\xb1\xefw\xdfO\xb3\
                \xaa\xd1\xdf\x1c\x10[\xfa\xadx\x02M\xb6\xe42\xcc-\x9f\xae\xd8\x1f\xefVys+\x19\xce\xfd\xf1\x86\x8a\xf8\
                q\xf4L\x99\x7f\xe7\x89\xd9J\x12[Y\xde,\xe0A\x04d[!8\xb4\x95\xa7\xbf9f\x0ct\xf8Z\x07/]\xd0j\xc8\x0c#\x9f\
                \xd0\xd5\xaf\x9c +\x9f\xe6Q\xfd\xa4\xae\"\x82\x94;\xd6\xfe\xf2)^r2f\x03\x15M\xa72l\xec\xde\xfb\x07\xe9\
                !\xe5\x8b5<\xc4#D]r\x9c\xbf\x9c%\xf3\x9a\xd0Q\xcc\x0b3\xc3\xc6ks\x02\x03\x01\x00\x01\xa3\x100\x0e0\x0c\
                \x06\x03U\x1d\x13\x01\x01\xff\x04\x020\x000\n\
                \x06\x08*\x86H\xce=\x04\x03\x02\x03G\x000D\x02 ={\x9f4g\xed\x97=\x9e\xae\x10\x89\"\x16Lm\"\x92%\xeb\x9e\
                \xb8\xdc\xd7<\x1b\xf1\x8a\xf2\xcf\xda\x0d\x02 \x00\x8e]\xe6\x10w\xf2>\xaf\xb3=tU\x87\x9b\xccA\x9d\x8d\
                .3\xe1\"\xdcSOh\x14\x1c\xe2\xaa["[..],
        );
        let ee = EndEntityCert::try_from(&ee).unwrap();
        let path = PartialPath::new(&ee);

        // The CRL should be considered authoritative, the issuers match, the CRL has no IDP and the
        // cert has no CRL DPs.
        assert!(crl.authoritative(&path.node()));
    }

    #[test]
    fn test_crl_expired() {
        let crl = /* bytes of ../../tests/crls/crl.valid.der */ b"0\x82\x01\x980\x82\x01\x1f\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x030I1\x0b0\x09\x06\x03U\x04\x06\x13\x02XX1\x150\x13\x06\x03U\x04\n\
            \x13\x0cBoulder Test1#0!\x06\x03U\x04\x03\x13\x1a(TEST) Elegant Elephant E1\x17\x0d221010201207Z\x17\
            \x0d221019201206Z0)0'\x02\x08\x03\xaeQ\xdbQ\x15Z<\x17\x0d221010191207Z0\x0c0\n\
            \x06\x03U\x1d\x15\x04\x03\n\
            \x01\x01\xa0z0x0\x1f\x06\x03U\x1d#\x04\x180\x16\x80\x14\x01\xda\xbbz\xcb% \x8e^y\xd6\xf9\x96B/\x02A)\
            \x07\xbe0\x11\x06\x03U\x1d\x14\x04\n\
            \x02\x08\x17\x1c\xce=\xe4\x82\xbaa0B\x06\x03U\x1d\x1c\x01\x01\xff\x04806\xa01\xa0/\x86-http://c.boul\
            der.test/66283756913588288/0.crl\x81\x01\xff0\n\
            \x06\x08*\x86H\xce=\x04\x03\x03\x03g\x000d\x020/\x0eB\x14\x9d6\x1a\xbc\x9e\xa1\xf3\xad:0<\x85\x87k\xb0\
            \xfd\xc1~9Y\xcc\xe2\xc1<\x9dGF\xcbE\xd8\x83HF}\xb4x1\x8f\xa4G\x14Pk\"\x020W\x90>\x97)\"\xbd3\x81zO\xea\
            U\x17SJ\xdc-+\xda\xb6\xe6\x9eA%k\xdb\x89\xc6\x8d\x9e\xcf\xcbK\xdc\xf7\x8c4\x9f\xb8\x9dg\xcc#{\x9f\xbf\
            3";
        let crl = CertRevocationList::from(BorrowedCertRevocationList::from_der(&crl[..]).unwrap());
        //  Friday, February 2, 2024 8:26:19 PM GMT
        let time = UnixTime::since_unix_epoch(Duration::from_secs(1_706_905_579));
        assert!(matches!(
            crl.check_expiration(time),
            Err(Error::CrlExpired { .. })
        ));
    }

    #[test]
    fn test_crl_not_expired() {
        let crl = /* bytes of ../../tests/crls/crl.valid.der */ b"0\x82\x01\x980\x82\x01\x1f\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x030I1\x0b0\x09\x06\x03U\x04\x06\x13\x02XX1\x150\x13\x06\x03U\x04\n\
            \x13\x0cBoulder Test1#0!\x06\x03U\x04\x03\x13\x1a(TEST) Elegant Elephant E1\x17\x0d221010201207Z\x17\
            \x0d221019201206Z0)0'\x02\x08\x03\xaeQ\xdbQ\x15Z<\x17\x0d221010191207Z0\x0c0\n\
            \x06\x03U\x1d\x15\x04\x03\n\
            \x01\x01\xa0z0x0\x1f\x06\x03U\x1d#\x04\x180\x16\x80\x14\x01\xda\xbbz\xcb% \x8e^y\xd6\xf9\x96B/\x02A)\
            \x07\xbe0\x11\x06\x03U\x1d\x14\x04\n\
            \x02\x08\x17\x1c\xce=\xe4\x82\xbaa0B\x06\x03U\x1d\x1c\x01\x01\xff\x04806\xa01\xa0/\x86-http://c.boul\
            der.test/66283756913588288/0.crl\x81\x01\xff0\n\
            \x06\x08*\x86H\xce=\x04\x03\x03\x03g\x000d\x020/\x0eB\x14\x9d6\x1a\xbc\x9e\xa1\xf3\xad:0<\x85\x87k\xb0\
            \xfd\xc1~9Y\xcc\xe2\xc1<\x9dGF\xcbE\xd8\x83HF}\xb4x1\x8f\xa4G\x14Pk\"\x020W\x90>\x97)\"\xbd3\x81zO\xea\
            U\x17SJ\xdc-+\xda\xb6\xe6\x9eA%k\xdb\x89\xc6\x8d\x9e\xcf\xcbK\xdc\xf7\x8c4\x9f\xb8\x9dg\xcc#{\x9f\xbf\
            3";
        let crl = CertRevocationList::from(BorrowedCertRevocationList::from_der(&crl[..]).unwrap());
        // Wednesday, October 19, 2022 8:12:06 PM GMT
        let expiration_time = 1_666_210_326;
        let time = UnixTime::since_unix_epoch(Duration::from_secs(expiration_time - 1000));

        assert!(matches!(crl.check_expiration(time), Ok(())));
    }

    #[test]
    fn test_crl_not_valid_yet() {
        let crl = /* bytes of ../../tests/crls/crl.valid.der */ b"0\x82\x01\x980\x82\x01\x1f\x02\x01\x010\n\
            \x06\x08*\x86H\xce=\x04\x03\x030I1\x0b0\x09\x06\x03U\x04\x06\x13\x02XX1\x150\x13\x06\x03U\x04\n\
            \x13\x0cBoulder Test1#0!\x06\x03U\x04\x03\x13\x1a(TEST) Elegant Elephant E1\x17\x0d221010201207Z\x17\
            \x0d221019201206Z0)0'\x02\x08\x03\xaeQ\xdbQ\x15Z<\x17\x0d221010191207Z0\x0c0\n\
            \x06\x03U\x1d\x15\x04\x03\n\
            \x01\x01\xa0z0x0\x1f\x06\x03U\x1d#\x04\x180\x16\x80\x14\x01\xda\xbbz\xcb% \x8e^y\xd6\xf9\x96B/\x02A)\
            \x07\xbe0\x11\x06\x03U\x1d\x14\x04\n\
            \x02\x08\x17\x1c\xce=\xe4\x82\xbaa0B\x06\x03U\x1d\x1c\x01\x01\xff\x04806\xa01\xa0/\x86-http://c.boul\
            der.test/66283756913588288/0.crl\x81\x01\xff0\n\
            \x06\x08*\x86H\xce=\x04\x03\x03\x03g\x000d\x020/\x0eB\x14\x9d6\x1a\xbc\x9e\xa1\xf3\xad:0<\x85\x87k\xb0\
            \xfd\xc1~9Y\xcc\xe2\xc1<\x9dGF\xcbE\xd8\x83HF}\xb4x1\x8f\xa4G\x14Pk\"\x020W\x90>\x97)\"\xbd3\x81zO\xea\
            U\x17SJ\xdc-+\xda\xb6\xe6\x9eA%k\xdb\x89\xc6\x8d\x9e\xcf\xcbK\xdc\xf7\x8c4\x9f\xb8\x9dg\xcc#{\x9f\xbf\
            3";
        let crl = BorrowedCertRevocationList::from_der(&crl[..]).unwrap();
        let this_update = crl.this_update;
        let crl = CertRevocationList::from(crl);

        let time = UnixTime::since_unix_epoch(Duration::from_secs(this_update.as_secs() - 1));
        assert_eq!(
            crl.check_expiration(time),
            Err(Error::CrlNotValidYet { time, this_update })
        );

        // Exactly at thisUpdate is valid.
        assert_eq!(crl.check_expiration(this_update), Ok(()));
    }

    #[test]
    fn test_construct_owned_crl() {
        // It should be possible to construct an owned CRL directly from DER without needing
        // to build a borrowed representation first.
        let crl =
            /* bytes of ../../tests/client_auth_revocation/ee_revoked_crl_ku_ee_depth.crl.der */ b"0\x82\x01\x180\x81\xbf\x02\x01\x010\n\
                \x06\x08*\x86H\xce=\x04\x03\x02061\x1b0\x19\x06\x03U\x04\x03\x0c\x12issuer.example.com1\x170\x15\x06\
                \x03U\x04\n\
                \x0c\x0eint.a.ku_chain\x17\x0d861223015911Z\x17\x0d861223020011Z0503\x02\x14\x0cD\xd0\xcfV\xe2\xf49(\
                \xe3\xf5Z\x04Q\x8ffj\xfep1\x17\x0d861223015911Z0\x0c0\n\
                \x06\x03U\x1d\x15\x04\x03\n\
                \x01\x01\xa0!0\x1f0\x1d\x06\x03U\x1d\x14\x04\x16\x02\x14N\x1ei\x82I\x87\xcb\x84\x03-\x84\xc0\xc5\x8c\
                \xbb0\xf3)O\xbc0\n\
                \x06\x08*\x86H\xce=\x04\x03\x02\x03H\x000E\x02!\x00\xc4/\xb0\xa4\x0d\x8f\xb6?\xe4\xf8Tr]\xc5\xee\xc7\
                \xe1\xb2Rx\x06\x1aa\xdd\xfb\x92\xaeC\xde\xc1\xa9;\x02 \x0e\xd6\xf2\x11\xaa4\xbf6\xaa-\x01\x1f\x8d\x08\
                \xc0=:T\xe4+\x09;MT\xbf\xcbL4n\x0eR\xa9";
        assert!(OwnedCertRevocationList::from_der(crl).is_ok())
    }

    #[test]
    fn test_crl_missing_crl_number() {
        assert_eq!(
            BorrowedCertRevocationList::from_der(CRL_MISSING_CRL_NUMBER).err(),
            Some(Error::MissingCrlNumber)
        );
    }

    #[test]
    fn test_crl_duplicate_crl_number() {
        assert_eq!(
            BorrowedCertRevocationList::from_der(CRL_DUPLICATE_CRL_NUMBER).err(),
            Some(Error::ExtensionValueInvalid)
        );
    }

    #[test]
    fn test_crl_issuing_distribution_point_illegal_bit_string() {
        assert_eq!(
            BorrowedCertRevocationList::from_der(CRL_WITH_REASON_PARTITIONED_IDP).err(),
            Some(Error::UnsupportedRevocationReasonsPartitioning)
        );
    }

    const CRL_MISSING_CRL_NUMBER: &[u8] = &[
        0x30, 0x81, 0xd0, 0x30, 0x79, 0x02, 0x01, 0x01, 0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48,
        0xce, 0x3d, 0x04, 0x03, 0x02, 0x30, 0x25, 0x31, 0x23, 0x30, 0x21, 0x06, 0x03, 0x55, 0x04,
        0x03, 0x0c, 0x1a, 0x63, 0x72, 0x6c, 0x2d, 0x6d, 0x69, 0x73, 0x73, 0x69, 0x6e, 0x67, 0x2d,
        0x6e, 0x75, 0x6d, 0x62, 0x65, 0x72, 0x2e, 0x65, 0x78, 0x61, 0x6d, 0x70, 0x6c, 0x65, 0x17,
        0x0d, 0x32, 0x30, 0x30, 0x31, 0x30, 0x31, 0x30, 0x30, 0x30, 0x30, 0x30, 0x30, 0x5a, 0x17,
        0x0d, 0x32, 0x31, 0x30, 0x31, 0x30, 0x31, 0x30, 0x30, 0x30, 0x30, 0x30, 0x30, 0x5a, 0xa0,
        0x23, 0x30, 0x21, 0x30, 0x1f, 0x06, 0x03, 0x55, 0x1d, 0x23, 0x04, 0x18, 0x30, 0x16, 0x80,
        0x14, 0x40, 0x0e, 0x46, 0x72, 0x43, 0xeb, 0x8b, 0xac, 0x02, 0xdd, 0x09, 0xb6, 0xcc, 0x9d,
        0x98, 0xe9, 0x5c, 0x34, 0xdc, 0xee, 0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d,
        0x04, 0x03, 0x02, 0x03, 0x47, 0x00, 0x30, 0x44, 0x02, 0x20, 0x44, 0xdb, 0x2f, 0x86, 0xb9,
        0x9e, 0xb8, 0x9d, 0x4a, 0x4b, 0x42, 0xe3, 0x37, 0x97, 0xb5, 0x7a, 0x1f, 0x50, 0x8a, 0xae,
        0x8a, 0x5c, 0x55, 0x29, 0xba, 0x5a, 0x5c, 0x4d, 0x53, 0x1d, 0x44, 0xce, 0x02, 0x20, 0x10,
        0x13, 0x77, 0x62, 0x16, 0x7a, 0x89, 0x69, 0x2e, 0x76, 0xed, 0xb7, 0xde, 0x62, 0x03, 0x78,
        0xc9, 0x50, 0xfb, 0xe7, 0xcd, 0xb8, 0x12, 0xa3, 0x83, 0x40, 0x2f, 0xd6, 0xf0, 0x5c, 0xc1,
        0xb6,
    ];

    const CRL_DUPLICATE_CRL_NUMBER: &[u8] = &[
        0x30, 0x6f, 0x30, 0x5a, 0x02, 0x01, 0x01, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86,
        0xf7, 0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00, 0x30, 0x0c, 0x31, 0x0a, 0x30, 0x08, 0x06, 0x03,
        0x55, 0x04, 0x03, 0x13, 0x01, 0x41, 0x17, 0x0d, 0x32, 0x30, 0x30, 0x31, 0x30, 0x31, 0x30,
        0x30, 0x30, 0x30, 0x30, 0x30, 0x5a, 0x17, 0x0d, 0x32, 0x31, 0x30, 0x31, 0x30, 0x31, 0x30,
        0x30, 0x30, 0x30, 0x30, 0x30, 0x5a, 0xa0, 0x1a, 0x30, 0x18, 0x30, 0x0a, 0x06, 0x03, 0x55,
        0x1d, 0x14, 0x04, 0x03, 0x02, 0x01, 0x01, 0x30, 0x0a, 0x06, 0x03, 0x55, 0x1d, 0x14, 0x04,
        0x03, 0x02, 0x01, 0x01, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01,
        0x01, 0x0b, 0x05, 0x00, 0x03, 0x02, 0x00, 0x00,
    ];

    const CRL_WITH_REASON_PARTITIONED_IDP: &[u8] = &[
        0x30, 0x71, 0x30, 0x5c, 0x02, 0x01, 0x01, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86,
        0xf7, 0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00, 0x30, 0x0c, 0x31, 0x0a, 0x30, 0x08, 0x06, 0x03,
        0x55, 0x04, 0x03, 0x13, 0x01, 0x41, 0x17, 0x0d, 0x32, 0x30, 0x30, 0x31, 0x30, 0x31, 0x30,
        0x30, 0x30, 0x30, 0x30, 0x30, 0x5a, 0x17, 0x0d, 0x32, 0x31, 0x30, 0x31, 0x30, 0x31, 0x30,
        0x30, 0x30, 0x30, 0x30, 0x30, 0x5a, 0xa0, 0x1c, 0x30, 0x1a, 0x30, 0x0c, 0x06, 0x03, 0x55,
        0x1d, 0x1c, 0x04, 0x05, 0x30, 0x03, 0x83, 0x01, 0x00, 0x30, 0x0a, 0x06, 0x03, 0x55, 0x1d,
        0x14, 0x04, 0x03, 0x02, 0x01, 0x01, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7,
        0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00, 0x03, 0x02, 0x00, 0x00,
    ];
}
