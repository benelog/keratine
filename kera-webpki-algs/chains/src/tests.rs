//! The test chains of kera-x509, the X.509 crate that webpki replaced, checked by webpki with these algorithms.
//! What each test expects is what kera-x509's test of the same name expected, in webpki's terms, and where the two
//! differ the test says why. The certificates are a small PKI made with OpenSSL 3.5 for these tests, and the server
//! certificate of RFC 8448.
//!
//! The certificates were made by this script (`openssl ... -not_before/-not_after` sets exact dates):
//!
//! ```sh
//! openssl genrsa -out root.key 2048
//! openssl ecparam -name prime256v1 -genkey -noout -out inter.key   # likewise leaf.key, nonca.key, sub.key
//! openssl genrsa -out leafrsa.key 2048
//! openssl req -x509 -new -key root.key -subj "/O=Keratine Test/CN=Kera Test Root" -sha256 \
//!     -not_before 20250101000000Z -not_after 20550101000000Z -extensions root -out root.pem
//! # sign NAME KEY SUBJECT ISSUER_CERT ISSUER_KEY SECTION FROM TO DIGEST [OPTIONS]:
//! #   openssl req -new -key KEY -subj SUBJECT | openssl x509 -req -CA ISSUER_CERT -CAkey ISSUER_KEY \
//! #       -not_before FROM -not_after TO -DIGEST -extfile ext.cnf -extensions SECTION OPTIONS -out NAME.pem
//! sign inter inter.key "/O=Keratine Test/CN=Kera Test Intermediate" root.pem root.key inter 2025.. 2040.. sha256 \
//!     -sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:digest
//! sign leaf leaf.key "/CN=test.kera.example" inter.pem inter.key leaf 2025.. 2035.. sha256
//! sign leafrsa leafrsa.key "/CN=rsa.kera.example" inter.pem inter.key leafrsa 2025.. 2035.. sha384
//! sign expired leaf.key "/CN=test.kera.example" inter.pem inter.key leaf 2020.. 2021.. sha256
//! sign unknownalg leaf.key "/CN=test.kera.example" inter.pem inter.key leaf 2025.. 2035.. sha512
//! sign nonca nonca.key "/O=Keratine Test/CN=Kera Not A CA" root.pem root.key nonca 2025.. 2040.. sha384
//! sign under leaf.key "/CN=under.kera.example" nonca.pem nonca.key under 2025.. 2035.. sha256
//! sign subinter sub.key "/O=Keratine Test/CN=Kera Too Deep" inter.pem inter.key subinter 2025.. 2035.. sha256
//! sign deep leaf.key "/CN=deep.kera.example" subinter.pem sub.key leaf 2025.. 2035.. sha256   # SAN as leaf's
//! ```
//!
//! with these sections in `ext.cnf`:
//!
//! ```text
//! [root]     basicConstraints = critical, CA:TRUE; keyUsage = critical, keyCertSign, cRLSign; subjectKeyIdentifier = hash
//! [inter]    basicConstraints = critical, CA:TRUE, pathlen:0; keyUsage = critical, keyCertSign, cRLSign
//! [leaf]     basicConstraints = critical, CA:FALSE; keyUsage = critical, digitalSignature; extendedKeyUsage = serverAuth
//!            subjectAltName = DNS:test.kera.example, DNS:*.wild.kera.example, IP:127.0.0.1, IP:::1
//! [leafrsa]  basicConstraints = critical, CA:FALSE; keyUsage = critical, digitalSignature, keyEncipherment
//!            subjectAltName = DNS:rsa.kera.example
//! [nonca]    basicConstraints = critical, CA:FALSE; keyUsage = critical, digitalSignature, keyCertSign
//! [under]    subjectAltName = DNS:under.kera.example
//! [subinter] basicConstraints = critical, CA:TRUE; keyUsage = critical, keyCertSign
//! ```
//!
//! `openssl verify` accepts `leaf` and `leafrsa` and refuses `deep` for its path length. `RFC8448_SERVER` is the
//! self-signed certificate in RFC 8448's traces.
//!
//! A second PKI, all ECDSA, has a P-384 root and intermediate as many public chains do, made with OpenSSL 3.5.5 by
//! the same `sign`:
//!
//! ```sh
//! openssl ecparam -name secp384r1 -genkey -noout -out root384.key   # likewise inter384.key, leaf384.key
//! openssl ecparam -name prime256v1 -genkey -noout -out leaf.key
//! openssl ecparam -name secp521r1 -genkey -noout -out root521.key
//! openssl req -x509 -new -key root384.key -subj "/O=Keratine Test/CN=Kera Test P-384 Root" -sha384 \
//!     -not_before 20250101000000Z -not_after 20550101000000Z \
//!     -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out root384.pem
//! sign inter384 inter384.key "/O=Keratine Test/CN=Kera Test P-384 Intermediate" root384.pem root384.key inter \
//!     2025.. 2040.. sha384
//! sign leaf leaf.key "/CN=p384.kera.example" inter384.pem inter384.key leaf 2025.. 2035.. sha384
//! sign leaf384 leaf384.key "/CN=leaf384.kera.example" inter384.pem inter384.key leaf384 2025.. 2035.. sha256
//! openssl req -x509 -new -key root521.key -subj "/O=Keratine Test/CN=Kera Test P-521 Root" -sha512 \
//!     -not_before 20250101000000Z -not_after 20550101000000Z \
//!     -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out root521.pem
//! ```
//!
//! where `leaf`'s subjectAltName is `DNS:p384.kera.example`, and `[leaf384]` is `[leaf]` with
//! `subjectAltName = DNS:leaf384.kera.example`. `openssl verify` accepts `leaf` and `leaf384` under `root384`.
//!
//! A third PKI, for KeyUsage (#34), all P-256 and SHA-256, was made with OpenSSL 3.5.5 on 20 December 2026 by these
//! commands, under other file names, and is kept as the hex of each certificate's DER. One intermediate key is
//! certified twice under the same name, once with a KeyUsage of `cRLSign` alone and once with `keyCertSign` too, so
//! that the one leaf it signs has a path through each, which differ in KeyUsage alone:
//!
//! ```sh
//! openssl ecparam -name prime256v1 -genkey -noout -out kuroot.key   # likewise kuinter.key, kuleaf.key
//! openssl req -x509 -new -key kuroot.key -subj "/O=Keratine Test/CN=Kera Test KU Root" -sha256 \
//!     -not_before 20250101000000Z -not_after 20550101000000Z \
//!     -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out kuroot.pem
//! sign crlonly kuinter.key "/O=Keratine Test/CN=Kera Test KU Intermediate" kuroot.pem kuroot.key crlonly \
//!     2025.. 2035.. sha256
//! sign signer kuinter.key "/O=Keratine Test/CN=Kera Test KU Intermediate" kuroot.pem kuroot.key signer \
//!     2025.. 2035.. sha256
//! sign kuleaf kuleaf.key "/CN=ku.kera.example" signer.pem kuinter.key kuleaf 2025.. 2035.. sha256
//! sign kuleafcertsign kuleaf.key "/CN=ku.kera.example" signer.pem kuinter.key kuleafcertsign 2025.. 2035.. sha256
//! sign kuleafagree kuleaf.key "/CN=ku.kera.example" signer.pem kuinter.key kuleafagree 2025.. 2035.. sha256
//! ```
//!
//! with these sections:
//!
//! ```text
//! [crlonly]        basicConstraints = critical, CA:TRUE, pathlen:0; keyUsage = critical, cRLSign
//! [signer]         basicConstraints = critical, CA:TRUE, pathlen:0; keyUsage = critical, keyCertSign, cRLSign
//! [kuleaf]         basicConstraints = critical, CA:FALSE; keyUsage = critical, digitalSignature
//!                  extendedKeyUsage = serverAuth; subjectAltName = DNS:ku.kera.example
//! [kuleafcertsign] [kuleaf] with keyUsage = critical, digitalSignature, keyCertSign
//! [kuleafagree]    [kuleaf] with keyUsage = critical, keyAgreement
//! ```
//!
//! `openssl verify` refuses `kuleaf` through `crlonly` ("key usage does not include certificate signing") and accepts
//! it through `signer`; it accepts `kuleafcertsign` and `kuleafagree` with `-purpose sslserver`, where webpki refuses
//! the first and RFC 8446 (4.4.2.2) the second's CertificateVerify.

use core::time::Duration;

use pki_types::pem::PemObject;
use pki_types::{CertificateDer, ServerName, SignatureVerificationAlgorithm, TrustAnchor, UnixTime};
use webpki::{anchor_from_trusted_cert, EndEntityCert, Error, ExtendedKeyUsage, PathBuilder};

use kera_webpki_algs::*;


const ROOT: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIIDNDCCAhygAwIBAgIUXYz9baanGCcytS2pghYfA8vB+UkwDQYJKoZIhvcNAQEL\n\
BQAwMTEWMBQGA1UECgwNS2VyYXRpbmUgVGVzdDEXMBUGA1UEAwwOS2VyYSBUZXN0\n\
IFJvb3QwIBcNMjUwMTAxMDAwMDAwWhgPMjA1NTAxMDEwMDAwMDBaMDExFjAUBgNV\n\
BAoMDUtlcmF0aW5lIFRlc3QxFzAVBgNVBAMMDktlcmEgVGVzdCBSb290MIIBIjAN\n\
BgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA9MdBRFI/8oMazXYDx5DMX+B+OPd8\n\
xi7twtZCF6pR1g7CmTTxWjGpuUiWvhgD7bBVzEzgbPYv1+pbgCa6px9XCc3vi1br\n\
g0GauA5NkQKniBJRJSHYba/V3bq5ZqXPMOsF7Ig+A8Dz+vRgL9bMmPzK6o1OSpal\n\
cVS5CCL7RoYcmlOfa04jLMKP2Ywihg9XfEpIBAQlqeNCvkNIfar162gnRn/kfz+I\n\
Ecv9+58P3qNfS9SrlgmjGLdzaguzO+35YUvv9lDSi438J2NEXxgB6UppcOcQAWAP\n\
iT9b6kueh3NEaLBJWZ+NBgUIBH6GZy+2edrxjEU+umG08Xty9ivKTf50sQIDAQAB\n\
o0IwQDAPBgNVHRMBAf8EBTADAQH/MA4GA1UdDwEB/wQEAwIBBjAdBgNVHQ4EFgQU\n\
aUsrefYJteH2a5NGPu1UT1+IR+4wDQYJKoZIhvcNAQELBQADggEBANKBmWOMJxk6\n\
4+c6tIinz9wLYZJee5UYG3Ob7V+Oyw8A2CiBiL8nqmMHcpEmef5UW7LGk8wMGbdf\n\
jmZ5wAoThzi5zQz7My1B/CQXurH0s5B6ABTktZCBbTrzH3Z7mJPPoxGzkCdsFnJx\n\
HkRLLkZMcLy/+ILskf0Pus5LtcufEmSj+MspAmz/Q+PAvqlxiZAy77Uh0TrIsvUf\n\
Ji+p84wI/RSxhi8cl9T/UGrmlL8SftrsRL0xk5HNRDYBiEigB2hw+DnTfL2yJemv\n\
OUTT4p2/j3WL8d17D9fEDBmcq66zAbsg6a4EtZ0LobVu5/eD4d5gmRsgCaRT4HcE\n\
7hwJYt8+mK8=\n\
-----END CERTIFICATE-----\n";

const INTERMEDIATE: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIIC7zCCAaOgAwIBAgIIJpbhxHBjE/owQQYJKoZIhvcNAQEKMDSgDzANBglghkgB\n\
ZQMEAgEFAKEcMBoGCSqGSIb3DQEBCDANBglghkgBZQMEAgEFAKIDAgEgMDExFjAU\n\
BgNVBAoMDUtlcmF0aW5lIFRlc3QxFzAVBgNVBAMMDktlcmEgVGVzdCBSb290MB4X\n\
DTI1MDEwMTAwMDAwMFoXDTQwMDEwMTAwMDAwMFowOTEWMBQGA1UECgwNS2VyYXRp\n\
bmUgVGVzdDEfMB0GA1UEAwwWS2VyYSBUZXN0IEludGVybWVkaWF0ZTBZMBMGByqG\n\
SM49AgEGCCqGSM49AwEHA0IABD6VWU5yZZCL7sKR41ifg3E7WEwkFFyJQDYrWV81\n\
/0LLwUocYfykXbPIrb0tmSrg6BaGHZWYEDqjJI30m6zPeo2jZjBkMBIGA1UdEwEB\n\
/wQIMAYBAf8CAQAwDgYDVR0PAQH/BAQDAgEGMB0GA1UdDgQWBBR6yCsNpP4IANoo\n\
O0AYVCXSiRwlLDAfBgNVHSMEGDAWgBRpSyt59gm14fZrk0Y+7VRPX4hH7jBBBgkq\n\
hkiG9w0BAQowNKAPMA0GCWCGSAFlAwQCAQUAoRwwGgYJKoZIhvcNAQEIMA0GCWCG\n\
SAFlAwQCAQUAogMCASADggEBAMBuZ1EoHSBKNnRPbQC0pBS23QDLYz51DEqDi3uR\n\
7vyZxUOsif09kGF6LAH7qfZE5fQ2IY/vbl6qgPNHdz3txwi3OPlKAfdlmxueFZFW\n\
YSjvz6FMiRy7ZSi/bY6Py+55gVb2O1cecztq7i2sz3oHq5MNMzOtm22dAAkGhCb8\n\
BhACMxDgK6GzAhSQBWvNR43DxCAKe92lT7l8W0IH3ZlyAa6w9jSwEHHEQ/iNP+1b\n\
YWnvJllVdIddV4PKUCnVQ0bnq57GbeackdPIgZMTqV2GXXRxdvOT9bqVCS4wQaxe\n\
jjUoSctYelDWvy2IWIassK7eAD+r/ejRPFmwRh/xrldBDFY=\n\
-----END CERTIFICATE-----\n";

const LEAF: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIICDjCCAbSgAwIBAgIJAOtSu2eG8SngMAoGCCqGSM49BAMCMDkxFjAUBgNVBAoM\n\
DUtlcmF0aW5lIFRlc3QxHzAdBgNVBAMMFktlcmEgVGVzdCBJbnRlcm1lZGlhdGUw\n\
HhcNMjUwMTAxMDAwMDAwWhcNMzUwMTAxMDAwMDAwWjAcMRowGAYDVQQDDBF0ZXN0\n\
LmtlcmEuZXhhbXBsZTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABIdPaXViGSis\n\
7ukM1BHQ0xgwIslrmmw5TRGZmORyn76jR9td6J9E4IJV/cNDCj92I4xd0bwlBmPP\n\
a71k82TvLJajgcEwgb4wDAYDVR0TAQH/BAIwADAOBgNVHQ8BAf8EBAMCB4AwEwYD\n\
VR0lBAwwCgYIKwYBBQUHAwEwSQYDVR0RBEIwQIIRdGVzdC5rZXJhLmV4YW1wbGWC\n\
Eyoud2lsZC5rZXJhLmV4YW1wbGWHBH8AAAGHEAAAAAAAAAAAAAAAAAAAAAEwHQYD\n\
VR0OBBYEFCRnD3nhysuiUCeOdsaFqgiKt/YxMB8GA1UdIwQYMBaAFHrIKw2k/ggA\n\
2ig7QBhUJdKJHCUsMAoGCCqGSM49BAMCA0gAMEUCIH90jqxIx7mb2Bun6ktXoDyn\n\
L/6qHDpnTj8yToBCT1QXAiEAiPbfqtXPuyTlZDLuU4WMloocMCWaNwmTQXLJltKk\n\
fQI=\n\
-----END CERTIFICATE-----\n";

const LEAF_RSA: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIICkzCCAjigAwIBAgIIBnRQbyiI78UwCgYIKoZIzj0EAwMwOTEWMBQGA1UECgwN\n\
S2VyYXRpbmUgVGVzdDEfMB0GA1UEAwwWS2VyYSBUZXN0IEludGVybWVkaWF0ZTAe\n\
Fw0yNTAxMDEwMDAwMDBaFw0zNTAxMDEwMDAwMDBaMBsxGTAXBgNVBAMMEHJzYS5r\n\
ZXJhLmV4YW1wbGUwggEiMA0GCSqGSIb3DQEBAQUAA4IBDwAwggEKAoIBAQCq+IsI\n\
Qv7fQooqGUgW3CwHzEeIY8lhVSwQxHxYXNga0YQqU4lOweAtIwJbK/siy4JM4KdW\n\
40MZQA6gOJpEThRpkxsSbBtwHT7xoSWhug43jvCrLlKfN2rVXx5hCLLpOi85O4QF\n\
Pnv4zdlFAHq/+eLAVO5UrIf6mR39YZ8YKEiZaMPEmYcTFFvR1NkDUTLDSyzlajIE\n\
082qqSJyiYn/bA106hSfhCREWUbvAURjOX+zs7qypJfPsGkBqNQc7B5FMG4XBSvV\n\
+Efu4irsVPmMJHYGJT/NrK7JGcwLzsSdRSkCrsUU4hjnczHX4vybKQ+Z57Vajuzh\n\
FkrV1eJZmlBuZVSBAgMBAAGjfTB7MAwGA1UdEwEB/wQCMAAwDgYDVR0PAQH/BAQD\n\
AgWgMBsGA1UdEQQUMBKCEHJzYS5rZXJhLmV4YW1wbGUwHQYDVR0OBBYEFLDqoXli\n\
C03yYNkTrLGWq6Qtd7Y9MB8GA1UdIwQYMBaAFHrIKw2k/ggA2ig7QBhUJdKJHCUs\n\
MAoGCCqGSM49BAMDA0kAMEYCIQDy/htjmilEt9RhuRfBRXfpFJj9eEwOj6MsUyMY\n\
qyji6wIhANnpsstZN8kPCmsVLwn0fxKqHHdqG6S9mR4ikMAfjcKy\n\
-----END CERTIFICATE-----\n";

const EXPIRED: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIICDjCCAbOgAwIBAgIIN24rAgXA6lEwCgYIKoZIzj0EAwIwOTEWMBQGA1UECgwN\n\
S2VyYXRpbmUgVGVzdDEfMB0GA1UEAwwWS2VyYSBUZXN0IEludGVybWVkaWF0ZTAe\n\
Fw0yMDAxMDEwMDAwMDBaFw0yMTAxMDEwMDAwMDBaMBwxGjAYBgNVBAMMEXRlc3Qu\n\
a2VyYS5leGFtcGxlMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEh09pdWIZKKzu\n\
6QzUEdDTGDAiyWuabDlNEZmY5HKfvqNH213on0TgglX9w0MKP3YjjF3RvCUGY89r\n\
vWTzZO8slqOBwTCBvjAMBgNVHRMBAf8EAjAAMA4GA1UdDwEB/wQEAwIHgDATBgNV\n\
HSUEDDAKBggrBgEFBQcDATBJBgNVHREEQjBAghF0ZXN0LmtlcmEuZXhhbXBsZYIT\n\
Ki53aWxkLmtlcmEuZXhhbXBsZYcEfwAAAYcQAAAAAAAAAAAAAAAAAAAAATAdBgNV\n\
HQ4EFgQUJGcPeeHKy6JQJ452xoWqCIq39jEwHwYDVR0jBBgwFoAUesgrDaT+CADa\n\
KDtAGFQl0okcJSwwCgYIKoZIzj0EAwIDSQAwRgIhALbgPbW7xKK+likmRHE3sbUi\n\
nDi5Rgg8EvS7KomK3iK/AiEAu85Ks2dT6kzCW3MGrHKpNODF2LoKrtlId5XMgO1s\n\
LVY=\n\
-----END CERTIFICATE-----\n";

const UNKNOWN_ALGORITHM: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIICDjCCAbSgAwIBAgIJALDBJ42UZDIBMAoGCCqGSM49BAMEMDkxFjAUBgNVBAoM\n\
DUtlcmF0aW5lIFRlc3QxHzAdBgNVBAMMFktlcmEgVGVzdCBJbnRlcm1lZGlhdGUw\n\
HhcNMjUwMTAxMDAwMDAwWhcNMzUwMTAxMDAwMDAwWjAcMRowGAYDVQQDDBF0ZXN0\n\
LmtlcmEuZXhhbXBsZTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABIdPaXViGSis\n\
7ukM1BHQ0xgwIslrmmw5TRGZmORyn76jR9td6J9E4IJV/cNDCj92I4xd0bwlBmPP\n\
a71k82TvLJajgcEwgb4wDAYDVR0TAQH/BAIwADAOBgNVHQ8BAf8EBAMCB4AwEwYD\n\
VR0lBAwwCgYIKwYBBQUHAwEwSQYDVR0RBEIwQIIRdGVzdC5rZXJhLmV4YW1wbGWC\n\
Eyoud2lsZC5rZXJhLmV4YW1wbGWHBH8AAAGHEAAAAAAAAAAAAAAAAAAAAAEwHQYD\n\
VR0OBBYEFCRnD3nhysuiUCeOdsaFqgiKt/YxMB8GA1UdIwQYMBaAFHrIKw2k/ggA\n\
2ig7QBhUJdKJHCUsMAoGCCqGSM49BAMEA0gAMEUCIHaRT71vemBoNov1hK8iP336\n\
/dWyaiEY0er1pwoo/irGAiEA2SvpviZ+NyZUjXU6uwarr12dEuFH6l/vaKZzwOVM\n\
tpM=\n\
-----END CERTIFICATE-----\n";

const NOT_A_CA: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIICeTCCAWGgAwIBAgIJAKnlH9q/06l7MA0GCSqGSIb3DQEBDAUAMDExFjAUBgNV\n\
BAoMDUtlcmF0aW5lIFRlc3QxFzAVBgNVBAMMDktlcmEgVGVzdCBSb290MB4XDTI1\n\
MDEwMTAwMDAwMFoXDTQwMDEwMTAwMDAwMFowMDEWMBQGA1UECgwNS2VyYXRpbmUg\n\
VGVzdDEWMBQGA1UEAwwNS2VyYSBOb3QgQSBDQTBZMBMGByqGSM49AgEGCCqGSM49\n\
AwEHA0IABC9mv9X8/87Dq2uLiNs6o0e9vWnJLelHmCjiYlyM9GhKmXhDfaFnE4aL\n\
7hNTswd55Ws41ym1/TQFgHMALSCmr7ejYDBeMAwGA1UdEwEB/wQCMAAwDgYDVR0P\n\
AQH/BAQDAgKEMB0GA1UdDgQWBBQJwGxPhZw6WXYO2HbRrSV+z+xR4zAfBgNVHSME\n\
GDAWgBRpSyt59gm14fZrk0Y+7VRPX4hH7jANBgkqhkiG9w0BAQwFAAOCAQEAMcdR\n\
F38mX7kAsb02xzzT1P6e8KPj6PyL1lBkQWtXbRrDsUyKuE1+qd3j3YVQ9qN1ba8B\n\
3LhTq4+h02Wv40HmAg8DJCHTnQmLu1MiehSDDA1X+sDXeN43RNZFjklrqNT2SrHz\n\
V9a1qhaAL9+kG9gLPJJVXnSdB6ulZdUJUgZBWJZCiVPm45nfAs5x95shhLvHKawM\n\
Q0CYivA/KYe815yDI+H3vKGvqAqFmpYBkvCCaPysTShukjzryqbB/paAg/LB8uAD\n\
fqi3eLNJ2+4Cu04ALiI2cXYnq/f80dmuiXVQD7nC3T8rGLXJgiTiBK6TQHBN739d\n\
r5mn7GjFvKTgPMfo4w==\n\
-----END CERTIFICATE-----\n";

const UNDER_NOT_A_CA: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIIBpjCCAUugAwIBAgIJAPKpJ3pM3fgiMAoGCCqGSM49BAMCMDAxFjAUBgNVBAoM\n\
DUtlcmF0aW5lIFRlc3QxFjAUBgNVBAMMDUtlcmEgTm90IEEgQ0EwHhcNMjUwMTAx\n\
MDAwMDAwWhcNMzUwMTAxMDAwMDAwWjAdMRswGQYDVQQDDBJ1bmRlci5rZXJhLmV4\n\
YW1wbGUwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAASHT2l1YhkorO7pDNQR0NMY\n\
MCLJa5psOU0RmZjkcp++o0fbXeifROCCVf3DQwo/diOMXdG8JQZjz2u9ZPNk7yyW\n\
o2EwXzAdBgNVHREEFjAUghJ1bmRlci5rZXJhLmV4YW1wbGUwHQYDVR0OBBYEFCRn\n\
D3nhysuiUCeOdsaFqgiKt/YxMB8GA1UdIwQYMBaAFAnAbE+FnDpZdg7YdtGtJX7P\n\
7FHjMAoGCCqGSM49BAMCA0kAMEYCIQDymYjYPXMJ+o53TioMtXHumd9CyH8Dpnt+\n\
oqi4yNnldAIhAIiJ/ejXcBCTYwa570Nn6dGC+bbwHhDwdqUCwP+AGhkW\n\
-----END CERTIFICATE-----\n";

const TOO_DEEP_INTERMEDIATE: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIIBwDCCAWigAwIBAgIIMJRAbPRixmowCgYIKoZIzj0EAwIwOTEWMBQGA1UECgwN\n\
S2VyYXRpbmUgVGVzdDEfMB0GA1UEAwwWS2VyYSBUZXN0IEludGVybWVkaWF0ZTAe\n\
Fw0yNTAxMDEwMDAwMDBaFw0zNTAxMDEwMDAwMDBaMDAxFjAUBgNVBAoMDUtlcmF0\n\
aW5lIFRlc3QxFjAUBgNVBAMMDUtlcmEgVG9vIERlZXAwWTATBgcqhkjOPQIBBggq\n\
hkjOPQMBBwNCAASMt+ItJ/cfwtti9VxpgSlutLZPLX6fISXjY5UrgRrjdMOauNe1\n\
zS0tRi3HzQ7SLObrg+5Cep9BPM5A8ttjvJ4Uo2MwYTAPBgNVHRMBAf8EBTADAQH/\n\
MA4GA1UdDwEB/wQEAwICBDAdBgNVHQ4EFgQUu5gqxEICz3Ng74NRzwzKyLXUX2Aw\n\
HwYDVR0jBBgwFoAUesgrDaT+CADaKDtAGFQl0okcJSwwCgYIKoZIzj0EAwIDRgAw\n\
QwIfPltKtEkhTkM2wYJeegtkF5jhbGF9z3WNVjOvR0+G6AIgeNSbrWFM2PQzA0TS\n\
1KZGKIhNcVdT/UYMAMLun3Hdw3g=\n\
-----END CERTIFICATE-----\n";

const TOO_DEEP_LEAF: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIICBjCCAaugAwIBAgIJAKUA/ZT23WmcMAoGCCqGSM49BAMCMDAxFjAUBgNVBAoM\n\
DUtlcmF0aW5lIFRlc3QxFjAUBgNVBAMMDUtlcmEgVG9vIERlZXAwHhcNMjUwMTAx\n\
MDAwMDAwWhcNMzUwMTAxMDAwMDAwWjAcMRowGAYDVQQDDBFkZWVwLmtlcmEuZXhh\n\
bXBsZTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABIdPaXViGSis7ukM1BHQ0xgw\n\
Islrmmw5TRGZmORyn76jR9td6J9E4IJV/cNDCj92I4xd0bwlBmPPa71k82TvLJaj\n\
gcEwgb4wDAYDVR0TAQH/BAIwADAOBgNVHQ8BAf8EBAMCB4AwEwYDVR0lBAwwCgYI\n\
KwYBBQUHAwEwSQYDVR0RBEIwQIIRdGVzdC5rZXJhLmV4YW1wbGWCEyoud2lsZC5r\n\
ZXJhLmV4YW1wbGWHBH8AAAGHEAAAAAAAAAAAAAAAAAAAAAEwHQYDVR0OBBYEFCRn\n\
D3nhysuiUCeOdsaFqgiKt/YxMB8GA1UdIwQYMBaAFLuYKsRCAs9zYO+DUc8Mysi1\n\
1F9gMAoGCCqGSM49BAMCA0kAMEYCIQCBwR0eFwcanHh0JkNr+eBpKfdIxsWKS7Fl\n\
XkChSpYe2gIhAMaNGGvX+MLhSaE5zDAJFIlCwqcZoMeRjX7f9bwXUgEI\n\
-----END CERTIFICATE-----\n";

const RFC8448_SERVER: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIIBrDCCARWgAwIBAgIBAjANBgkqhkiG9w0BAQsFADAOMQwwCgYDVQQDEwNyc2Ew\n\
HhcNMTYwNzMwMDEyMzU5WhcNMjYwNzMwMDEyMzU5WjAOMQwwCgYDVQQDEwNyc2Ew\n\
gZ8wDQYJKoZIhvcNAQEBBQADgY0AMIGJAoGBALS7SY+CeTA9mAg2OZs2xpiMDGje\n\
VeG9uCbTkBokYer9LeSakdAVq7yalRN6zmwa8Z6qavmMfO1DEgmY4YeoDuDMsFJL\n\
GwGMPgtjJk1Emm044ipf2kMIRnSAMFMO8EYcjKnZ77+ujqbR0D4r0ZPv8KuagALE\n\
dCim01qNiNeffx4/AgMBAAGjGjAYMAkGA1UdEwQCMAAwCwYDVR0PBAQDAgWgMA0G\n\
CSqGSIb3DQEBCwUAA4GBAIWq0qDluSdrkIxl9zpyZxcGGKVMX4p7M30t96WUNlQX\n\
8uro+KWMj4Fy+TGc82t/1sVbgPIaAwFRVnJglv0zXl5n8tvxAnAuYIzK5r7B/GOk\n\
Kpm+XD63EHw8VOm56yvVIDscO4TgqLL3WUCbo+rJ2R1ALcwMyPiWEimskYe0K03h\n\
-----END CERTIFICATE-----\n";

/// The P-384 PKI: a root and an intermediate with P-384 keys that sign with SHA-384.
const P384_ROOT: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIICETCCAZigAwIBAgIUJQzWqingsXhxnRJBk8EV4/BcORQwCgYIKoZIzj0EAwMw\n\
NzEWMBQGA1UECgwNS2VyYXRpbmUgVGVzdDEdMBsGA1UEAwwUS2VyYSBUZXN0IFAt\n\
Mzg0IFJvb3QwIBcNMjUwMTAxMDAwMDAwWhgPMjA1NTAxMDEwMDAwMDBaMDcxFjAU\n\
BgNVBAoMDUtlcmF0aW5lIFRlc3QxHTAbBgNVBAMMFEtlcmEgVGVzdCBQLTM4NCBS\n\
b290MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEdSz95jQweVZ9xSx20kNWsetV95ns\n\
6ZuDTrdfzS4qB9hmh9Q3LBMdxFHgEpVOXlbnTRJbop7/K1Dws3WLhp8CcnRkETlm\n\
faLbd+jrBLQWt+IOajXxRf0qN0geFgFxiEDHo2MwYTAdBgNVHQ4EFgQULmAgva78\n\
re6Txe6oRdFNolA2C6IwHwYDVR0jBBgwFoAULmAgva78re6Txe6oRdFNolA2C6Iw\n\
DwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8EBAMCAQYwCgYIKoZIzj0EAwMDZwAw\n\
ZAIwX/o/0qJFZPYXaZ7OFaiy4f2hTemaYtzmRQvdVB/c2LGAAsovKrP6wFYNolIo\n\
ZDLVAjAaMKPHqdQJvjRunkdLeDmF3NzIUrLXZ3ri2bVyuGb05FN4tzePAjdZ88Xa\n\
dh7W3YY=\n\
-----END CERTIFICATE-----\n";

const P384_INTERMEDIATE: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIICGjCCAaGgAwIBAgIUHR7auHI3Mrnj1FY/65LLmrM7bJIwCgYIKoZIzj0EAwMw\n\
NzEWMBQGA1UECgwNS2VyYXRpbmUgVGVzdDEdMBsGA1UEAwwUS2VyYSBUZXN0IFAt\n\
Mzg0IFJvb3QwHhcNMjUwMTAxMDAwMDAwWhcNNDAwMTAxMDAwMDAwWjA/MRYwFAYD\n\
VQQKDA1LZXJhdGluZSBUZXN0MSUwIwYDVQQDDBxLZXJhIFRlc3QgUC0zODQgSW50\n\
ZXJtZWRpYXRlMHYwEAYHKoZIzj0CAQYFK4EEACIDYgAE+tz5025Nv858v65V/vno\n\
7IBb7oKPR/wpcv8uvHBzIxxrKB5MePbgbPsQyhaOIbjWOJc5jAbYT6E9pP9zI9el\n\
Hbv2P7Syo3/bt24ltx8EH6/v3LxgGkiiFJGT9vBAPZtBo2YwZDASBgNVHRMBAf8E\n\
CDAGAQH/AgEAMA4GA1UdDwEB/wQEAwIBBjAdBgNVHQ4EFgQUiUYGKXO/645Mg88P\n\
56k7JwIOmm4wHwYDVR0jBBgwFoAULmAgva78re6Txe6oRdFNolA2C6IwCgYIKoZI\n\
zj0EAwMDZwAwZAIwe8wHjc0Dkqeshr4ceDi2YJeLe2ieyMo/bi2SzNAqgU3wQS7+\n\
DCyU2RBEAVuNUQcrAjA+USgaBL8kvJKfu6W3hqv1JpA/EhSbHfINGvvTqSiRc9oO\n\
0WDO/Xm1Bcx535G7VMQ=\n\
-----END CERTIFICATE-----\n";

/// A P-256 leaf that the P-384 intermediate signs with SHA-384.
const P384_CHAIN_LEAF: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIICETCCAZigAwIBAgIUA1K/+zqaOGwf3NFmv0w9SNOd+HYwCgYIKoZIzj0EAwMw\n\
PzEWMBQGA1UECgwNS2VyYXRpbmUgVGVzdDElMCMGA1UEAwwcS2VyYSBUZXN0IFAt\n\
Mzg0IEludGVybWVkaWF0ZTAeFw0yNTAxMDEwMDAwMDBaFw0zNTAxMDEwMDAwMDBa\n\
MBwxGjAYBgNVBAMMEXAzODQua2VyYS5leGFtcGxlMFkwEwYHKoZIzj0CAQYIKoZI\n\
zj0DAQcDQgAEvhi6TkFyzMpiyfMSW+cdwmXwEx60mwgD7MzWz3359rHXs/2NWjld\n\
KQwu1uJDYjwNaMudEnBQQcefT94m7fWb76OBlDCBkTAMBgNVHRMBAf8EAjAAMA4G\n\
A1UdDwEB/wQEAwIHgDATBgNVHSUEDDAKBggrBgEFBQcDATAcBgNVHREEFTATghFw\n\
Mzg0LmtlcmEuZXhhbXBsZTAdBgNVHQ4EFgQUXwnWzizFJU0O+7Q0oAbA2yl1AR0w\n\
HwYDVR0jBBgwFoAUiUYGKXO/645Mg88P56k7JwIOmm4wCgYIKoZIzj0EAwMDZwAw\n\
ZAIwaY+61F98IKM4VvpPJtBCIdKBcI5Y+5KpzkIuHPWBgoDKqToISeDGQ4Ask65R\n\
d+7pAjAvuiLqo5glPDMy6Y744+mFSRWYT/OamsVd/vF03VYNJecX8ZBkqBkq5pLV\n\
Qec4etQ=\n\
-----END CERTIFICATE-----\n";

/// A P-384 leaf that the P-384 intermediate signs with SHA-256.
const P384_LEAF: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIICNTCCAbugAwIBAgIUC5ptkVgBhh6yQVh2bfT7Umfp888wCgYIKoZIzj0EAwIw\n\
PzEWMBQGA1UECgwNS2VyYXRpbmUgVGVzdDElMCMGA1UEAwwcS2VyYSBUZXN0IFAt\n\
Mzg0IEludGVybWVkaWF0ZTAeFw0yNTAxMDEwMDAwMDBaFw0zNTAxMDEwMDAwMDBa\n\
MB8xHTAbBgNVBAMMFGxlYWYzODQua2VyYS5leGFtcGxlMHYwEAYHKoZIzj0CAQYF\n\
K4EEACIDYgAERrj1vl0F15iyTLRTDc6ZAdt+CA+E3vw1fQF0e0GxFyKNa8R00MVE\n\
oV2UHRgb5lx+GOMFSFH5APSHrc05lgfinrcdwqp+dgX5xQcnMSbToX4c8SyAyM3m\n\
01MIBj6IrWn5o4GXMIGUMAwGA1UdEwEB/wQCMAAwDgYDVR0PAQH/BAQDAgeAMBMG\n\
A1UdJQQMMAoGCCsGAQUFBwMBMB8GA1UdEQQYMBaCFGxlYWYzODQua2VyYS5leGFt\n\
cGxlMB0GA1UdDgQWBBTf4CO5B1/xQMYSh5lqhqdndhiMqjAfBgNVHSMEGDAWgBSJ\n\
RgYpc7/rjkyDzw/nqTsnAg6abjAKBggqhkjOPQQDAgNoADBlAjBNY44YDwP2B/Of\n\
PbA3C/w/MIhDB8lxImJzM3GgqhxzYxpjDiRswVs4It1NZU4vgL4CMQD+Li9MRMHW\n\
HDcE7r/7pbW7kvvJwD+8lGAsdeGvBMqgU0eE57OSAflDIcqNyt/PJL4=\n\
-----END CERTIFICATE-----\n";

/// A self-signed P-521 root, whose key this crate reads as unsupported.
const P521_ROOT: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIICXTCCAb6gAwIBAgIUfzFqCPBeOjMOKqyvxnqXp33zBVEwCgYIKoZIzj0EAwQw\n\
NzEWMBQGA1UECgwNS2VyYXRpbmUgVGVzdDEdMBsGA1UEAwwUS2VyYSBUZXN0IFAt\n\
NTIxIFJvb3QwIBcNMjUwMTAxMDAwMDAwWhgPMjA1NTAxMDEwMDAwMDBaMDcxFjAU\n\
BgNVBAoMDUtlcmF0aW5lIFRlc3QxHTAbBgNVBAMMFEtlcmEgVGVzdCBQLTUyMSBS\n\
b290MIGbMBAGByqGSM49AgEGBSuBBAAjA4GGAAQB+Hpna+UAi+vZMLw13fAbZdhV\n\
li1/EUTN5zC602EyTLIK6bPe4EV3i6LuQMXaAlXRT5M7dcvQCdqER6h25DcJcRwB\n\
5DQFLcVPE8B0JiRwA0vVwcAxp3k+G8JE/0osw5JCoIVNXSvjfcG31xxGWmIdvmuG\n\
vxpqct1WwYg6T7dA8h9KTpKjYzBhMB0GA1UdDgQWBBTAQNkpE4TnsUjV4KNPD6dt\n\
Ce30RjAfBgNVHSMEGDAWgBTAQNkpE4TnsUjV4KNPD6dtCe30RjAPBgNVHRMBAf8E\n\
BTADAQH/MA4GA1UdDwEB/wQEAwIBBjAKBggqhkjOPQQDBAOBjAAwgYgCQgHQmd5h\n\
rvMOcMZqjvBjrU0BaHIm/BvEIwCoiSsymfRA4g48aL7eaBHfbmdZ+t0I5HOIfdNX\n\
03jRvVvRX9W5LxlkiAJCAYJbRGxyEQkmeliFgW4Xakbp0UYrsX249VpRoVOjK3sI\n\
4ADGaNkwd4u3Kc8V8DL3nRWuTTlIuxDID2oVbkZ789X8\n\
-----END CERTIFICATE-----\n";

const KU_ROOT: &str = "\
308201cf30820175a003020102021402084def6a686de2a427af89053f9a914500f993300a06082a8648ce3d040302303431163014060355\
040a0c0d4b65726174696e652054657374311a301806035504030c114b6572612054657374204b5520526f6f743020170d32353031303130\
30303030305a180f32303535303130313030303030305a303431163014060355040a0c0d4b65726174696e652054657374311a3018060355\
04030c114b6572612054657374204b5520526f6f743059301306072a8648ce3d020106082a8648ce3d0301070342000434c3a287405bc780\
c2408ce6c334482fc481a19ea61490f4163fe35cf38f6b5f09a34d45e6c5ce87f8ddce6a671ede135b8b3259b95a11519e66185e2b87f228\
a3633061301d0603551d0e04160414431142759fbf2df2325b85385d8a16ae0831b763301f0603551d23041830168014431142759fbf2df2\
325b85385d8a16ae0831b763300f0603551d130101ff040530030101ff300e0603551d0f0101ff040403020106300a06082a8648ce3d0403\
020348003045022002b51c3b441400ce63939cb5946af1eeb311506dc11dda7a7c23b2ab2d8c9058022100ce70211641a23327c163bfaa4c\
8f85591f8e359c331a0588b8245663135e2a57";

const KU_INTERMEDIATE_CRL_SIGN_ONLY: &str = "\
308201d73082017ea00302010202140ee2a2250a66cc4541d8392164666bdf2deefcef300a06082a8648ce3d040302303431163014060355\
040a0c0d4b65726174696e652054657374311a301806035504030c114b6572612054657374204b5520526f6f74301e170d32353031303130\
30303030305a170d3335303130313030303030305a303c31163014060355040a0c0d4b65726174696e652054657374312230200603550403\
0c194b6572612054657374204b5520496e7465726d6564696174653059301306072a8648ce3d020106082a8648ce3d030107034200046fba\
3ec152f59ba3811c5422d5b824f06a9b1306322f4237f4450c2987c3ed6d43c6abd853ce077f65597f5122a6369978c3a2b44ec4de238ea5\
9d9a77df3f4ea366306430120603551d130101ff040830060101ff020100300e0603551d0f0101ff040403020102301d0603551d0e041604\
14d77f22e6023bc313890d7f662f1b00407ec6b419301f0603551d23041830168014431142759fbf2df2325b85385d8a16ae0831b763300a\
06082a8648ce3d040302034700304402207bcaf2720da80d07b708e9387c67f890143dd1036e54f9943b043dcde8e75cab02200a20d300a3\
fbbb9463f71cfab60e576fa54c7996204c48ad7ccf7f5e7ea6ff68";

const KU_INTERMEDIATE: &str = "\
308201d83082017ea00302010202145f0f0806ec9e8b471275afc11a4a3816ea6f84ec300a06082a8648ce3d040302303431163014060355\
040a0c0d4b65726174696e652054657374311a301806035504030c114b6572612054657374204b5520526f6f74301e170d32353031303130\
30303030305a170d3335303130313030303030305a303c31163014060355040a0c0d4b65726174696e652054657374312230200603550403\
0c194b6572612054657374204b5520496e7465726d6564696174653059301306072a8648ce3d020106082a8648ce3d030107034200046fba\
3ec152f59ba3811c5422d5b824f06a9b1306322f4237f4450c2987c3ed6d43c6abd853ce077f65597f5122a6369978c3a2b44ec4de238ea5\
9d9a77df3f4ea366306430120603551d130101ff040830060101ff020100300e0603551d0f0101ff040403020106301d0603551d0e041604\
14d77f22e6023bc313890d7f662f1b00407ec6b419301f0603551d23041830168014431142759fbf2df2325b85385d8a16ae0831b763300a\
06082a8648ce3d0403020348003045022100dcdb7542d413c564ddefec8e519e05f7bb9012eeba31edbff7a50718739cadda022070ba87bb\
ce0289ed80f8b0bec79c62bb45bb313b67ebf380edabdf028d6725de";

const KU_LEAF: &str = "\
308201eb30820191a003020102021417bca467211a638f12343f6259c04e747eeb21fa300a06082a8648ce3d040302303c31163014060355\
040a0c0d4b65726174696e6520546573743122302006035504030c194b6572612054657374204b5520496e7465726d656469617465301e17\
0d3235303130313030303030305a170d3335303130313030303030305a301a3118301606035504030c0f6b752e6b6572612e6578616d706c\
653059301306072a8648ce3d020106082a8648ce3d03010703420004dc11a296f838ae5b413505154e48f78e4cd3ff571fa196e088826af8\
6f87c1b2ae08e6d3ac26a12dedde6a6cd250c4f9a5ceecf9c80b9df35b1837b9327ae49fa3819230818f300c0603551d130101ff04023000\
300e0603551d0f0101ff04040302078030130603551d25040c300a06082b06010505070301301a0603551d1104133011820f6b752e6b6572\
612e6578616d706c65301d0603551d0e04160414e73c2184b15cdb890fd7c45759789ec2bc9a1a09301f0603551d23041830168014d77f22\
e6023bc313890d7f662f1b00407ec6b419300a06082a8648ce3d04030203480030450221008ee01e7d01e8b531b126c8c2166b39cb43e603\
dfaf75921bca1116e00d7a38e7022041b813eef69879f1068565468d51a0989bef1e80b1fef186734693439f9bf02b";

const KU_LEAF_CERT_SIGN: &str = "\
308201ea30820191a003020102021469f2d2f44d521ee7cb28ae3e26f6878c6baaf479300a06082a8648ce3d040302303c31163014060355\
040a0c0d4b65726174696e6520546573743122302006035504030c194b6572612054657374204b5520496e7465726d656469617465301e17\
0d3235303130313030303030305a170d3335303130313030303030305a301a3118301606035504030c0f6b752e6b6572612e6578616d706c\
653059301306072a8648ce3d020106082a8648ce3d03010703420004dc11a296f838ae5b413505154e48f78e4cd3ff571fa196e088826af8\
6f87c1b2ae08e6d3ac26a12dedde6a6cd250c4f9a5ceecf9c80b9df35b1837b9327ae49fa3819230818f300c0603551d130101ff04023000\
300e0603551d0f0101ff04040302028430130603551d25040c300a06082b06010505070301301a0603551d1104133011820f6b752e6b6572\
612e6578616d706c65301d0603551d0e04160414e73c2184b15cdb890fd7c45759789ec2bc9a1a09301f0603551d23041830168014d77f22\
e6023bc313890d7f662f1b00407ec6b419300a06082a8648ce3d04030203470030440220648ab44ee843f414095e2537dbb8c892666114c2\
ae22f534b2968e01ceb1a1b202201a45f2e4c9ac39016299ca1e29cd270d9ff74e51d6d754ee9d5bbcf686f124b8";

const KU_LEAF_KEY_AGREEMENT: &str = "\
308201eb30820191a0030201020214424216ac92a6d68673559b6b4874040ba6eae307300a06082a8648ce3d040302303c31163014060355\
040a0c0d4b65726174696e6520546573743122302006035504030c194b6572612054657374204b5520496e7465726d656469617465301e17\
0d3235303130313030303030305a170d3335303130313030303030305a301a3118301606035504030c0f6b752e6b6572612e6578616d706c\
653059301306072a8648ce3d020106082a8648ce3d03010703420004dc11a296f838ae5b413505154e48f78e4cd3ff571fa196e088826af8\
6f87c1b2ae08e6d3ac26a12dedde6a6cd250c4f9a5ceecf9c80b9df35b1837b9327ae49fa3819230818f300c0603551d130101ff04023000\
300e0603551d0f0101ff04040302030830130603551d25040c300a06082b06010505070301301a0603551d1104133011820f6b752e6b6572\
612e6578616d706c65301d0603551d0e04160414e73c2184b15cdb890fd7c45759789ec2bc9a1a09301f0603551d23041830168014d77f22\
e6023bc313890d7f662f1b00407ec6b419300a06082a8648ce3d040302034800304502206c059219d93c0dfe8d438c6bd29120b9eb4b96c2\
b248dc065097b9da10436f04022100e808a0274c36563f03ec73aa85e73c8fac910f76f2f8915150af22b5e07662e2";

const JAN_2025: i64 = 1735689600;
const JAN_2035: i64 = 2051222400;
const JAN_2055: i64 = 2682374400;
const DEC_2026: i64 = 1797724800;
const JAN_2018: i64 = 1514764800;
const JAN_2027: i64 = 1798761600;

/// The bytes that `text`, pairs of hex digits, spells.
fn from_hex(text: &str) -> Vec<u8> {
    let digits = text.as_bytes();
    assert!(digits.len() % 2 == 0, "an odd number of hex digits");
    let value = |digit: u8| (digit as char).to_digit(16).unwrap() as u8;
    digits.chunks(2).map(|pair| value(pair[0]) * 16 + value(pair[1])).collect()
}

fn der(pem: &str) -> CertificateDer<'static> {
    CertificateDer::from_pem_slice(pem.as_bytes()).unwrap()
}

fn at(unix_seconds: i64) -> UnixTime {
    UnixTime::since_unix_epoch(Duration::from_secs(unix_seconds as u64))
}

/// Checks `leaf` as a TLS server's certificate, through `intermediates` to one of `roots`, and for `host` if one is
/// given, as kera-x509's `verify_server` does.
fn verify_der(leaf: &CertificateDer<'_>, intermediates: &[&str], roots: &[&str], host: Option<&str>, now: i64) -> Result<(), Error> {
    let intermediates: Vec<CertificateDer<'static>> = intermediates.iter().map(|pem| der(pem)).collect();
    let roots: Vec<CertificateDer<'static>> = roots.iter().map(|pem| der(pem)).collect();
    verify_ders(leaf, &intermediates, &roots, host, now)
}

/// `verify_der` with every certificate as DER, as the KeyUsage PKI's hex gives them.
fn verify_ders(
    leaf: &CertificateDer<'_>,
    intermediates: &[CertificateDer<'_>],
    roots: &[CertificateDer<'_>],
    host: Option<&str>,
    now: i64,
) -> Result<(), Error> {
    let anchors: Vec<TrustAnchor<'_>> = roots.iter().map(|root| anchor_from_trusted_cert(root).unwrap()).collect();
    let end_entity = EndEntityCert::try_from(leaf)?;
    let sources = [intermediates];
    let algorithms = all_verification_algs();
    PathBuilder::new(&sources, None, &ExtendedKeyUsage::server_auth(), &algorithms, &anchors).build(&end_entity, at(now))?;
    if let Some(host) = host {
        let name = ServerName::try_from(host).unwrap();
        end_entity.verify_is_valid_for_subject_name(&name)?;
    }
    Ok(())
}

fn verify(leaf: &str, intermediates: &[&str], roots: &[&str], host: Option<&str>, now: i64) -> Result<(), Error> {
    verify_der(&der(leaf), intermediates, roots, host, now)
}

#[test]
fn accepts_a_good_chain() {
    verify(LEAF, &[INTERMEDIATE], &[ROOT], Some("test.kera.example"), DEC_2026).unwrap();
    verify(LEAF_RSA, &[INTERMEDIATE], &[ROOT], Some("rsa.kera.example"), DEC_2026).unwrap();
    verify(LEAF, &[INTERMEDIATE], &[ROOT], None, DEC_2026).unwrap();
    verify(LEAF, &[INTERMEDIATE], &[ROOT], None, JAN_2025).unwrap();
    verify(LEAF, &[INTERMEDIATE], &[ROOT], None, JAN_2035).unwrap();
}

#[test]
fn takes_intermediates_in_any_order_and_skips_extra_ones() {
    verify(LEAF, &[NOT_A_CA, ROOT, INTERMEDIATE], &[ROOT], Some("test.kera.example"), DEC_2026).unwrap();
}

#[test]
fn matches_host_names() {
    for host in ["test.kera.example", "TEST.Kera.Example", "test.kera.example.", "a.wild.kera.example", "127.0.0.1", "::1", "0:0:0:0:0:0:0:1"] {
        assert_eq!(verify(LEAF, &[INTERMEDIATE], &[ROOT], Some(host), DEC_2026), Ok(()), "{} should match", host);
    }
    for host in ["other.kera.example", "kera.example", "wild.kera.example", "a.b.wild.kera.example", "127.0.0.2", "::2"] {
        let result = verify(LEAF, &[INTERMEDIATE], &[ROOT], Some(host), DEC_2026);
        assert!(matches!(result, Err(Error::CertNotValidForName(_))), "{} should not match: {:?}", host, result);
    }
    // Names that are not names at all are refused before they reach a certificate, as kera-x509 refuses them.
    for host in ["", ".wild.kera.example", "*.wild.kera.example", "test.kera.example..", "[::1]"] {
        assert!(ServerName::try_from(host).is_err(), "{} should not be a server name", host);
    }
}

#[test]
fn refuses_a_wrong_host() {
    let result = verify(LEAF, &[INTERMEDIATE], &[ROOT], Some("evil.example"), DEC_2026);
    assert!(matches!(result, Err(Error::CertNotValidForName(_))), "{:?}", result);
    let result = verify(LEAF_RSA, &[INTERMEDIATE], &[ROOT], Some("127.0.0.1"), DEC_2026);
    assert!(matches!(result, Err(Error::CertNotValidForName(_))), "{:?}", result);
}

#[test]
fn refuses_an_expired_or_early_certificate() {
    let result = verify(EXPIRED, &[INTERMEDIATE], &[ROOT], Some("test.kera.example"), DEC_2026);
    assert!(matches!(result, Err(Error::CertExpired { .. })), "{:?}", result);
    let result = verify(LEAF, &[INTERMEDIATE], &[ROOT], Some("test.kera.example"), JAN_2025 - 1);
    assert!(matches!(result, Err(Error::CertNotValidYet { .. })), "{:?}", result);
    let result = verify(LEAF, &[INTERMEDIATE], &[ROOT], Some("test.kera.example"), JAN_2035 + 1);
    assert!(matches!(result, Err(Error::CertExpired { .. })), "{:?}", result);
}

#[test]
fn refuses_a_bad_signature() {
    let mut forged = der(LEAF).to_vec();
    let last = forged.len() - 1;
    forged[last] ^= 0x01;
    let result = verify_der(&CertificateDer::from(forged), &[INTERMEDIATE], &[ROOT], Some("test.kera.example"), DEC_2026);
    assert_eq!(result, Err(Error::InvalidSignatureForPublicKey));

    let mut renamed = der(LEAF).to_vec();
    let at = renamed.windows(4).rposition(|window| window == b"test").unwrap();
    renamed[at] = b'b';
    let result = verify_der(&CertificateDer::from(renamed), &[INTERMEDIATE], &[ROOT], Some("best.kera.example"), DEC_2026);
    assert_eq!(result, Err(Error::InvalidSignatureForPublicKey));
}

#[test]
fn refuses_an_intermediate_that_is_not_a_ca() {
    let result = verify(UNDER_NOT_A_CA, &[NOT_A_CA], &[ROOT], Some("under.kera.example"), DEC_2026);
    assert_eq!(result, Err(Error::EndEntityUsedAsCa));
}

#[test]
fn refuses_an_unknown_algorithm() {
    // ECDSA with SHA-512, which neither kera-x509 nor these algorithms verify.
    let result = verify(UNKNOWN_ALGORITHM, &[INTERMEDIATE], &[ROOT], Some("test.kera.example"), DEC_2026);
    assert!(matches!(result, Err(Error::UnsupportedSignatureAlgorithm(_))), "{:?}", result);
}

#[test]
fn refuses_a_path_longer_than_path_length_allows() {
    let result = verify(TOO_DEEP_LEAF, &[TOO_DEEP_INTERMEDIATE, INTERMEDIATE], &[ROOT], Some("test.kera.example"), DEC_2026);
    assert_eq!(result, Err(Error::PathLenConstraintViolated));
}

#[test]
fn refuses_a_chain_without_its_intermediate_or_anchor() {
    assert_eq!(verify(LEAF, &[], &[ROOT], Some("test.kera.example"), DEC_2026), Err(Error::UnknownIssuer));
    assert_eq!(verify(LEAF, &[INTERMEDIATE], &[], Some("test.kera.example"), DEC_2026), Err(Error::UnknownIssuer));
}

#[test]
fn refuses_truncated_and_padded_der() {
    let whole = der(LEAF).to_vec();
    for length in 0..whole.len() {
        let prefix = CertificateDer::from(&whole[..length]);
        assert!(EndEntityCert::try_from(&prefix).is_err(), "a prefix of {} bytes was accepted", length);
    }
    let mut longer = whole.clone();
    longer.push(0);
    assert!(EndEntityCert::try_from(&CertificateDer::from(longer)).is_err());
    let mut indefinite = whole.clone();
    indefinite[1] = 0x80;
    assert!(EndEntityCert::try_from(&CertificateDer::from(indefinite)).is_err());
}

#[test]
fn refuses_rfc8448s_self_signed_certificate() {
    // kera-x509 trusts a leaf that is itself an anchor as it is. webpki checks its signature with the anchor's key
    // instead, and RFC 8448's certificate has a 1024-bit RSA key, below the 2048 bits that these algorithms take, as
    // ring's do.
    let result = verify(RFC8448_SERVER, &[], &[RFC8448_SERVER], None, JAN_2018);
    assert_eq!(result, Err(Error::InvalidSignatureForPublicKey));
}

#[test]
fn accepts_a_p384_chain() {
    verify(P384_CHAIN_LEAF, &[P384_INTERMEDIATE], &[P384_ROOT], Some("p384.kera.example"), DEC_2026).unwrap();
    verify(P384_LEAF, &[P384_INTERMEDIATE], &[P384_ROOT], Some("leaf384.kera.example"), DEC_2026).unwrap();
    let result = verify(P384_CHAIN_LEAF, &[P384_INTERMEDIATE], &[ROOT], Some("p384.kera.example"), DEC_2026);
    assert_eq!(result, Err(Error::UnknownIssuer));
    let result = verify(LEAF, &[INTERMEDIATE], &[P384_ROOT], Some("test.kera.example"), DEC_2026);
    assert_eq!(result, Err(Error::UnknownIssuer));
    // Both bundles at once: each leaf finds its own root.
    verify(LEAF, &[INTERMEDIATE, P384_INTERMEDIATE], &[P384_ROOT, ROOT], Some("test.kera.example"), DEC_2026).unwrap();
}

#[test]
fn refuses_a_changed_p384_signature() {
    let mut forged = der(P384_INTERMEDIATE).to_vec();
    let last = forged.len() - 1;
    forged[last] ^= 0x01;
    let intermediates = [CertificateDer::from(forged)];
    let leaf = der(P384_CHAIN_LEAF);
    let root = der(P384_ROOT);
    let anchors = [anchor_from_trusted_cert(&root).unwrap()];
    let end_entity = EndEntityCert::try_from(&leaf).unwrap();
    let sources = [intermediates.as_slice()];
    let algorithms = all_verification_algs();
    let result = PathBuilder::new(&sources, None, &ExtendedKeyUsage::server_auth(), &algorithms, &anchors)
        .build(&end_entity, at(DEC_2026))
        .map(|_| ());
    assert_eq!(result, Err(Error::InvalidSignatureForPublicKey));
}

#[test]
fn refuses_a_p521_anchor() {
    // A P-521 root is an anchor that webpki reads, but nothing here verifies its signatures.
    let root = der(P521_ROOT);
    assert!(anchor_from_trusted_cert(&root).is_ok());
    let result = verify(P384_LEAF, &[P384_INTERMEDIATE], &[P521_ROOT], None, DEC_2026);
    assert_eq!(result, Err(Error::UnknownIssuer));
}

/// An algorithm checks that it fits the key before it checks the signature, and refuses what it cannot read.
#[test]
fn verifies_directly_and_refuses_what_does_not_fit() {
    let leaf = der(P384_LEAF);
    let end_entity = EndEntityCert::try_from(&leaf).unwrap();
    // The leaf's key is P-384, so a P-256 algorithm doesn't fit it.
    let result = end_entity.verify_signature(ecdsa_p256_sha256(), b"message", &[0x30, 0x00]);
    assert!(matches!(result, Err(Error::UnsupportedSignatureAlgorithmForPublicKey(_))), "{:?}", result);
    let result = end_entity.verify_signature(ecdsa_p384_sha384(), b"message", &[0x30, 0x00]);
    assert_eq!(result, Err(Error::InvalidSignatureForPublicKey));
    for algorithm in all_verification_algs() {
        assert!(algorithm.verify_signature(&[], b"message", &[]).is_err(), "{:?} took an empty key", algorithm);
    }
}

/// Checks the KeyUsage PKI's `leaf` through the intermediates named, to its root, for `ku.kera.example`.
fn verify_ku(leaf: &str, intermediates: &[&str]) -> Result<(), Error> {
    let intermediates: Vec<CertificateDer<'static>> = intermediates.iter().map(|hex| CertificateDer::from(from_hex(hex))).collect();
    let roots = [CertificateDer::from(from_hex(KU_ROOT))];
    verify_ders(&CertificateDer::from(from_hex(leaf)), &intermediates, &roots, Some("ku.kera.example"), DEC_2026)
}

/// RFC 5280 (4.2.1.3, and 6.1.4 step (n)): a CA whose KeyUsage leaves out keyCertSign signs no certificate, as
/// upstream's `intermediate_without_key_cert_sign_rejected` checks with rcgen. webpki 0.103 took the path.
#[test]
fn refuses_an_intermediate_without_key_cert_sign() {
    let result = verify_ku(KU_LEAF, &[KU_INTERMEDIATE_CRL_SIGN_ONLY]);
    assert_eq!(result, Err(Error::IssuerNotCertSigner));
    // The same key and name with keyCertSign as well: the leaf's path differs in KeyUsage alone, and is taken.
    verify_ku(KU_LEAF, &[KU_INTERMEDIATE]).unwrap();
    // The refusal ends that path, not the search, so a server that sends both still gets the good one.
    verify_ku(KU_LEAF, &[KU_INTERMEDIATE_CRL_SIGN_ONLY, KU_INTERMEDIATE]).unwrap();
}

/// RFC 5280 (4.2.1.9): keyCertSign is for CAs, so a leaf that asserts it is refused.
#[test]
fn refuses_a_leaf_with_key_cert_sign() {
    let result = verify_ku(KU_LEAF_CERT_SIGN, &[KU_INTERMEDIATE]);
    assert_eq!(result, Err(Error::EndEntityCertHasCertSignKeyUsage));
}

/// RFC 8446 (4.4.2.2): a leaf whose KeyUsage leaves out digitalSignature has a good path, but its key signs nothing
/// that `verify_signature` takes, as kera-tls checks CertificateVerify.
#[test]
fn refuses_a_signature_by_a_leaf_without_digital_signature() {
    verify_ku(KU_LEAF_KEY_AGREEMENT, &[KU_INTERMEDIATE]).unwrap();
    let leaf = CertificateDer::from(from_hex(KU_LEAF_KEY_AGREEMENT));
    let end_entity = EndEntityCert::try_from(&leaf).unwrap();
    let result = end_entity.verify_signature(ecdsa_p256_sha256(), b"message", &[0x30, 0x00]);
    assert_eq!(result, Err(Error::KeyUsageMissingDigitalSignature));
    // KU_LEAF has the same key and asserts digitalSignature, so the same call reaches the signature itself.
    let leaf = CertificateDer::from(from_hex(KU_LEAF));
    let end_entity = EndEntityCert::try_from(&leaf).unwrap();
    let result = end_entity.verify_signature(ecdsa_p256_sha256(), b"message", &[0x30, 0x00]);
    assert_eq!(result, Err(Error::InvalidSignatureForPublicKey));
}
