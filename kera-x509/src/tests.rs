//! Tests over a small PKI made with OpenSSL 3.5 for these tests, and over the server certificate of RFC 8448.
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

use crate::*;
use crate::{der, host, time};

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

const JAN_2025: i64 = 1735689600;
const JAN_2035: i64 = 2051222400;
const JAN_2055: i64 = 2682374400;
const DEC_2026: i64 = 1797724800;
const JAN_2018: i64 = 1514764800;
const JAN_2027: i64 = 1798761600;

fn certificate(pem: &str) -> Certificate {
    Certificate::from_pem(pem).unwrap()
}

fn anchors() -> TrustAnchors {
    TrustAnchors::from_pem(ROOT).unwrap()
}

fn chain(pems: &[&str]) -> Vec<Certificate> {
    pems.iter().map(|pem| certificate(pem)).collect()
}

#[test]
fn reads_a_leaf() {
    let leaf = certificate(LEAF);
    assert_eq!(leaf.version(), 3);
    assert_eq!(leaf.validity(), (JAN_2025, JAN_2035));
    assert_eq!(leaf.signature_algorithm(), SignatureAlgorithm::EcdsaSha256);
    assert!(matches!(leaf.public_key(), PublicKey::P256(_)));
    assert_eq!(leaf.basic_constraints(), Some(BasicConstraints { is_ca: false, path_length: None }));
    assert_eq!(leaf.key_usage(), Some(DIGITAL_SIGNATURE));
    assert!(leaf.allows_server_auth());
    assert!(!leaf.is_ca());
    assert_eq!(leaf.dns_names().to_vec(), vec!["test.kera.example".to_string(), "*.wild.kera.example".to_string()]);
    let mut loopback6 = vec![0u8; 16];
    loopback6[15] = 1;
    assert_eq!(leaf.ip_addresses().to_vec(), vec![vec![127u8, 0, 0, 1], loopback6]);
    assert!(!leaf.has_unknown_critical_extension());
    assert_eq!(leaf.issuer(), certificate(INTERMEDIATE).subject());
}

#[test]
fn reads_the_root_and_the_intermediate() {
    let root = certificate(ROOT);
    // notAfter is in 2055, so it is a GeneralizedTime.
    assert_eq!(root.validity(), (JAN_2025, JAN_2055));
    assert_eq!(root.signature_algorithm(), SignatureAlgorithm::RsaPkcs1Sha256);
    assert!(matches!(root.public_key(), PublicKey::Rsa(_)));
    assert!(root.is_ca());
    assert_eq!(root.subject(), root.issuer());
    root.verify_signed_by(root.public_key()).unwrap();

    let intermediate = certificate(INTERMEDIATE);
    assert_eq!(intermediate.signature_algorithm(), SignatureAlgorithm::RsaPssSha256);
    assert_eq!(intermediate.basic_constraints(), Some(BasicConstraints { is_ca: true, path_length: Some(0) }));
    assert_eq!(intermediate.key_usage(), Some(KEY_CERT_SIGN | (1 << 6)));
    intermediate.verify_signed_by(root.public_key()).unwrap();
    assert_eq!(certificate(LEAF_RSA).signature_algorithm(), SignatureAlgorithm::EcdsaSha384);
    assert_eq!(certificate(NOT_A_CA).signature_algorithm(), SignatureAlgorithm::RsaPkcs1Sha384);
    assert_eq!(certificate(UNKNOWN_ALGORITHM).signature_algorithm(), SignatureAlgorithm::Unsupported);
}

#[test]
fn accepts_a_good_chain() {
    let anchors = anchors();
    verify_server(&chain(&[LEAF, INTERMEDIATE]), &anchors, Some("test.kera.example"), DEC_2026).unwrap();
    verify_server(&chain(&[LEAF_RSA, INTERMEDIATE]), &anchors, Some("rsa.kera.example"), DEC_2026).unwrap();
    // Without a host, only the chain is checked.
    verify_server(&chain(&[LEAF, INTERMEDIATE]), &anchors, None, DEC_2026).unwrap();
    // Both ends of the validity period are inside it.
    verify_server(&chain(&[LEAF, INTERMEDIATE]), &anchors, None, JAN_2025).unwrap();
    verify_server(&chain(&[LEAF, INTERMEDIATE]), &anchors, None, JAN_2035).unwrap();
}

#[test]
fn takes_intermediates_in_any_order_and_skips_extra_ones() {
    let anchors = anchors();
    verify_server(&chain(&[LEAF, NOT_A_CA, ROOT, INTERMEDIATE]), &anchors, Some("test.kera.example"), DEC_2026).unwrap();
}

#[test]
fn matches_host_names() {
    let leaf = certificate(LEAF);
    for host in ["test.kera.example", "TEST.Kera.Example", "test.kera.example.", "a.wild.kera.example", "127.0.0.1", "::1", "[::1]", "0:0:0:0:0:0:0:1"] {
        assert!(leaf.matches_host(host), "{} should match", host);
    }
    for host in [
        "other.kera.example",
        "kera.example",
        "wild.kera.example",
        "a.b.wild.kera.example",
        ".wild.kera.example",
        "*.wild.kera.example",
        "127.0.0.2",
        "::2",
        "",
        "test.kera.example..",
    ] {
        assert!(!leaf.matches_host(host), "{} should not match", host);
    }
}

#[test]
fn refuses_wildcards_that_rfc_6125_does_not_allow() {
    assert!(host::dns_name_matches("*.example.com", "www.example.com"));
    assert!(!host::dns_name_matches("*.com", "example.com"));
    assert!(!host::dns_name_matches("w*.example.com", "www.example.com"));
    assert!(!host::dns_name_matches("*w.example.com", "www.example.com"));
    assert!(!host::dns_name_matches("www.*.com", "www.example.com"));
    assert!(!host::dns_name_matches("*.*.com", "a.example.com"));
    assert!(!host::dns_name_matches("*.example.com", "example.com"));
    assert!(!host::dns_name_matches("", ""));
}

#[test]
fn refuses_a_wrong_host() {
    let result = verify_server(&chain(&[LEAF, INTERMEDIATE]), &anchors(), Some("evil.example"), DEC_2026);
    assert_eq!(result, Err(X509Error::NameMismatch));
    // An IP address never matches a dNSName, and a name never matches an iPAddress.
    let result = verify_server(&chain(&[LEAF_RSA, INTERMEDIATE]), &anchors(), Some("127.0.0.1"), DEC_2026);
    assert_eq!(result, Err(X509Error::NameMismatch));
}

#[test]
fn refuses_an_expired_or_early_certificate() {
    let anchors = anchors();
    let result = verify_server(&chain(&[EXPIRED, INTERMEDIATE]), &anchors, Some("test.kera.example"), DEC_2026);
    assert_eq!(result, Err(X509Error::Expired));
    let result = verify_server(&chain(&[LEAF, INTERMEDIATE]), &anchors, Some("test.kera.example"), JAN_2025 - 1);
    assert_eq!(result, Err(X509Error::NotYetValid));
    let result = verify_server(&chain(&[LEAF, INTERMEDIATE]), &anchors, Some("test.kera.example"), JAN_2035 + 1);
    assert_eq!(result, Err(X509Error::Expired));
}

#[test]
fn refuses_a_bad_signature() {
    let mut der = certificate(LEAF).der().to_vec();
    let last = der.len() - 1;
    der[last] ^= 0x01;
    let forged = Certificate::from_der(&der).unwrap();
    let result = verify_server(&[forged, certificate(INTERMEDIATE)], &anchors(), Some("test.kera.example"), DEC_2026);
    assert_eq!(result, Err(X509Error::BadSignature));

    // A changed name breaks the signature too: here a byte of the dNSName, which comes after the subject's CN.
    let mut der = certificate(LEAF).der().to_vec();
    let at = der.windows(4).rposition(|window| window == b"test").unwrap();
    der[at] = b'b';
    let renamed = Certificate::from_der(&der).unwrap();
    assert!(renamed.matches_host("best.kera.example"));
    let result = verify_server(&[renamed, certificate(INTERMEDIATE)], &anchors(), Some("best.kera.example"), DEC_2026);
    assert_eq!(result, Err(X509Error::BadSignature));
}

#[test]
fn refuses_an_intermediate_that_is_not_a_ca() {
    let result = verify_server(&chain(&[UNDER_NOT_A_CA, NOT_A_CA]), &anchors(), Some("under.kera.example"), DEC_2026);
    assert_eq!(result, Err(X509Error::NotCa));
}

#[test]
fn refuses_an_unknown_algorithm() {
    let result = verify_server(&chain(&[UNKNOWN_ALGORITHM, INTERMEDIATE]), &anchors(), Some("test.kera.example"), DEC_2026);
    assert_eq!(result, Err(X509Error::UnsupportedAlgorithm));
}

#[test]
fn refuses_a_path_longer_than_path_length_allows() {
    let result = verify_server(&chain(&[TOO_DEEP_LEAF, TOO_DEEP_INTERMEDIATE, INTERMEDIATE]), &anchors(), Some("test.kera.example"), DEC_2026);
    assert_eq!(result, Err(X509Error::PathLength));
}

#[test]
fn refuses_a_chain_without_its_intermediate_or_anchor() {
    let result = verify_server(&chain(&[LEAF]), &anchors(), Some("test.kera.example"), DEC_2026);
    assert_eq!(result, Err(X509Error::UnknownIssuer));
    let result = verify_server(&chain(&[LEAF, INTERMEDIATE]), &TrustAnchors::new(), Some("test.kera.example"), DEC_2026);
    assert_eq!(result, Err(X509Error::UnknownIssuer));
    assert_eq!(verify_server(&[], &anchors(), None, DEC_2026), Err(X509Error::NoCertificate));
}

#[test]
fn refuses_truncated_and_padded_der() {
    let der = certificate(LEAF).der().to_vec();
    for length in 0..der.len() {
        assert!(Certificate::from_der(&der[..length]).is_err(), "a prefix of {} bytes was accepted", length);
    }
    let mut longer = der.clone();
    longer.push(0);
    assert!(Certificate::from_der(&longer).is_err());
    // An indefinite length, which BER allows and DER doesn't.
    let mut indefinite = der.clone();
    indefinite[1] = 0x80;
    assert!(Certificate::from_der(&indefinite).is_err());
}

#[test]
fn trusts_a_self_signed_anchor_as_it_is() {
    // RFC 8448's server certificate is self-signed with cA false: trusted as an anchor itself, it passes in its dates.
    let server = certificate(RFC8448_SERVER);
    assert_eq!(server.validity().0, 1469841839);
    let mut anchors = TrustAnchors::new();
    anchors.add(server.clone());
    verify_server(&[server.clone()], &anchors, None, JAN_2018).unwrap();
    assert_eq!(verify_server(&[server.clone()], &anchors, None, JAN_2027), Err(X509Error::Expired));
    // It has no subjectAltName, and the common name "rsa" is never used.
    assert_eq!(verify_server(&[server.clone()], &anchors, Some("rsa"), JAN_2018), Err(X509Error::NameMismatch));
    // Not trusted, it is its own issuer but not a CA.
    assert!(verify_server(&[server], &TrustAnchors::new(), None, JAN_2018).is_err());
}

#[test]
fn reads_a_bundle_and_skips_what_it_cannot_read() {
    let mut text = String::new();
    text.push_str("Kera Test Root\n");
    text.push_str(ROOT);
    text.push_str("-----BEGIN CERTIFICATE-----\nMAA=\n-----END CERTIFICATE-----\n");
    text.push_str(INTERMEDIATE);
    let anchors = TrustAnchors::from_pem(&text).unwrap();
    assert_eq!(anchors.len(), 2);
    assert_eq!(anchors.skipped(), 1);
    assert!(TrustAnchors::from_pem("-----BEGIN CERTIFICATE-----\nMAA=\n").is_err());
    assert!(Certificate::from_pem(&text).is_err());
    assert_eq!(Certificate::all_from_pem(ROOT).unwrap().len(), 1);
}

#[test]
fn reads_times() {
    assert_eq!(time::parse_time(der::UTC_TIME, b"700101000000Z"), Ok(0));
    assert_eq!(time::parse_time(der::UTC_TIME, b"491231235959Z"), Ok(2524607999));
    assert_eq!(time::parse_time(der::UTC_TIME, b"500101000000Z"), Ok(-631152000));
    assert_eq!(time::parse_time(der::GENERALIZED_TIME, b"20240229120000Z"), Ok(1709208000));
    for bad in [&b"20230229120000Z"[..], b"20241301000000Z", b"20240101240000Z", b"2024010100000Z", b"20240101000000+", b"2024010100000aZ"] {
        assert!(time::parse_time(der::GENERALIZED_TIME, bad).is_err());
    }
    assert!(time::parse_time(der::UTC_TIME, b"20240101000000Z").is_err());
}

fn p384_anchors() -> TrustAnchors {
    TrustAnchors::from_pem(P384_ROOT).unwrap()
}

#[test]
fn reads_a_p384_pki() {
    let root = certificate(P384_ROOT);
    assert_eq!(root.signature_algorithm(), SignatureAlgorithm::EcdsaSha384);
    assert!(matches!(root.public_key(), PublicKey::P384(_)));
    root.verify_signed_by(root.public_key()).unwrap();

    let intermediate = certificate(P384_INTERMEDIATE);
    assert_eq!(intermediate.signature_algorithm(), SignatureAlgorithm::EcdsaSha384);
    assert!(matches!(intermediate.public_key(), PublicKey::P384(_)));
    intermediate.verify_signed_by(root.public_key()).unwrap();

    let leaf = certificate(P384_CHAIN_LEAF);
    assert_eq!(leaf.signature_algorithm(), SignatureAlgorithm::EcdsaSha384);
    assert!(matches!(leaf.public_key(), PublicKey::P256(_)));
    leaf.verify_signed_by(intermediate.public_key()).unwrap();

    let leaf384 = certificate(P384_LEAF);
    assert_eq!(leaf384.signature_algorithm(), SignatureAlgorithm::EcdsaSha256);
    assert!(matches!(leaf384.public_key(), PublicKey::P384(_)));
    leaf384.verify_signed_by(intermediate.public_key()).unwrap();

    // Another issuer's key doesn't verify them.
    assert_eq!(leaf.verify_signed_by(root.public_key()), Err(X509Error::BadSignature));
    assert_eq!(intermediate.verify_signed_by(certificate(INTERMEDIATE).public_key()), Err(X509Error::BadSignature));
}

#[test]
fn accepts_a_p384_chain() {
    let p384 = p384_anchors();
    verify_server(&chain(&[P384_CHAIN_LEAF, P384_INTERMEDIATE]), &p384, Some("p384.kera.example"), DEC_2026).unwrap();
    verify_server(&chain(&[P384_LEAF, P384_INTERMEDIATE]), &p384, Some("leaf384.kera.example"), DEC_2026).unwrap();
    // Each PKI's leaves chain only to their own root.
    let result = verify_server(&chain(&[P384_CHAIN_LEAF, P384_INTERMEDIATE]), &anchors(), Some("p384.kera.example"), DEC_2026);
    assert_eq!(result, Err(X509Error::UnknownIssuer));
    let result = verify_server(&chain(&[LEAF, INTERMEDIATE]), &p384, Some("test.kera.example"), DEC_2026);
    assert_eq!(result, Err(X509Error::UnknownIssuer));
}

#[test]
fn refuses_a_changed_p384_signature() {
    // The last byte of the intermediate's DER is the last byte of s in its ECDSA P-384 signature.
    let mut der = certificate(P384_INTERMEDIATE).der().to_vec();
    let last = der.len() - 1;
    der[last] ^= 0x01;
    let forged = Certificate::from_der(&der).unwrap();
    let result = verify_server(&[certificate(P384_CHAIN_LEAF), forged], &p384_anchors(), Some("p384.kera.example"), DEC_2026);
    assert_eq!(result, Err(X509Error::BadSignature));

    let mut der = certificate(P384_LEAF).der().to_vec();
    let at = der.windows(7).rposition(|window| window == b"leaf384").unwrap();
    der[at] = b'b';
    let renamed = Certificate::from_der(&der).unwrap();
    let result = verify_server(&[renamed, certificate(P384_INTERMEDIATE)], &p384_anchors(), Some("beaf384.kera.example"), DEC_2026);
    assert_eq!(result, Err(X509Error::BadSignature));
}

#[test]
fn reads_a_p521_key_as_unsupported() {
    let root = certificate(P521_ROOT);
    assert_eq!(root.public_key(), &PublicKey::Unsupported);
    // ECDSA with SHA-512 is not known either.
    assert_eq!(root.signature_algorithm(), SignatureAlgorithm::Unsupported);
    let leaf = certificate(P384_LEAF);
    let result = verify_signature(root.public_key(), SignatureAlgorithm::EcdsaSha384, leaf.der(), &[0x30, 0x00]);
    assert_eq!(result, Err(X509Error::UnsupportedKey));
}
