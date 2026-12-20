#![allow(clippy::duplicate_mod)]

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use base64::Engine as _;
use base64::engine::general_purpose;
use pki_types::alg_id;

use super::{
    OK_IF_POINT_COMPRESSION_SUPPORTED, SUPPORTED_ALGORITHMS_IN_TESTS, invalid_rsa_signature,
    maybe_rsa, unsupported, unsupported_for_ecdsa, unsupported_for_rsa,
};
use crate::error::{DerTypeId, Error, UnsupportedSignatureAlgorithmForPublicKeyContext};
use crate::verify_cert::Budget;
use crate::{der, signed_data};

macro_rules! test_file_bytes {
    ( $file_name:expr ) => {
        include_bytes!(concat!(
            "../third-party/chromium/data/verify_signed_data/",
            $file_name
        ))
    };
}

// TODO: The expected results need to be modified for SHA-1 deprecation.

fn test_verify_signed_data(file_contents: &[u8]) -> Result<(), Error> {
    let tsd = parse_test_signed_data(file_contents);
    let spki_value = untrusted::Input::from(&tsd.spki);
    let spki_value = spki_value
        .read_all(Error::BadDer, |input| {
            der::expect_tag(input, der::Tag::Sequence)
        })
        .unwrap();

    // we can't use `parse_signed_data` because it requires `data`
    // to be an ASN.1 SEQUENCE, and that isn't the case with
    // Chromium's test data. TODO: The test data set should be
    // expanded with SEQUENCE-wrapped data so that we can actually
    // test `parse_signed_data`.

    let algorithm = untrusted::Input::from(&tsd.algorithm);
    let algorithm = algorithm
        .read_all(
            Error::TrailingData(DerTypeId::SignatureAlgorithm),
            |input| der::expect_tag(input, der::Tag::Sequence),
        )
        .unwrap();

    let signature = untrusted::Input::from(&tsd.signature);
    let signature = signature
        .read_all(Error::TrailingData(DerTypeId::Signature), |input| {
            der::bit_string_with_no_unused_bits(input)
        })
        .unwrap();

    let signed_data = signed_data::SignedData {
        data: untrusted::Input::from(&tsd.data),
        algorithm,
        signature,
    };

    signed_data.verify(
        SUPPORTED_ALGORITHMS_IN_TESTS,
        spki_value,
        &mut Budget::default(),
    )
}

fn test_verify_signed_data_signature_outer(file_contents: &[u8]) -> Result<(), Error> {
    let tsd = parse_test_signed_data(file_contents);
    let signature = untrusted::Input::from(&tsd.signature);
    signature.read_all(Error::TrailingData(DerTypeId::Signature), |input| {
        der::bit_string_with_no_unused_bits(input)
    })?;

    Ok(())
}

fn test_parse_spki_bad_outer(file_contents: &[u8]) -> Result<(), Error> {
    let tsd = parse_test_signed_data(file_contents);
    let spki = untrusted::Input::from(&tsd.spki);
    spki.read_all(Error::BadDer, |input| {
        der::expect_tag(input, der::Tag::Sequence)
    })?;

    Ok(())
}

// XXX: Some of the BadDer tests should have better error codes, maybe?

// XXX: We should have a variant of this test with a SHA-256 digest that gives
// `Error::UnsupportedSignatureAlgorithmForPublicKey`.
#[test]
fn test_ecdsa_prime256v1_sha512_spki_params_null() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ecdsa-prime256v1-sha512-spki-params-null.pem */ b"This is the same test as ecdsa-prime256v1-sha512.pem except the public key's\n\
            algorithm has been tampered with. The parameters for ecPublicKey should be a\n\
            namedCurve, but here they have been replaced by NULL.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MFEwCwYHKoZIzj0CAQUAA0IABJywz2kwPa/HYdTkaHtOzwOebTSrlkr4CBDY1VikqNb3LVEjOhe\n\
            IkgqG7gihlix576MX+3h54pfa0hRtuZX6HHg=\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=2 l=  81 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=  11 cons:  SEQUENCE          \n\
            \x20   4:d=2  hl=2 l=   7 prim:   OBJECT            :id-ecPublicKey\n\
            \x20  13:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  15:d=1  hl=2 l=  66 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MAoGCCqGSM49BAME\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  10 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   8 prim:  OBJECT            :ecdsa-with-SHA512\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            bikyFTMBpO72gOZCiSmtrpiMEI1mijH/VdBImUfXX/gaRr+J6E1kAfAjvm6HaI+814TXhcqEZzV\n\
            SSstS0ARSyEBApHnnzDMJNkQdk7vnIqlDKm4dsRK1yUA7ECcssTR/1hnUY/ep0iOtdv3gbYpog1\n\
            APuEMjWr/5jiQb37VTjD4=\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A0cAMEQCIEufkeQoUocmGh0ckjz2Gc1SwXXP5/G+YKUljGEDSLo9AiAoxF+QHXHEGymGOOwNaoX\n\
            X/LDDO7/sWpyBCEa2OSiahA==\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=2 l=  71 prim: BIT STRING        \n"),
        Err(unsupported_for_ecdsa(
            &alg_id::ECDSA_SHA512,
            /* bytes of ../tests/signatures/alg-id-ecpublickey-params-null.der */ b"\x06\x07*\x86H\xce=\x02\x01\x05\x00"
        ))
    );
}

#[test]
fn test_ecdsa_prime256v1_sha512_unused_bits_signature() {
    assert_eq!(
        test_verify_signed_data_signature_outer(/* bytes of ../third-party/chromium/data/verify_signed_data/ecdsa-prime256v1-sha512-unused-bits-signature.pem */ b"This is the same test as ecdsa-prime256v1-sha512.pem, however the SIGNATURE has\n\
            been changed to a (valid) BIT STRING containing two unused bits.\n\
            \n\
            Note that the last two bits of the original signature were 0, so the\n\
            DER-encoded bytes portion of the mutated BIT STRING remains the same. All that\n\
            changes is the octet at the start which indicates the number of unused bits.\n\
            \n\
            In other words SIGNATURE changes from:\n\
            \x20 03 47 00 30 ... 84\n\
            To:\n\
            \x20 03 47 02 30 ... 84\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEnLDPaTA9r8dh1ORoe07PA55tNKuWSvgIENjVWKS\n\
            o1vctUSM6F4iSCobuCKGWLHnvoxf7eHnil9rSFG25lfoceA==\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=2 l=  89 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=  19 cons:  SEQUENCE          \n\
            \x20   4:d=2  hl=2 l=   7 prim:   OBJECT            :id-ecPublicKey\n\
            \x20  13:d=2  hl=2 l=   8 prim:   OBJECT            :prime256v1\n\
            \x20  23:d=1  hl=2 l=  66 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MAoGCCqGSM49BAME\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  10 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   8 prim:  OBJECT            :ecdsa-with-SHA512\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            bikyFTMBpO72gOZCiSmtrpiMEI1mijH/VdBImUfXX/gaRr+J6E1kAfAjvm6HaI+814TXhcqEZzV\n\
            SSstS0ARSyEBApHnnzDMJNkQdk7vnIqlDKm4dsRK1yUA7ECcssTR/1hnUY/ep0iOtdv3gbYpog1\n\
            APuEMjWr/5jiQb37VTjD4=\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A0cCMEQCIEufkeQoUocmGh0ckjz2Gc1SwXXP5/G+YKUljGEDSLo9AiAoxF+QHXHEGymGOOwNaoX\n\
            X/LDDO7/sWpyBCEa2OSiahA==\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=2 l=  71 prim: BIT STRING        \n"),
        Err(Error::BadDer)
    );
}

// XXX: We should have a variant of this test with a SHA-256 digest that gives
// `Error::UnsupportedSignatureAlgorithmForPublicKey`.
#[test]
fn test_ecdsa_prime256v1_sha512_using_ecdh_key() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ecdsa-prime256v1-sha512-using-ecdh-key.pem */ b"This uses the same test data as ecdsa-prime256v1-sha512.pem, HOWEVER the\n\
            algorithm OID for the public key has been changed from id-ecPublicKey\n\
            (1.2.840.10045.2.1) to id-ecDH (1.3.132.1.12)\n\
            \n\
            This test should fail because the public key's algorithm does not match that of\n\
            the signature algorithm.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MFcwEQYFK4EEAQwGCCqGSM49AwEHA0IABJywz2kwPa/HYdTkaHtOzwOebTSrlkr4CBDY1VikqNb\n\
            3LVEjOheIkgqG7gihlix576MX+3h54pfa0hRtuZX6HHg=\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=2 l=  87 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=  17 cons:  SEQUENCE          \n\
            \x20   4:d=2  hl=2 l=   5 prim:   OBJECT            :1.3.132.1.12\n\
            \x20  11:d=2  hl=2 l=   8 prim:   OBJECT            :prime256v1\n\
            \x20  21:d=1  hl=2 l=  66 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MAoGCCqGSM49BAME\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  10 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   8 prim:  OBJECT            :ecdsa-with-SHA512\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            bikyFTMBpO72gOZCiSmtrpiMEI1mijH/VdBImUfXX/gaRr+J6E1kAfAjvm6HaI+814TXhcqEZzV\n\
            SSstS0ARSyEBApHnnzDMJNkQdk7vnIqlDKm4dsRK1yUA7ECcssTR/1hnUY/ep0iOtdv3gbYpog1\n\
            APuEMjWr/5jiQb37VTjD4=\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A0cAMEQCIEufkeQoUocmGh0ckjz2Gc1SwXXP5/G+YKUljGEDSLo9AiAoxF+QHXHEGymGOOwNaoX\n\
            X/LDDO7/sWpyBCEa2OSiahA==\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=2 l=  71 prim: BIT STRING        \n"),
        Err(unsupported_for_ecdsa(
            &alg_id::ECDSA_SHA512,
            /* bytes of ../tests/signatures/alg-ecdh-secp256r1.der */ b"\x06\x05+\x81\x04\x01\x0c\x06\x08*\x86H\xce=\x03\x01\x07"
        ))
    );
}

// XXX: We should have a variant of this test with a SHA-256 digest that gives
// `Error::UnsupportedSignatureAlgorithmForPublicKey`.
#[test]
fn test_ecdsa_prime256v1_sha512_using_ecmqv_key() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ecdsa-prime256v1-sha512-using-ecmqv-key.pem */ b"This uses the same test data as ecdsa-prime256v1-sha512.pem, HOWEVER the\n\
            algorithm OID for the public key has been changed from id-ecPublicKey\n\
            (1.2.840.10045.2.1) to id-ecMQV (1.3.132.1.13)\n\
            \n\
            This test should fail because the public key's algorithm does not match that of\n\
            the signature algorithm.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MFcwEQYFK4EEAQ0GCCqGSM49AwEHA0IABJywz2kwPa/HYdTkaHtOzwOebTSrlkr4CBDY1VikqNb\n\
            3LVEjOheIkgqG7gihlix576MX+3h54pfa0hRtuZX6HHg=\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=2 l=  87 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=  17 cons:  SEQUENCE          \n\
            \x20   4:d=2  hl=2 l=   5 prim:   OBJECT            :1.3.132.1.13\n\
            \x20  11:d=2  hl=2 l=   8 prim:   OBJECT            :prime256v1\n\
            \x20  21:d=1  hl=2 l=  66 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MAoGCCqGSM49BAME\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  10 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   8 prim:  OBJECT            :ecdsa-with-SHA512\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            bikyFTMBpO72gOZCiSmtrpiMEI1mijH/VdBImUfXX/gaRr+J6E1kAfAjvm6HaI+814TXhcqEZzV\n\
            SSstS0ARSyEBApHnnzDMJNkQdk7vnIqlDKm4dsRK1yUA7ECcssTR/1hnUY/ep0iOtdv3gbYpog1\n\
            APuEMjWr/5jiQb37VTjD4=\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A0cAMEQCIEufkeQoUocmGh0ckjz2Gc1SwXXP5/G+YKUljGEDSLo9AiAoxF+QHXHEGymGOOwNaoX\n\
            X/LDDO7/sWpyBCEa2OSiahA==\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=2 l=  71 prim: BIT STRING        \n"),
        Err(unsupported_for_ecdsa(
            &alg_id::ECDSA_SHA512,
            /* bytes of ../tests/signatures/alg-ecmqv-secp256r1.der */ b"\x06\x05+\x81\x04\x01\x0d\x06\x08*\x86H\xce=\x03\x01\x07"
        ))
    );
}

#[test]
fn test_ecdsa_prime256v1_sha512_using_rsa_algorithm() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ecdsa-prime256v1-sha512-using-rsa-algorithm.pem */ b"This test specified a valid ECDSA signature and EC key (the same as ecdsa-prime256v1-sha512.pem)\n\
            \n\
            The problem however is the signature algorithm is indicated as being RSA PKCS#1 v1.5.\n\
            \n\
            Signature verification consequently should fail.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEnLDPaTA9r8dh1ORoe07PA55tNKuWSvgIENjVWKS\n\
            o1vctUSM6F4iSCobuCKGWLHnvoxf7eHnil9rSFG25lfoceA==\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=2 l=  89 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=  19 cons:  SEQUENCE          \n\
            \x20   4:d=2  hl=2 l=   7 prim:   OBJECT            :id-ecPublicKey\n\
            \x20  13:d=2  hl=2 l=   8 prim:   OBJECT            :prime256v1\n\
            \x20  23:d=1  hl=2 l=  66 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBDQUA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :sha512WithRSAEncryption\n\
            \x20  13:d=1  hl=2 l=   0 prim:  NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            bikyFTMBpO72gOZCiSmtrpiMEI1mijH/VdBImUfXX/gaRr+J6E1kAfAjvm6HaI+814TXhcqEZzV\n\
            SSstS0ARSyEBApHnnzDMJNkQdk7vnIqlDKm4dsRK1yUA7ECcssTR/1hnUY/ep0iOtdv3gbYpog1\n\
            APuEMjWr/5jiQb37VTjD4=\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A0cAMEQCIEufkeQoUocmGh0ckjz2Gc1SwXXP5/G+YKUljGEDSLo9AiAoxF+QHXHEGymGOOwNaoX\n\
            X/LDDO7/sWpyBCEa2OSiahA==\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=2 l=  71 prim: BIT STRING        \n",),
        Err(unsupported_for_rsa(
            &alg_id::RSA_PKCS1_SHA512,
            &alg_id::ECDSA_P256,
        ))
    );
}

// XXX: We should have a variant of this test with a SHA-256 digest that gives
// `Error::InvalidSignatureForPublicKey`.
#[test]
fn test_ecdsa_prime256v1_sha512_wrong_signature_format() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ecdsa-prime256v1-sha512-wrong-signature-format.pem */ b"This is the same as ecdsa-prime256v1-sha512.pem, except the signature is wrong.\n\
            \n\
            Rather than encoding the signature into a DER-encoded Ecdsa-Sig-Value, it is a\n\
            concatenation of the r and s values. This is the format that WebCrypto uses for\n\
            ECDSA signature, but not what is used for digital signatures.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEnLDPaTA9r8dh1ORoe07PA55tNKuWSvgIENjVWKS\n\
            o1vctUSM6F4iSCobuCKGWLHnvoxf7eHnil9rSFG25lfoceA==\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=2 l=  89 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=  19 cons:  SEQUENCE          \n\
            \x20   4:d=2  hl=2 l=   7 prim:   OBJECT            :id-ecPublicKey\n\
            \x20  13:d=2  hl=2 l=   8 prim:   OBJECT            :prime256v1\n\
            \x20  23:d=1  hl=2 l=  66 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MAoGCCqGSM49BAME\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  10 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   8 prim:  OBJECT            :ecdsa-with-SHA512\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            bikyFTMBpO72gOZCiSmtrpiMEI1mijH/VdBImUfXX/gaRr+J6E1kAfAjvm6HaI+814TXhcqEZzV\n\
            SSstS0ARSyEBApHnnzDMJNkQdk7vnIqlDKm4dsRK1yUA7ECcssTR/1hnUY/ep0iOtdv3gbYpog1\n\
            APuEMjWr/5jiQb37VTjD4=\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A0EAS5+R5ChShyYaHRySPPYZzVLBdc/n8b5gpSWMYQNIuj0oxF+QHXHEGymGOOwNaoXX/LDDO7/\n\
            sWpyBCEa2OSiahA==\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=2 l=  65 prim: BIT STRING        \n"),
        Err(unsupported_for_ecdsa(
            &alg_id::ECDSA_SHA512,
            &alg_id::ECDSA_P256,
        ))
    );
}

// Differs from Chromium because we don't support P-256 with SHA-512.
#[test]
fn test_ecdsa_prime256v1_sha512() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ecdsa-prime256v1-sha512.pem */ b"The key, message, and signature come from:\n\
            http://csrc.nist.gov/groups/STM/cavp/documents/dss/186-3ecdsatestvectors.zip (SigVer.rsp)\n\
            \n\
            The algorithm DER was synthesized to match, and the signature (provided as an r\n\
            and s tuple) was encoded into a Ecdsa-Sig-Value and then a BIT STRING.\n\
            \n\
            It uses ECDSA verification, using curve prime256v1 and SHA-512\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEnLDPaTA9r8dh1ORoe07PA55tNKuWSvgIENjVWKS\n\
            o1vctUSM6F4iSCobuCKGWLHnvoxf7eHnil9rSFG25lfoceA==\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=2 l=  89 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=  19 cons:  SEQUENCE          \n\
            \x20   4:d=2  hl=2 l=   7 prim:   OBJECT            :id-ecPublicKey\n\
            \x20  13:d=2  hl=2 l=   8 prim:   OBJECT            :prime256v1\n\
            \x20  23:d=1  hl=2 l=  66 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MAoGCCqGSM49BAME\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  10 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   8 prim:  OBJECT            :ecdsa-with-SHA512\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            bikyFTMBpO72gOZCiSmtrpiMEI1mijH/VdBImUfXX/gaRr+J6E1kAfAjvm6HaI+814TXhcqEZzV\n\
            SSstS0ARSyEBApHnnzDMJNkQdk7vnIqlDKm4dsRK1yUA7ECcssTR/1hnUY/ep0iOtdv3gbYpog1\n\
            APuEMjWr/5jiQb37VTjD4=\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A0cAMEQCIEufkeQoUocmGh0ckjz2Gc1SwXXP5/G+YKUljGEDSLo9AiAoxF+QHXHEGymGOOwNaoX\n\
            X/LDDO7/sWpyBCEa2OSiahA==\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=2 l=  71 prim: BIT STRING        \n"),
        Err(unsupported_for_ecdsa(
            &alg_id::ECDSA_SHA512,
            &alg_id::ECDSA_P256,
        ))
    );
}

#[test]
fn test_ecdsa_secp384r1_sha256_corrupted_data() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ecdsa-secp384r1-sha256-corrupted-data.pem */ b"This is the same test as ecdsa-secp384r1-sha256.pem, except the DATA section\n\
            has been corrupted. The third byte has been set to 0.\n\
            \n\
            This signature should NOT verify successfully.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEXFhBi+WKXuxeK9yCbC9jqEchwjCNsQ4RXAsJ07oHZ+Q\n\
            qz55cNIY5BAhcQ0QYY5jv9BimGL9SuhUuOSuS3Pn9rrsIFGcFsihy4kDr8rq5+7RbN8bV057gW5\n\
            emYjLtvDsQ\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=2 l= 118 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=  16 cons:  SEQUENCE          \n\
            \x20   4:d=2  hl=2 l=   7 prim:   OBJECT            :id-ecPublicKey\n\
            \x20  13:d=2  hl=2 l=   5 prim:   OBJECT            :secp384r1\n\
            \x20  20:d=1  hl=2 l=  98 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MAoGCCqGSM49BAMC\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  10 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   8 prim:  OBJECT            :ecdsa-with-SHA256\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            MIIA6KADAgECAgkAtUVxft6/Vc0wCgYIKoZIzj0EAwIwbzELMAkGA1UEBhMCQVUxEzARBgNVBAg\n\
            MClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0ZDEMMAoGA1UEAw\n\
            wDYWhhMRowGAYJKoZIhvcNAQkBFgtzdXBAZm9vLmNvbTAeFw0xNTA3MDIwMDM4MTRaFw0xNjA3M\n\
            DEwMDM4MTRaMG8xCzAJBgNVBAYTAkFVMRMwEQYDVQQIDApTb21lLVN0YXRlMSEwHwYDVQQKDBhJ\n\
            bnRlcm5ldCBXaWRnaXRzIFB0eSBMdGQxDDAKBgNVBAMMA2FoYTEaMBgGCSqGSIb3DQEJARYLc3V\n\
            wQGZvby5jb20wdjAQBgcqhkjOPQIBBgUrgQQAIgNiAARcWEGL5Ype7F4r3IJsL2OoRyHCMI2xDh\n\
            FcCwnTugdn5CrPnlw0hjkECFxDRBhjmO/0GKYYv1K6FS45K5Lc+f2uuwgUZwWyKHLiQOvyurn7t\n\
            Fs3xtXTnuBbl6ZiMu28OxCjUDBOMB0GA1UdDgQWBBR6nDgtPalG2JvSlWzdGRCi/Cu7NjAfBgNV\n\
            HSMEGDAWgBR6nDgtPalG2JvSlWzdGRCi/Cu7NjAMBgNVHRMEBTADAQH/\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A2kAMGYCMQCDwMSZVJZ8qThiNTV7VX57m8fdNnNS6cXIjRYoh4SozlYWmWGh87nhmJJCeD16jVM\n\
            CMQDkroAY8oNi8RxLUor+LozhhVgu24tu6lcp4MP8H3Zy8bBea5HerAd1AqJp3Ox7KDU=\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=2 l= 105 prim: BIT STRING        \n"),
        Err(Error::InvalidSignatureForPublicKey)
    );
}

#[test]
fn test_ecdsa_secp384r1_sha256() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ecdsa-secp384r1-sha256.pem */ b"This test data was produced by creating a self-signed EC cert using OpenSSL,\n\
            and then extracting the relevant fields.\n\
            \n\
            It uses ECDSA with curve secp384r1 an SHA-256.\n\
            \n\
            (1) Generate self-signed certificate\n\
            \n\
            \x20 openssl ecparam -out ec_key.pem -name secp384r1 -genkey \n\
            \x20 openssl req -new -key ec_key.pem -x509 -nodes -days 365 -out cert.pem\n\
            \n\
            (2) Extract public key\n\
            \n\
            \x20 openssl x509 -in cert.pem -pubkey -noout > pubkey.pem\n\
            \x20 cat pubkey.pem\n\
            \n\
            (3) Extract signed data (tbsCertificate)\n\
            \n\
            \x20 openssl asn1parse -in cert.pem -out tbs -noout -strparse 4\n\
            \x20 base64 tbs\n\
            \n\
            (4) Extract signature algorithm\n\
            \n\
            \x20 # Find the offset of the signature algorithm near the end (496 in this case)\n\
            \x20 openssl asn1parse -in cert.pem\n\
            \n\
            \x20 openssl asn1parse -in cert.pem -out alg -noout -strparse 496\n\
            \x20 base64 alg\n\
            \n\
            (5) Extract the signature\n\
            \n\
            \x20 # Find the final offset of BIT STRING (508 in this case)\n\
            \x20 openssl asn1parse -in cert.pem\n\
            \n\
            \x20 openssl asn1parse -in cert.pem -out sig -noout -strparse 508\n\
            \x20 base64 sig\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEXFhBi+WKXuxeK9yCbC9jqEchwjCNsQ4RXAsJ07oHZ+Q\n\
            qz55cNIY5BAhcQ0QYY5jv9BimGL9SuhUuOSuS3Pn9rrsIFGcFsihy4kDr8rq5+7RbN8bV057gW5\n\
            emYjLtvDsQ\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=2 l= 118 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=  16 cons:  SEQUENCE          \n\
            \x20   4:d=2  hl=2 l=   7 prim:   OBJECT            :id-ecPublicKey\n\
            \x20  13:d=2  hl=2 l=   5 prim:   OBJECT            :secp384r1\n\
            \x20  20:d=1  hl=2 l=  98 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MAoGCCqGSM49BAMC\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  10 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   8 prim:  OBJECT            :ecdsa-with-SHA256\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            MIIB6KADAgECAgkAtUVxft6/Vc0wCgYIKoZIzj0EAwIwbzELMAkGA1UEBhMCQVUxEzARBgNVBAg\n\
            MClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0ZDEMMAoGA1UEAw\n\
            wDYWhhMRowGAYJKoZIhvcNAQkBFgtzdXBAZm9vLmNvbTAeFw0xNTA3MDIwMDM4MTRaFw0xNjA3M\n\
            DEwMDM4MTRaMG8xCzAJBgNVBAYTAkFVMRMwEQYDVQQIDApTb21lLVN0YXRlMSEwHwYDVQQKDBhJ\n\
            bnRlcm5ldCBXaWRnaXRzIFB0eSBMdGQxDDAKBgNVBAMMA2FoYTEaMBgGCSqGSIb3DQEJARYLc3V\n\
            wQGZvby5jb20wdjAQBgcqhkjOPQIBBgUrgQQAIgNiAARcWEGL5Ype7F4r3IJsL2OoRyHCMI2xDh\n\
            FcCwnTugdn5CrPnlw0hjkECFxDRBhjmO/0GKYYv1K6FS45K5Lc+f2uuwgUZwWyKHLiQOvyurn7t\n\
            Fs3xtXTnuBbl6ZiMu28OxCjUDBOMB0GA1UdDgQWBBR6nDgtPalG2JvSlWzdGRCi/Cu7NjAfBgNV\n\
            HSMEGDAWgBR6nDgtPalG2JvSlWzdGRCi/Cu7NjAMBgNVHRMEBTADAQH/\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A2kAMGYCMQCDwMSZVJZ8qThiNTV7VX57m8fdNnNS6cXIjRYoh4SozlYWmWGh87nhmJJCeD16jVM\n\
            CMQDkroAY8oNi8RxLUor+LozhhVgu24tu6lcp4MP8H3Zy8bBea5HerAd1AqJp3Ox7KDU=\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=2 l= 105 prim: BIT STRING        \n"),
        Ok(())
    );
}

#[test]
fn test_ecdsa_using_rsa_key() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ecdsa-using-rsa-key.pem */ b"This test specifies an ECDSA signature algorithm (and a valid ecdsa signature),\n\
            HOWEVER it provides an RSA key. Verification should fail.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQClbkoOcBAXWJpRh9x+qEHRVvLsDjatUqRN/rH\n\
            mH3rZkdjFEFb/7bFitMDyg6EqiKOU3/Umq3KRy7MHzqv84LHf1c2VCAltWyuLbfXWce9jd8CSHL\n\
            I8Jwpw4lmOb/idGfEFrMLT8Ms18pKA4Thrb2TE7yLh4fINDOjP+yJJvZohNwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 159 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  16:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  18:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MAoGCCqGSM49BAMC\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  10 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   8 prim:  OBJECT            :ecdsa-with-SHA256\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            MIIB6KADAgECAgkAtUVxft6/Vc0wCgYIKoZIzj0EAwIwbzELMAkGA1UEBhMCQVUxEzARBgNVBAg\n\
            MClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0ZDEMMAoGA1UEAw\n\
            wDYWhhMRowGAYJKoZIhvcNAQkBFgtzdXBAZm9vLmNvbTAeFw0xNTA3MDIwMDM4MTRaFw0xNjA3M\n\
            DEwMDM4MTRaMG8xCzAJBgNVBAYTAkFVMRMwEQYDVQQIDApTb21lLVN0YXRlMSEwHwYDVQQKDBhJ\n\
            bnRlcm5ldCBXaWRnaXRzIFB0eSBMdGQxDDAKBgNVBAMMA2FoYTEaMBgGCSqGSIb3DQEJARYLc3V\n\
            wQGZvby5jb20wdjAQBgcqhkjOPQIBBgUrgQQAIgNiAARcWEGL5Ype7F4r3IJsL2OoRyHCMI2xDh\n\
            FcCwnTugdn5CrPnlw0hjkECFxDRBhjmO/0GKYYv1K6FS45K5Lc+f2uuwgUZwWyKHLiQOvyurn7t\n\
            Fs3xtXTnuBbl6ZiMu28OxCjUDBOMB0GA1UdDgQWBBR6nDgtPalG2JvSlWzdGRCi/Cu7NjAfBgNV\n\
            HSMEGDAWgBR6nDgtPalG2JvSlWzdGRCi/Cu7NjAMBgNVHRMEBTADAQH/\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A2kAMGYCMQCDwMSZVJZ8qThiNTV7VX57m8fdNnNS6cXIjRYoh4SozlYWmWGh87nhmJJCeD16jVM\n\
            CMQDkroAY8oNi8RxLUor+LozhhVgu24tu6lcp4MP8H3Zy8bBea5HerAd1AqJp3Ox7KDU=\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=2 l= 105 prim: BIT STRING        \n"),
        Err(Error::UnsupportedSignatureAlgorithmForPublicKey(
            UnsupportedSignatureAlgorithmForPublicKeyContext {
                #[cfg(feature = "alloc")]
                signature_algorithm_id: alg_id::ECDSA_SHA256.as_ref().to_vec(),
                #[cfg(feature = "alloc")]
                public_key_algorithm_id: alg_id::RSA_ENCRYPTION.as_ref().to_vec(),
            }
        ))
    );
}

#[test]
fn test_rsa_pkcs1_sha1_bad_key_der_length() {
    assert_eq!(
        test_parse_spki_bad_outer(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pkcs1-sha1-bad-key-der-length.pem */ b"Same test as rsa-pkcs1-sha1.pem except the length of the first SEQUENCE has\n\
            been increased by 2 (which makes it invalid).\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIOfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQClbkoOcBAXWJpRh9x+qEHRVvLsDjatUqRN/rH\n\
            mH3rZkdjFEFb/7bFitMDyg6EqiKOU3/Umq3KRy7MHzqv84LHf1c2VCAltWyuLbfXWce9jd8CSHL\n\
            I8Jwpw4lmOb/idGfEFrMLT8Ms18pKA4Thrb2TE7yLh4fINDOjP+yJJvZohNwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            Error in encoding\n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBBQUA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :sha1WithRSAEncryption\n\
            \x20  13:d=1  hl=2 l=   0 prim:  NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            zch9oiPXht87ReC7vHITJtHuKvgGzDFUdcxvDZxm4bYjcdRc4jkuGskoRMMQEC8Vag2NUsH0xAu\n\
            jqmUJV4bLdpdXplY7qVj+0LzJhOi1F6PV9RWyO4pB50qoZ2k/kN+wYabobfqu5kRywA5fIJRXKc\n\
            vr538Gznjgj0CY+6QfnWGTwDF+i2DUtghKy0LSnjgIo7w3LYXjMRcPy/fMctC3HClmSLOk0Q9BY\n\
            pXQgHqmJcqydE/Z6o/SI8QlNwKYKL0WvgJUbxMP0uM7k20mduCK7RtzMYt1CgFn0A==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBAGvDoGZWhCkwokfjDVhktNgZI2unxollhirX28TiSvKOhrtTHwM1i+X7dHd8YIb4UMrviT8\n\
            Nb8wtDJHsATaTtOoAuAzUmqxOy1+JEa/lOa2kqPOCPR0T5HLRSQVHxlnHYX89JAh9228rcglhZ/\n\
            wJfKsY6aRY/LY0zc6O41iUxITX\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(Error::BadDer)
    );
}

#[test]
fn test_rsa_pkcs1_sha1_bad_key_der_null() {
    assert_eq!(
        test_parse_spki_bad_outer(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pkcs1-sha1-bad-key-der-null.pem */ b"Same test as rsa-pkcs1-sha1.pem except an extra NULL (0x05, 0x00) has been\n\
            appended to the SPKI.\n\
            \n\
            The DER can still be parsed, however it should fail due to the unconsumed data\n\
            at the end.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQClbkoOcBAXWJpRh9x+qEHRVvLsDjatUqRN/rH\n\
            mH3rZkdjFEFb/7bFitMDyg6EqiKOU3/Umq3KRy7MHzqv84LHf1c2VCAltWyuLbfXWce9jd8CSHL\n\
            I8Jwpw4lmOb/idGfEFrMLT8Ms18pKA4Thrb2TE7yLh4fINDOjP+yJJvZohNwIDAQABBQA=\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 159 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  16:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  18:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \x20 162:d=0  hl=2 l=   0 prim: NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBBQUA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :sha1WithRSAEncryption\n\
            \x20  13:d=1  hl=2 l=   0 prim:  NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            zch9oiPXht87ReC7vHITJtHuKvgGzDFUdcxvDZxm4bYjcdRc4jkuGskoRMMQEC8Vag2NUsH0xAu\n\
            jqmUJV4bLdpdXplY7qVj+0LzJhOi1F6PV9RWyO4pB50qoZ2k/kN+wYabobfqu5kRywA5fIJRXKc\n\
            vr538Gznjgj0CY+6QfnWGTwDF+i2DUtghKy0LSnjgIo7w3LYXjMRcPy/fMctC3HClmSLOk0Q9BY\n\
            pXQgHqmJcqydE/Z6o/SI8QlNwKYKL0WvgJUbxMP0uM7k20mduCK7RtzMYt1CgFn0A==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBAGvDoGZWhCkwokfjDVhktNgZI2unxollhirX28TiSvKOhrtTHwM1i+X7dHd8YIb4UMrviT8\n\
            Nb8wtDJHsATaTtOoAuAzUmqxOy1+JEa/lOa2kqPOCPR0T5HLRSQVHxlnHYX89JAh9228rcglhZ/\n\
            wJfKsY6aRY/LY0zc6O41iUxITX\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(Error::BadDer)
    );
}

#[test]
fn test_rsa_pkcs1_sha1_key_params_absent() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pkcs1-sha1-key-params-absent.pem */ b"Same test as rsa-pkcs1-sha1.pem, except the SPKI has been modified so the\n\
            algorithm parameters are absent rather than NULL.\n\
            \n\
            This should fail because RFC 3279 says the parameters MUST be NULL.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGdMAsGCSqGSIb3DQEBAQOBjQAwgYkCgYEApW5KDnAQF1iaUYfcfqhB0Vby7A42rVKkTf6x5h9\n\
            62ZHYxRBW/+2xYrTA8oOhKoijlN/1JqtykcuzB86r/OCx39XNlQgJbVsri2311nHvY3fAkhyyPC\n\
            cKcOJZjm/4nRnxBazC0/DLNfKSgOE4a29kxO8i4eHyDQzoz/siSb2aITcCAwEAAQ==\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 157 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  11 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  16:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBBQUA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :sha1WithRSAEncryption\n\
            \x20  13:d=1  hl=2 l=   0 prim:  NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            zch9oiPXht87ReC7vHITJtHuKvgGzDFUdcxvDZxm4bYjcdRc4jkuGskoRMMQEC8Vag2NUsH0xAu\n\
            jqmUJV4bLdpdXplY7qVj+0LzJhOi1F6PV9RWyO4pB50qoZ2k/kN+wYabobfqu5kRywA5fIJRXKc\n\
            vr538Gznjgj0CY+6QfnWGTwDF+i2DUtghKy0LSnjgIo7w3LYXjMRcPy/fMctC3HClmSLOk0Q9BY\n\
            pXQgHqmJcqydE/Z6o/SI8QlNwKYKL0WvgJUbxMP0uM7k20mduCK7RtzMYt1CgFn0A==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBAGvDoGZWhCkwokfjDVhktNgZI2unxollhirX28TiSvKOhrtTHwM1i+X7dHd8YIb4UMrviT8\n\
            Nb8wtDJHsATaTtOoAuAzUmqxOy1+JEa/lOa2kqPOCPR0T5HLRSQVHxlnHYX89JAh9228rcglhZ/\n\
            wJfKsY6aRY/LY0zc6O41iUxITX\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported(/* bytes of ../tests/signatures/alg-rsae-sha1.der */ b"\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x05\x05\x00"))
    );
}

#[test]
fn test_rsa_pkcs1_sha1_using_pss_key_no_params() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pkcs1-sha1-using-pss-key-no-params.pem */ b"This is the same test as rsa-pkcs1-sha1.pem, except the SPKI has been modified\n\
            so that the key algorithm is rsaPss (1.2.840.113549.1.1.10) with absent\n\
            parameters.\n\
            \n\
            Subsequently this should fail, as a PSS key should not be used with a signature\n\
            algorithm for PKCS#1 v1.5.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGdMAsGCSqGSIb3DQEBCgOBjQAwgYkCgYEApW5KDnAQF1iaUYfcfqhB0Vby7A42rVKkTf6x5h9\n\
            62ZHYxRBW/+2xYrTA8oOhKoijlN/1JqtykcuzB86r/OCx39XNlQgJbVsri2311nHvY3fAkhyyPC\n\
            cKcOJZjm/4nRnxBazC0/DLNfKSgOE4a29kxO8i4eHyDQzoz/siSb2aITcCAwEAAQ==\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 157 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  11 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsassaPss\n\
            \x20  16:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBBQUA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :sha1WithRSAEncryption\n\
            \x20  13:d=1  hl=2 l=   0 prim:  NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            zch9oiPXht87ReC7vHITJtHuKvgGzDFUdcxvDZxm4bYjcdRc4jkuGskoRMMQEC8Vag2NUsH0xAu\n\
            jqmUJV4bLdpdXplY7qVj+0LzJhOi1F6PV9RWyO4pB50qoZ2k/kN+wYabobfqu5kRywA5fIJRXKc\n\
            vr538Gznjgj0CY+6QfnWGTwDF+i2DUtghKy0LSnjgIo7w3LYXjMRcPy/fMctC3HClmSLOk0Q9BY\n\
            pXQgHqmJcqydE/Z6o/SI8QlNwKYKL0WvgJUbxMP0uM7k20mduCK7RtzMYt1CgFn0A==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBAGvDoGZWhCkwokfjDVhktNgZI2unxollhirX28TiSvKOhrtTHwM1i+X7dHd8YIb4UMrviT8\n\
            Nb8wtDJHsATaTtOoAuAzUmqxOy1+JEa/lOa2kqPOCPR0T5HLRSQVHxlnHYX89JAh9228rcglhZ/\n\
            wJfKsY6aRY/LY0zc6O41iUxITX\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported(/* bytes of ../tests/signatures/alg-rsae-sha1.der */ b"\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x05\x05\x00"))
    );
}

#[test]
fn test_rsa_pkcs1_sha1_wrong_algorithm() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pkcs1-sha1-wrong-algorithm.pem */ b"This is the same as rsa-pkcs1-sha1.pem, however the ALGORITHM has been change\n\
            to have SHA256 instead of SHA1. Using this algorithm verification should fail.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQClbkoOcBAXWJpRh9x+qEHRVvLsDjatUqRN/rH\n\
            mH3rZkdjFEFb/7bFitMDyg6EqiKOU3/Umq3KRy7MHzqv84LHf1c2VCAltWyuLbfXWce9jd8CSHL\n\
            I8Jwpw4lmOb/idGfEFrMLT8Ms18pKA4Thrb2TE7yLh4fINDOjP+yJJvZohNwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 159 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  16:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  18:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBCwUA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :sha256WithRSAEncryption\n\
            \x20  13:d=1  hl=2 l=   0 prim:  NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            zch9oiPXht87ReC7vHITJtHuKvgGzDFUdcxvDZxm4bYjcdRc4jkuGskoRMMQEC8Vag2NUsH0xAu\n\
            jqmUJV4bLdpdXplY7qVj+0LzJhOi1F6PV9RWyO4pB50qoZ2k/kN+wYabobfqu5kRywA5fIJRXKc\n\
            vr538Gznjgj0CY+6QfnWGTwDF+i2DUtghKy0LSnjgIo7w3LYXjMRcPy/fMctC3HClmSLOk0Q9BY\n\
            pXQgHqmJcqydE/Z6o/SI8QlNwKYKL0WvgJUbxMP0uM7k20mduCK7RtzMYt1CgFn0A==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBAGvDoGZWhCkwokfjDVhktNgZI2unxollhirX28TiSvKOhrtTHwM1i+X7dHd8YIb4UMrviT8\n\
            Nb8wtDJHsATaTtOoAuAzUmqxOy1+JEa/lOa2kqPOCPR0T5HLRSQVHxlnHYX89JAh9228rcglhZ/\n\
            wJfKsY6aRY/LY0zc6O41iUxITX\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(invalid_rsa_signature())
    );
}

#[test]
fn test_rsa_pkcs1_sha1() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pkcs1-sha1.pem */ b"The key, message, and signature come from Example 1 of:\n\
            ftp://ftp.rsa.com/pub/rsalabs/tmp/pkcs1v15sign-vectors.txt\n\
            \n\
            (The algorithm DER was synthesized to match, and the signature enclosed in a BIT STRING).\n\
            \n\
            It uses an RSA key with modulus length of 1024 bits, PKCS#1 v1.5 padding, and\n\
            SHA-1 as the digest.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQClbkoOcBAXWJpRh9x+qEHRVvLsDjatUqRN/rH\n\
            mH3rZkdjFEFb/7bFitMDyg6EqiKOU3/Umq3KRy7MHzqv84LHf1c2VCAltWyuLbfXWce9jd8CSHL\n\
            I8Jwpw4lmOb/idGfEFrMLT8Ms18pKA4Thrb2TE7yLh4fINDOjP+yJJvZohNwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 159 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  16:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  18:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBBQUA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :sha1WithRSAEncryption\n\
            \x20  13:d=1  hl=2 l=   0 prim:  NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            zch9oiPXht87ReC7vHITJtHuKvgGzDFUdcxvDZxm4bYjcdRc4jkuGskoRMMQEC8Vag2NUsH0xAu\n\
            jqmUJV4bLdpdXplY7qVj+0LzJhOi1F6PV9RWyO4pB50qoZ2k/kN+wYabobfqu5kRywA5fIJRXKc\n\
            vr538Gznjgj0CY+6QfnWGTwDF+i2DUtghKy0LSnjgIo7w3LYXjMRcPy/fMctC3HClmSLOk0Q9BY\n\
            pXQgHqmJcqydE/Z6o/SI8QlNwKYKL0WvgJUbxMP0uM7k20mduCK7RtzMYt1CgFn0A==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBAGvDoGZWhCkwokfjDVhktNgZI2unxollhirX28TiSvKOhrtTHwM1i+X7dHd8YIb4UMrviT8\n\
            Nb8wtDJHsATaTtOoAuAzUmqxOy1+JEa/lOa2kqPOCPR0T5HLRSQVHxlnHYX89JAh9228rcglhZ/\n\
            wJfKsY6aRY/LY0zc6O41iUxITX\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported(/* bytes of ../tests/signatures/alg-rsae-sha1.der */ b"\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x05\x05\x00"))
    );
}

// XXX: RSA PKCS#1 with SHA-1 is a supported algorithm, but we only accept
// 2048-8192 bit keys, and this test file is using a 1024 bit key. Thus,
// our results differ from Chromium's. TODO: this means we need a 2048+ bit
// version of this test.

#[test]
fn test_rsa_pkcs1_sha256() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pkcs1-sha256.pem */ b"This test data was produced by creating a self-signed EC cert using OpenSSL,\n\
            and then extracting the relevant fields.\n\
            \n\
            It uses RSA PKCS#1 v1.5 with SHA-256 and a 1024-bit key.\n\
            \n\
            (1) Generate self-signed certificate\n\
            \n\
            \x20 openssl genrsa -out rsa_key.pem 1024\n\
            \x20 openssl req -new -key rsa_key.pem -x509 -nodes -days 365 -out cert.pem\n\
            \n\
            (2) Extract public key\n\
            \n\
            \x20 openssl x509 -in cert.pem -pubkey -noout > pubkey.pem\n\
            \x20 cat pubkey.pem\n\
            \n\
            (3) Extract signed data (tbsCertificate)\n\
            \n\
            \x20 openssl asn1parse -in cert.pem -out tbs -noout -strparse 4\n\
            \x20 base64 tbs\n\
            \n\
            (4) Extract signature algorithm\n\
            \n\
            \x20 # Find the offset of the signature algorithm near the end (491 in this case)\n\
            \x20 openssl asn1parse -in cert.pem\n\
            \n\
            \x20 openssl asn1parse -in cert.pem -out alg -noout -strparse 491\n\
            \x20 base64 alg\n\
            \n\
            (5) Extract the signature\n\
            \n\
            \x20 # Find the final offset of BIT STRING (506 in this case)\n\
            \x20 openssl asn1parse -in cert.pem\n\
            \n\
            \x20 openssl asn1parse -in cert.pem -out sig -noout -strparse 506\n\
            \x20 base64 sig\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQCqR+B2Mj1irNp1JnY2zQIQRQPz7ybs6mUjHT3\n\
            hf5APyaig2u6fBPThqxssgg0YviqIj/70hVK/JXcqP1zgR5AhsA0agnwAjfB/ow4EH+3HEYV52q\n\
            pxN98pUxC+1l2hgVtn8xCS/JGyjK+6dv+lZw3ixJoX2RjVtdJ4/cn318EhhQIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 159 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  16:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  18:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBCwUA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :sha256WithRSAEncryption\n\
            \x20  13:d=1  hl=2 l=   0 prim:  NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            MIIB46ADAgECAgkA3l4tFOVii0UwDQYJKoZIhvcNAQELBQAwVjELMAkGA1UEBhMCQVUxEzARBgN\n\
            VBAgMClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0ZDEPMA0GA1\n\
            UEAwwGTXkga2V5MB4XDTE1MDcwMjE3MDYzOVoXDTE2MDcwMTE3MDYzOVowVjELMAkGA1UEBhMCQ\n\
            VUxEzARBgNVBAgMClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0\n\
            ZDEPMA0GA1UEAwwGTXkga2V5MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQCqR+B2Mj1irNp\n\
            1JnY2zQIQRQPz7ybs6mUjHT3hf5APyaig2u6fBPThqxssgg0YviqIj/70hVK/JXcqP1zgR5AhsA\n\
            0agnwAjfB/ow4EH+3HEYV52qpxN98pUxC+1l2hgVtn8xCS/JGyjK+6dv+lZw3ixJoX2RjVtdJ4/\n\
            cn318EhhQIDAQABo1AwTjAdBgNVHQ4EFgQUzQBVKTEknyLndWd2HTsBdTKvyikwHwYDVR0jBBgw\n\
            FoAUzQBVKTEknyLndWd2HTsBdTKvyikwDAYDVR0TBAUwAwEB/w==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBADrHSmFSJw/Gv7hs5PNzpaJwAri/sitarIZfzN/SjR+n8L8yeTEoiDb1+BkxlFvXvPHTaOK\n\
            oO3WlslNNOxh1W5/JkYYGOUkCcyIjnln6qS560imcr3VNjomT/M8M2Iss+rJiKau1TRuaP7H8i6\n\
            +Gqf3saGdr8/LnvFAdNQvkalQt\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(invalid_rsa_signature())
    );
}

#[test]
fn test_rsa_pkcs1_sha256_key_encoded_ber() {
    assert_eq!(
        test_parse_spki_bad_outer(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pkcs1-sha256-key-encoded-ber.pem */ b"This is the same test as rsa-pkcs1-sha256.pem except the SPKI has been encoded\n\
            using a non-minimal length for the outtermost SEQUENCE.\n\
            \n\
            Under DER, the tag-length-value encodings should be minimal and hence this should fail.\n\
            \n\
            Specifically the SPKI start was changed from:\n\
            \x20 30 81 9f \n\
            To:\n\
            \x20 30 82 00 9f \n\
            \n\
            (the length of 0x9F is being expressed using 2 bytes instead of 1)\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIIAnzANBgkqhkiG9w0BAQEFAAOBjQAwgYkCgYEAqkfgdjI9YqzadSZ2Ns0CEEUD8+8m7OplIx0\n\
            94X+QD8mooNrunwT04asbLIINGL4qiI/+9IVSvyV3Kj9c4EeQIbANGoJ8AI3wf6MOBB/txxGFed\n\
            qqcTffKVMQvtZdoYFbZ/MQkvyRsoyvunb/pWcN4sSaF9kY1bXSeP3J99fBIYUCAwEAAQ==\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=4 l= 159 cons: SEQUENCE          \n\
            \x20   4:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   6:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  17:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  19:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBCwUA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :sha256WithRSAEncryption\n\
            \x20  13:d=1  hl=2 l=   0 prim:  NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            MIIB46ADAgECAgkA3l4tFOVii0UwDQYJKoZIhvcNAQELBQAwVjELMAkGA1UEBhMCQVUxEzARBgN\n\
            VBAgMClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0ZDEPMA0GA1\n\
            UEAwwGTXkga2V5MB4XDTE1MDcwMjE3MDYzOVoXDTE2MDcwMTE3MDYzOVowVjELMAkGA1UEBhMCQ\n\
            VUxEzARBgNVBAgMClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0\n\
            ZDEPMA0GA1UEAwwGTXkga2V5MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQCqR+B2Mj1irNp\n\
            1JnY2zQIQRQPz7ybs6mUjHT3hf5APyaig2u6fBPThqxssgg0YviqIj/70hVK/JXcqP1zgR5AhsA\n\
            0agnwAjfB/ow4EH+3HEYV52qpxN98pUxC+1l2hgVtn8xCS/JGyjK+6dv+lZw3ixJoX2RjVtdJ4/\n\
            cn318EhhQIDAQABo1AwTjAdBgNVHQ4EFgQUzQBVKTEknyLndWd2HTsBdTKvyikwHwYDVR0jBBgw\n\
            FoAUzQBVKTEknyLndWd2HTsBdTKvyikwDAYDVR0TBAUwAwEB/w==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBADrHSmFSJw/Gv7hs5PNzpaJwAri/sitarIZfzN/SjR+n8L8yeTEoiDb1+BkxlFvXvPHTaOK\n\
            oO3WlslNNOxh1W5/JkYYGOUkCcyIjnln6qS560imcr3VNjomT/M8M2Iss+rJiKau1TRuaP7H8i6\n\
            +Gqf3saGdr8/LnvFAdNQvkalQt\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(Error::BadDer)
    );
}

#[test]
fn test_rsa_pkcs1_sha256_spki_non_null_params() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pkcs1-sha256-spki-non-null-params.pem */ b"This is the same test as rsa-pkcs1-sha256.pem except the SPKI has been tampered\n\
            with. The parameters have been changed from NULL to an INTEGER.\n\
            \n\
            This was done by changing:\n\
            \n\
            \x20 05 00  (NULL)\n\
            To:\n\
            \x20 02 00 (INTEGER)\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGfMA0GCSqGSIb3DQEBAQIAA4GNADCBiQKBgQCqR+B2Mj1irNp1JnY2zQIQRQPz7ybs6mUjHT3\n\
            hf5APyaig2u6fBPThqxssgg0YviqIj/70hVK/JXcqP1zgR5AhsA0agnwAjfB/ow4EH+3HEYV52q\n\
            pxN98pUxC+1l2hgVtn8xCS/JGyjK+6dv+lZw3ixJoX2RjVtdJ4/cn318EhhQIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 159 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  16:d=2  hl=2 l=   0 prim:   INTEGER           :00\n\
            \x20  18:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBCwUA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :sha256WithRSAEncryption\n\
            \x20  13:d=1  hl=2 l=   0 prim:  NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            MIIB46ADAgECAgkA3l4tFOVii0UwDQYJKoZIhvcNAQELBQAwVjELMAkGA1UEBhMCQVUxEzARBgN\n\
            VBAgMClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0ZDEPMA0GA1\n\
            UEAwwGTXkga2V5MB4XDTE1MDcwMjE3MDYzOVoXDTE2MDcwMTE3MDYzOVowVjELMAkGA1UEBhMCQ\n\
            VUxEzARBgNVBAgMClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0\n\
            ZDEPMA0GA1UEAwwGTXkga2V5MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQCqR+B2Mj1irNp\n\
            1JnY2zQIQRQPz7ybs6mUjHT3hf5APyaig2u6fBPThqxssgg0YviqIj/70hVK/JXcqP1zgR5AhsA\n\
            0agnwAjfB/ow4EH+3HEYV52qpxN98pUxC+1l2hgVtn8xCS/JGyjK+6dv+lZw3ixJoX2RjVtdJ4/\n\
            cn318EhhQIDAQABo1AwTjAdBgNVHQ4EFgQUzQBVKTEknyLndWd2HTsBdTKvyikwHwYDVR0jBBgw\n\
            FoAUzQBVKTEknyLndWd2HTsBdTKvyikwDAYDVR0TBAUwAwEB/w==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBADrHSmFSJw/Gv7hs5PNzpaJwAri/sitarIZfzN/SjR+n8L8yeTEoiDb1+BkxlFvXvPHTaOK\n\
            oO3WlslNNOxh1W5/JkYYGOUkCcyIjnln6qS560imcr3VNjomT/M8M2Iss+rJiKau1TRuaP7H8i6\n\
            +Gqf3saGdr8/LnvFAdNQvkalQt\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported_for_rsa(
            &alg_id::RSA_PKCS1_SHA256,
            /* bytes of ../tests/signatures/alg-rsae-bad-params.der */ b"\x06\x09*\x86H\x86\xf7\x0d\x01\x01\x01\x02\x00"
        ))
    );
}

#[test]
fn test_rsa_pkcs1_sha256_using_ecdsa_algorithm() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pkcs1-sha256-using-ecdsa-algorithm.pem */ b"This test specified a valid RSA PKCS#1 v.1.5 signature and RSA key (the same as rsa-pkcs1-sha256.pem\
            ).\n\
            \n\
            The problem however is the signature algorithm is indicated as being ECDSA.\n\
            \n\
            Signature verification consequently should fail.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQCqR+B2Mj1irNp1JnY2zQIQRQPz7ybs6mUjHT3\n\
            hf5APyaig2u6fBPThqxssgg0YviqIj/70hVK/JXcqP1zgR5AhsA0agnwAjfB/ow4EH+3HEYV52q\n\
            pxN98pUxC+1l2hgVtn8xCS/JGyjK+6dv+lZw3ixJoX2RjVtdJ4/cn318EhhQIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 159 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  16:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  18:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MAoGCCqGSM49BAMC\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  10 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   8 prim:  OBJECT            :ecdsa-with-SHA256\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            MIIB46ADAgECAgkA3l4tFOVii0UwDQYJKoZIhvcNAQELBQAwVjELMAkGA1UEBhMCQVUxEzARBgN\n\
            VBAgMClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0ZDEPMA0GA1\n\
            UEAwwGTXkga2V5MB4XDTE1MDcwMjE3MDYzOVoXDTE2MDcwMTE3MDYzOVowVjELMAkGA1UEBhMCQ\n\
            VUxEzARBgNVBAgMClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0\n\
            ZDEPMA0GA1UEAwwGTXkga2V5MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQCqR+B2Mj1irNp\n\
            1JnY2zQIQRQPz7ybs6mUjHT3hf5APyaig2u6fBPThqxssgg0YviqIj/70hVK/JXcqP1zgR5AhsA\n\
            0agnwAjfB/ow4EH+3HEYV52qpxN98pUxC+1l2hgVtn8xCS/JGyjK+6dv+lZw3ixJoX2RjVtdJ4/\n\
            cn318EhhQIDAQABo1AwTjAdBgNVHQ4EFgQUzQBVKTEknyLndWd2HTsBdTKvyikwHwYDVR0jBBgw\n\
            FoAUzQBVKTEknyLndWd2HTsBdTKvyikwDAYDVR0TBAUwAwEB/w==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBADrHSmFSJw/Gv7hs5PNzpaJwAri/sitarIZfzN/SjR+n8L8yeTEoiDb1+BkxlFvXvPHTaOK\n\
            oO3WlslNNOxh1W5/JkYYGOUkCcyIjnln6qS560imcr3VNjomT/M8M2Iss+rJiKau1TRuaP7H8i6\n\
            +Gqf3saGdr8/LnvFAdNQvkalQt\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(Error::UnsupportedSignatureAlgorithmForPublicKey(
            UnsupportedSignatureAlgorithmForPublicKeyContext {
                #[cfg(feature = "alloc")]
                signature_algorithm_id: alg_id::ECDSA_SHA256.as_ref().to_vec(),
                #[cfg(feature = "alloc")]
                public_key_algorithm_id: alg_id::RSA_ENCRYPTION.as_ref().to_vec(),
            }
        ))
    );
}

#[test]
fn test_rsa_pkcs1_sha256_using_id_ea_rsa() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pkcs1-sha256-using-id-ea-rsa.pem */ b"This is the same test as rsa-pkcs1-sha256.pem except the SPKI has been tampered\n\
            with. Rather than using an rsaEncryption OID for the key's algorithm, it uses\n\
            id-ea-rsa (2.5.8.1.1).\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGaMAgGBFUIAQEFAAOBjQAwgYkCgYEAqkfgdjI9YqzadSZ2Ns0CEEUD8+8m7OplIx094X+QD8m\n\
            ooNrunwT04asbLIINGL4qiI/+9IVSvyV3Kj9c4EeQIbANGoJ8AI3wf6MOBB/txxGFedqqcTffKV\n\
            MQvtZdoYFbZ/MQkvyRsoyvunb/pWcN4sSaF9kY1bXSeP3J99fBIYUCAwEAAQ==\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 154 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=   8 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   4 prim:   OBJECT            :rsa\n\
            \x20  11:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  13:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBCwUA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :sha256WithRSAEncryption\n\
            \x20  13:d=1  hl=2 l=   0 prim:  NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            MIIB46ADAgECAgkA3l4tFOVii0UwDQYJKoZIhvcNAQELBQAwVjELMAkGA1UEBhMCQVUxEzARBgN\n\
            VBAgMClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0ZDEPMA0GA1\n\
            UEAwwGTXkga2V5MB4XDTE1MDcwMjE3MDYzOVoXDTE2MDcwMTE3MDYzOVowVjELMAkGA1UEBhMCQ\n\
            VUxEzARBgNVBAgMClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0\n\
            ZDEPMA0GA1UEAwwGTXkga2V5MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQCqR+B2Mj1irNp\n\
            1JnY2zQIQRQPz7ybs6mUjHT3hf5APyaig2u6fBPThqxssgg0YviqIj/70hVK/JXcqP1zgR5AhsA\n\
            0agnwAjfB/ow4EH+3HEYV52qpxN98pUxC+1l2hgVtn8xCS/JGyjK+6dv+lZw3ixJoX2RjVtdJ4/\n\
            cn318EhhQIDAQABo1AwTjAdBgNVHQ4EFgQUzQBVKTEknyLndWd2HTsBdTKvyikwHwYDVR0jBBgw\n\
            FoAUzQBVKTEknyLndWd2HTsBdTKvyikwDAYDVR0TBAUwAwEB/w==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBADrHSmFSJw/Gv7hs5PNzpaJwAri/sitarIZfzN/SjR+n8L8yeTEoiDb1+BkxlFvXvPHTaOK\n\
            oO3WlslNNOxh1W5/JkYYGOUkCcyIjnln6qS560imcr3VNjomT/M8M2Iss+rJiKau1TRuaP7H8i6\n\
            +Gqf3saGdr8/LnvFAdNQvkalQt\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported_for_rsa(
            &alg_id::RSA_PKCS1_SHA256,
            /* bytes of ../tests/signatures/alg-rsa-null-params.der */ b"\x06\x04U\x08\x01\x01\x05\x00"
        ))
    );
}

// Chromium's PSS test are for parameter combinations we don't support.

#[test]
fn test_rsa_pss_sha1_salt20_using_pss_key_no_params() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pss-sha1-salt20-using-pss-key-no-params.pem */ b"This is the same test as rsa-pss-sha1-salt20.pem, except the public key's\n\
            algorithm identifier has been changed from rsaEncryption (1.2.840.113549.1.1.1)\n\
            to rsaPss (1.2.840.113549.1.1.10).\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGdMAsGCSqGSIb3DQEBCgOBjQAwgYkCgYEApW5KDnAQF1iaUYfcfqhB0Vby7A42rVKkTf6x5h9\n\
            62ZHYxRBW/+2xYrTA8oOhKoijlN/1JqtykcuzB86r/OCx39XNlQgJbVsri2311nHvY3fAkhyyPC\n\
            cKcOJZjm/4nRnxBazC0/DLNfKSgOE4a29kxO8i4eHyDQzoz/siSb2aITcCAwEAAQ==\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 157 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  11 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsassaPss\n\
            \x20  16:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBCjAA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=   0 cons:  SEQUENCE          \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            zch9oiPXht87ReC7vHITJtHuKvgGzDFUdcxvDZxm4bYjcdRc4jkuGskoRMMQEC8Vag2NUsH0xAu\n\
            jqmUJV4bLdpdXplY7qVj+0LzJhOi1F6PV9RWyO4pB50qoZ2k/kN+wYabobfqu5kRywA5fIJRXKc\n\
            vr538Gznjgj0CY+6QfnWGTwDF+i2DUtghKy0LSnjgIo7w3LYXjMRcPy/fMctC3HClmSLOk0Q9BY\n\
            pXQgHqmJcqydE/Z6o/SI8QlNwKYKL0WvgJUbxMP0uM7k20mduCK7RtzMYt1CgFn0A==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBAJB0MI+1mOlwGyKUOI5S+XH6rCtgpRRa8YXfUoe17SiH5Xzn/UTchjTkB8jg5DYLwibz7CJ\n\
            /nZ5UY46NMfUFEhXfbrucL5V5qndZijj5FLW5wb2DxOL584Kg0Ko1Qv/uZZhKYBvGnrKN6yfcoS\n\
            yCwtTD9mzVAPH/K5lNik4wy7M8\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported(/* bytes of ../tests/signatures/alg-rsapss-defaults.der */ b"\x06\x09*\x86H\x86\xf7\x0d\x01\x01\n\
            0\x00"))
    );
}

#[test]
fn test_rsa_pss_sha1_salt20_using_pss_key_with_null_params() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pss-sha1-salt20-using-pss-key-with-null-params.pem */ b"This is the same test as rsa-pss-sha1-salt20.pem, except the public key's\n\
            algorithm identifier has been changed from rsaEncryption (1.2.840.113549.1.1.1)\n\
            to rsaPss (1.2.840.113549.1.1.10). Note that the PSS parameters have been\n\
            encoded as NULL which is incorrect.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGfMA0GCSqGSIb3DQEBCgUAA4GNADCBiQKBgQClbkoOcBAXWJpRh9x+qEHRVvLsDjatUqRN/rH\n\
            mH3rZkdjFEFb/7bFitMDyg6EqiKOU3/Umq3KRy7MHzqv84LHf1c2VCAltWyuLbfXWce9jd8CSHL\n\
            I8Jwpw4lmOb/idGfEFrMLT8Ms18pKA4Thrb2TE7yLh4fINDOjP+yJJvZohNwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 159 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsassaPss\n\
            \x20  16:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  18:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBCjAA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=   0 cons:  SEQUENCE          \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            zch9oiPXht87ReC7vHITJtHuKvgGzDFUdcxvDZxm4bYjcdRc4jkuGskoRMMQEC8Vag2NUsH0xAu\n\
            jqmUJV4bLdpdXplY7qVj+0LzJhOi1F6PV9RWyO4pB50qoZ2k/kN+wYabobfqu5kRywA5fIJRXKc\n\
            vr538Gznjgj0CY+6QfnWGTwDF+i2DUtghKy0LSnjgIo7w3LYXjMRcPy/fMctC3HClmSLOk0Q9BY\n\
            pXQgHqmJcqydE/Z6o/SI8QlNwKYKL0WvgJUbxMP0uM7k20mduCK7RtzMYt1CgFn0A==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBAJB0MI+1mOlwGyKUOI5S+XH6rCtgpRRa8YXfUoe17SiH5Xzn/UTchjTkB8jg5DYLwibz7CJ\n\
            /nZ5UY46NMfUFEhXfbrucL5V5qndZijj5FLW5wb2DxOL584Kg0Ko1Qv/uZZhKYBvGnrKN6yfcoS\n\
            yCwtTD9mzVAPH/K5lNik4wy7M8\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported(/* bytes of ../tests/signatures/alg-rsapss-defaults.der */ b"\x06\x09*\x86H\x86\xf7\x0d\x01\x01\n\
            0\x00"))
    );
}
#[test]
fn test_rsa_pss_sha1_salt20() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pss-sha1-salt20.pem */ b"The key, message, and signature come from Example 1.1 of:\n\
            ftp://ftp.rsasecurity.com/pub/pkcs/pkcs-1/pkcs-1v2-1-vec.zip (pss-vect.txt)\n\
            \n\
            (The algorithm DER was synthesized to match, and the signature enclosed in a BIT STRING).\n\
            \n\
            It uses an RSA key with modulus length of 1024 bits, PSS padding,\n\
            SHA-1 as the digest, MGF1 with SHA-1, and salt length of 20.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQClbkoOcBAXWJpRh9x+qEHRVvLsDjatUqRN/rH\n\
            mH3rZkdjFEFb/7bFitMDyg6EqiKOU3/Umq3KRy7MHzqv84LHf1c2VCAltWyuLbfXWce9jd8CSHL\n\
            I8Jwpw4lmOb/idGfEFrMLT8Ms18pKA4Thrb2TE7yLh4fINDOjP+yJJvZohNwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 159 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  16:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  18:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBCjAA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=   0 cons:  SEQUENCE          \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            zch9oiPXht87ReC7vHITJtHuKvgGzDFUdcxvDZxm4bYjcdRc4jkuGskoRMMQEC8Vag2NUsH0xAu\n\
            jqmUJV4bLdpdXplY7qVj+0LzJhOi1F6PV9RWyO4pB50qoZ2k/kN+wYabobfqu5kRywA5fIJRXKc\n\
            vr538Gznjgj0CY+6QfnWGTwDF+i2DUtghKy0LSnjgIo7w3LYXjMRcPy/fMctC3HClmSLOk0Q9BY\n\
            pXQgHqmJcqydE/Z6o/SI8QlNwKYKL0WvgJUbxMP0uM7k20mduCK7RtzMYt1CgFn0A==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBAJB0MI+1mOlwGyKUOI5S+XH6rCtgpRRa8YXfUoe17SiH5Xzn/UTchjTkB8jg5DYLwibz7CJ\n\
            /nZ5UY46NMfUFEhXfbrucL5V5qndZijj5FLW5wb2DxOL584Kg0Ko1Qv/uZZhKYBvGnrKN6yfcoS\n\
            yCwtTD9mzVAPH/K5lNik4wy7M8\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported(/* bytes of ../tests/signatures/alg-rsapss-defaults.der */ b"\x06\x09*\x86H\x86\xf7\x0d\x01\x01\n\
            0\x00"))
    );
}

#[test]
fn test_rsa_pss_sha1_wrong_salt() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pss-sha1-wrong-salt.pem */ b"Same as rsa-pss-sha1-wrong-salt.pem except the ALGORITHM has been changed to\n\
            have a salt of 23. When verified using this algorithm it will fail, however if\n\
            the default salt of 20 were used it would succeed.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQClbkoOcBAXWJpRh9x+qEHRVvLsDjatUqRN/rH\n\
            mH3rZkdjFEFb/7bFitMDyg6EqiKOU3/Umq3KRy7MHzqv84LHf1c2VCAltWyuLbfXWce9jd8CSHL\n\
            I8Jwpw4lmOb/idGfEFrMLT8Ms18pKA4Thrb2TE7yLh4fINDOjP+yJJvZohNwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 159 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  16:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  18:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MBIGCSqGSIb3DQEBCjAFogMCARc=\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  18 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=   5 cons:  SEQUENCE          \n\
            \x20  15:d=2  hl=2 l=   3 cons:   cont [ 2 ]        \n\
            \x20  17:d=3  hl=2 l=   1 prim:    INTEGER           :17\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            zch9oiPXht87ReC7vHITJtHuKvgGzDFUdcxvDZxm4bYjcdRc4jkuGskoRMMQEC8Vag2NUsH0xAu\n\
            jqmUJV4bLdpdXplY7qVj+0LzJhOi1F6PV9RWyO4pB50qoZ2k/kN+wYabobfqu5kRywA5fIJRXKc\n\
            vr538Gznjgj0CY+6QfnWGTwDF+i2DUtghKy0LSnjgIo7w3LYXjMRcPy/fMctC3HClmSLOk0Q9BY\n\
            pXQgHqmJcqydE/Z6o/SI8QlNwKYKL0WvgJUbxMP0uM7k20mduCK7RtzMYt1CgFn0A==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBAJB0MI+1mOlwGyKUOI5S+XH6rCtgpRRa8YXfUoe17SiH5Xzn/UTchjTkB8jg5DYLwibz7CJ\n\
            /nZ5UY46NMfUFEhXfbrucL5V5qndZijj5FLW5wb2DxOL584Kg0Ko1Qv/uZZhKYBvGnrKN6yfcoS\n\
            yCwtTD9mzVAPH/K5lNik4wy7M8\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported(/* bytes of ../tests/signatures/alg-rsapss-salt23.der */ b"\x06\x09*\x86H\x86\xf7\x0d\x01\x01\n\
            0\x05\xa2\x03\x02\x01\x17"))
    );
}

#[test]
fn test_rsa_pss_sha256_mgf1_sha512_salt33() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pss-sha256-mgf1-sha512-salt33.pem */ b"This test exercises using a different hash function parameter to the mask gen\n\
            function (SHA-256 for the hash, but SHA-512 for the MGF1 hash).\n\
            \n\
            This test data was constructed manually by calling signing functions from\n\
            OpenSSL code.\n\
            \n\
            It constructs an RSASSA-PSS signature using:\n\
            \x20 * Key with modulus 1024 bit\n\
            \x20 * Salt length 33 bytes\n\
            \x20 * Digest function of SHA-256\n\
            \x20 * Mask gen function of MGF1 with SHA-512\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQClbkoOcBAXWJpRh9x+qEHRVvLsDjatUqRN/rH\n\
            mH3rZkdjFEFb/7bFitMDyg6EqiKOU3/Umq3KRy7MHzqv84LHf1c2VCAltWyuLbfXWce9jd8CSHL\n\
            I8Jwpw4lmOb/idGfEFrMLT8Ms18pKA4Thrb2TE7yLh4fINDOjP+yJJvZohNwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 159 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  16:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  18:d=1  hl=3 l= 141 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MEEGCSqGSIb3DQEBCjA0oA8wDQYJYIZIAWUDBAIBBQChHDAaBgkqhkiG9w0BAQgwDQYJYIZIAWU\n\
            DBAIDBQCiAwIBIQ==\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  65 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=  52 cons:  SEQUENCE          \n\
            \x20  15:d=2  hl=2 l=  15 cons:   cont [ 0 ]        \n\
            \x20  17:d=3  hl=2 l=  13 cons:    SEQUENCE          \n\
            \x20  19:d=4  hl=2 l=   9 prim:     OBJECT            :sha256\n\
            \x20  30:d=4  hl=2 l=   0 prim:     NULL              \n\
            \x20  32:d=2  hl=2 l=  28 cons:   cont [ 1 ]        \n\
            \x20  34:d=3  hl=2 l=  26 cons:    SEQUENCE          \n\
            \x20  36:d=4  hl=2 l=   9 prim:     OBJECT            :mgf1\n\
            \x20  47:d=4  hl=2 l=  13 cons:     SEQUENCE          \n\
            \x20  49:d=5  hl=2 l=   9 prim:      OBJECT            :sha512\n\
            \x20  60:d=5  hl=2 l=   0 prim:      NULL              \n\
            \x20  62:d=2  hl=2 l=   3 cons:   cont [ 2 ]        \n\
            \x20  64:d=3  hl=2 l=   1 prim:    INTEGER           :21\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            VGVzdCBtZXNzYWdlIHRvIGJlIHNpZ25lZC4uLg==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBAFob0HSC5uuTqKu4J/lj+5bDa+Hhij4H3klWnvt6Yc+wwPza7/UC4lgGGyvZqD32RUEdt7v\n\
            Z14qqYNk53b5aj4C2gBMvLzV7Pay4mmQM4DSWa5JHMxTILqE3DDqihrbMcBw2q3XAsLcjeqLWQ9\n\
            yp8tfnV21h98qsCLtErrxZWHRr\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported(/* bytes of ../tests/signatures/alg-rsapss-sha256-mgf1-sha512-salt33.der */ b"\x06\x09*\x86H\x86\xf7\x0d\x01\x01\n\
            04\xa0\x0f0\x0d\x06\x09`\x86H\x01e\x03\x04\x02\x01\x05\x00\xa1\x1c0\x1a\x06\x09*\x86H\x86\xf7\x0d\x01\
            \x01\x080\x0d\x06\x09`\x86H\x01e\x03\x04\x02\x03\x05\x00\xa2\x03\x02\x01!"))
    );
}

#[test]
fn test_rsa_pss_sha256_salt10_using_pss_key_with_params() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pss-sha256-salt10-using-pss-key-with-params.pem */ b"This is the same test as rsa-pss-sha256-salt10.pem except instead of specifying\n\
            the SPKI using rsaEncryption it is specified using rsaPss along with\n\
            parameters that match those of the signature algorithm.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIHRMEEGCSqGSIb3DQEBCjA0oA8wDQYJYIZIAWUDBAIBBQChHDAaBgkqhkiG9w0BAQgwDQYJYIZ\n\
            IAWUDBAIBBQCiAwIBCgOBiwAwgYcCgYEAvkmbXn8GyD+gKT4xRlyOtrWK+SC65Sp7W5v+t6py2x\n\
            JkES6z/UMdMaKn5QlBVmkpSUoOiR7VYTkYtLUbDR+5d4Oyas99DzhM+zX00oJPXdOAYjomvxgLY\n\
            5YcYZ3NsgyuQG8i9uJ2yAo3JZSQz+tywacahPGEbTMId7o+MQHsnHsCARE=\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 209 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  65 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsassaPss\n\
            \x20  16:d=2  hl=2 l=  52 cons:   SEQUENCE          \n\
            \x20  18:d=3  hl=2 l=  15 cons:    cont [ 0 ]        \n\
            \x20  20:d=4  hl=2 l=  13 cons:     SEQUENCE          \n\
            \x20  22:d=5  hl=2 l=   9 prim:      OBJECT            :sha256\n\
            \x20  33:d=5  hl=2 l=   0 prim:      NULL              \n\
            \x20  35:d=3  hl=2 l=  28 cons:    cont [ 1 ]        \n\
            \x20  37:d=4  hl=2 l=  26 cons:     SEQUENCE          \n\
            \x20  39:d=5  hl=2 l=   9 prim:      OBJECT            :mgf1\n\
            \x20  50:d=5  hl=2 l=  13 cons:      SEQUENCE          \n\
            \x20  52:d=6  hl=2 l=   9 prim:       OBJECT            :sha256\n\
            \x20  63:d=6  hl=2 l=   0 prim:       NULL              \n\
            \x20  65:d=3  hl=2 l=   3 cons:    cont [ 2 ]        \n\
            \x20  67:d=4  hl=2 l=   1 prim:     INTEGER           :0A\n\
            \x20  70:d=1  hl=3 l= 139 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MEEGCSqGSIb3DQEBCjA0oA8wDQYJYIZIAWUDBAIBBQChHDAaBgkqhkiG9w0BAQgwDQYJYIZIAWU\n\
            DBAIBBQCiAwIBCg==\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  65 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=  52 cons:  SEQUENCE          \n\
            \x20  15:d=2  hl=2 l=  15 cons:   cont [ 0 ]        \n\
            \x20  17:d=3  hl=2 l=  13 cons:    SEQUENCE          \n\
            \x20  19:d=4  hl=2 l=   9 prim:     OBJECT            :sha256\n\
            \x20  30:d=4  hl=2 l=   0 prim:     NULL              \n\
            \x20  32:d=2  hl=2 l=  28 cons:   cont [ 1 ]        \n\
            \x20  34:d=3  hl=2 l=  26 cons:    SEQUENCE          \n\
            \x20  36:d=4  hl=2 l=   9 prim:     OBJECT            :mgf1\n\
            \x20  47:d=4  hl=2 l=  13 cons:     SEQUENCE          \n\
            \x20  49:d=5  hl=2 l=   9 prim:      OBJECT            :sha256\n\
            \x20  60:d=5  hl=2 l=   0 prim:      NULL              \n\
            \x20  62:d=2  hl=2 l=   3 cons:   cont [ 2 ]        \n\
            \x20  64:d=3  hl=2 l=   1 prim:    INTEGER           :0A\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            x/UnD8pyX5vRn1GajXzKPMXAeQJAKfO65RD5sCFA/iOJCOT2wY8HqJxofIaEZpsfHbK6+SUaPIK\n\
            frMtJMIThbsnijViGgHSl1iIWZ91uUo0W/iyfPbTPr2xNzoyEOa84zqqqnOLsrnvI9KWlXjv5bf\n\
            nNV1xPnLMnlRuM3+QIcWg=\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBABHhafL9QLB2Qbl2iiqxmWX7bCfxD88DI/zG0S608cBrMw3aoepQRAevop3p6+A3T+nR59D\n\
            /vV/Bzzo0RuQUVBXSqyT3ibNGTFxDola7wdaSz38EgB2sW7QBpKA6t9VyioYMGeGk3Hl8pULIID\n\
            zsLmAesMUfVn8u2gIrC5693u76\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported(/* bytes of ../tests/signatures/alg-rsapss-sha256-mgf1-sha256-salt10.der */ b"\x06\x09*\x86H\x86\xf7\x0d\x01\x01\n\
            04\xa0\x0f0\x0d\x06\x09`\x86H\x01e\x03\x04\x02\x01\x05\x00\xa1\x1c0\x1a\x06\x09*\x86H\x86\xf7\x0d\x01\
            \x01\x080\x0d\x06\x09`\x86H\x01e\x03\x04\x02\x01\x05\x00\xa2\x03\x02\x01\n"))
    );
}
#[test]
fn test_rsa_pss_sha256_salt10_using_pss_key_with_wrong_params() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pss-sha256-salt10-using-pss-key-with-wrong-params.pem */ b"This is the same test as rsa-pss-sha256-salt10-using-pss-key-with-params.pem\n\
            except the hash in the PSS key's parameters has been changed from SHA-256 to\n\
            SHA-384.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIHRMEEGCSqGSIb3DQEBCjA0oA8wDQYJYIZIAWUDBAICBQChHDAaBgkqhkiG9w0BAQgwDQYJYIZ\n\
            IAWUDBAIBBQCiAwIBCgOBiwAwgYcCgYEAvkmbXn8GyD+gKT4xRlyOtrWK+SC65Sp7W5v+t6py2x\n\
            JkES6z/UMdMaKn5QlBVmkpSUoOiR7VYTkYtLUbDR+5d4Oyas99DzhM+zX00oJPXdOAYjomvxgLY\n\
            5YcYZ3NsgyuQG8i9uJ2yAo3JZSQz+tywacahPGEbTMId7o+MQHsnHsCARE=\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 209 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  65 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsassaPss\n\
            \x20  16:d=2  hl=2 l=  52 cons:   SEQUENCE          \n\
            \x20  18:d=3  hl=2 l=  15 cons:    cont [ 0 ]        \n\
            \x20  20:d=4  hl=2 l=  13 cons:     SEQUENCE          \n\
            \x20  22:d=5  hl=2 l=   9 prim:      OBJECT            :sha384\n\
            \x20  33:d=5  hl=2 l=   0 prim:      NULL              \n\
            \x20  35:d=3  hl=2 l=  28 cons:    cont [ 1 ]        \n\
            \x20  37:d=4  hl=2 l=  26 cons:     SEQUENCE          \n\
            \x20  39:d=5  hl=2 l=   9 prim:      OBJECT            :mgf1\n\
            \x20  50:d=5  hl=2 l=  13 cons:      SEQUENCE          \n\
            \x20  52:d=6  hl=2 l=   9 prim:       OBJECT            :sha256\n\
            \x20  63:d=6  hl=2 l=   0 prim:       NULL              \n\
            \x20  65:d=3  hl=2 l=   3 cons:    cont [ 2 ]        \n\
            \x20  67:d=4  hl=2 l=   1 prim:     INTEGER           :0A\n\
            \x20  70:d=1  hl=3 l= 139 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MEEGCSqGSIb3DQEBCjA0oA8wDQYJYIZIAWUDBAIBBQChHDAaBgkqhkiG9w0BAQgwDQYJYIZIAWU\n\
            DBAIBBQCiAwIBCg==\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  65 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=  52 cons:  SEQUENCE          \n\
            \x20  15:d=2  hl=2 l=  15 cons:   cont [ 0 ]        \n\
            \x20  17:d=3  hl=2 l=  13 cons:    SEQUENCE          \n\
            \x20  19:d=4  hl=2 l=   9 prim:     OBJECT            :sha256\n\
            \x20  30:d=4  hl=2 l=   0 prim:     NULL              \n\
            \x20  32:d=2  hl=2 l=  28 cons:   cont [ 1 ]        \n\
            \x20  34:d=3  hl=2 l=  26 cons:    SEQUENCE          \n\
            \x20  36:d=4  hl=2 l=   9 prim:     OBJECT            :mgf1\n\
            \x20  47:d=4  hl=2 l=  13 cons:     SEQUENCE          \n\
            \x20  49:d=5  hl=2 l=   9 prim:      OBJECT            :sha256\n\
            \x20  60:d=5  hl=2 l=   0 prim:      NULL              \n\
            \x20  62:d=2  hl=2 l=   3 cons:   cont [ 2 ]        \n\
            \x20  64:d=3  hl=2 l=   1 prim:    INTEGER           :0A\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            x/UnD8pyX5vRn1GajXzKPMXAeQJAKfO65RD5sCFA/iOJCOT2wY8HqJxofIaEZpsfHbK6+SUaPIK\n\
            frMtJMIThbsnijViGgHSl1iIWZ91uUo0W/iyfPbTPr2xNzoyEOa84zqqqnOLsrnvI9KWlXjv5bf\n\
            nNV1xPnLMnlRuM3+QIcWg=\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBABHhafL9QLB2Qbl2iiqxmWX7bCfxD88DI/zG0S608cBrMw3aoepQRAevop3p6+A3T+nR59D\n\
            /vV/Bzzo0RuQUVBXSqyT3ibNGTFxDola7wdaSz38EgB2sW7QBpKA6t9VyioYMGeGk3Hl8pULIID\n\
            zsLmAesMUfVn8u2gIrC5693u76\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported(/* bytes of ../tests/signatures/alg-rsapss-sha256-mgf1-sha256-salt10.der */ b"\x06\x09*\x86H\x86\xf7\x0d\x01\x01\n\
            04\xa0\x0f0\x0d\x06\x09`\x86H\x01e\x03\x04\x02\x01\x05\x00\xa1\x1c0\x1a\x06\x09*\x86H\x86\xf7\x0d\x01\
            \x01\x080\x0d\x06\x09`\x86H\x01e\x03\x04\x02\x01\x05\x00\xa2\x03\x02\x01\n"))
    );
}

#[test]
fn test_rsa_pss_sha256_salt10() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-pss-sha256-salt10.pem */ b"The key, message, and signature come from:\n\
            http://csrc.nist.gov/groups/STM/cavp/documents/dss/186-2rsatestvectors.zip (SigVerPSS_186-3.rsp)\n\
            \n\
            (The algorithm DER was synthesized to match, and the signature wrapped in a BIT STRING).\n\
            \n\
            It uses an RSA key with modulus length of 1024 bits, PSS padding,\n\
            SHA-256 as the digest, MGF1 with SHA-256, and salt length of 10.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIGdMA0GCSqGSIb3DQEBAQUAA4GLADCBhwKBgQC+SZtefwbIP6ApPjFGXI62tYr5ILrlKntbm/6\n\
            3qnLbEmQRLrP9Qx0xoqflCUFWaSlJSg6JHtVhORi0tRsNH7l3g7Jqz30POEz7NfTSgk9d04BiOi\n\
            a/GAtjlhxhnc2yDK5AbyL24nbICjcllJDP63LBpxqE8YRtMwh3uj4xAeycewIBEQ==\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=3 l= 157 cons: SEQUENCE          \n\
            \x20   3:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   5:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  16:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  18:d=1  hl=3 l= 139 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MEEGCSqGSIb3DQEBCjA0oA8wDQYJYIZIAWUDBAIBBQChHDAaBgkqhkiG9w0BAQgwDQYJYIZIAWU\n\
            DBAIBBQCiAwIBCg==\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  65 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=  52 cons:  SEQUENCE          \n\
            \x20  15:d=2  hl=2 l=  15 cons:   cont [ 0 ]        \n\
            \x20  17:d=3  hl=2 l=  13 cons:    SEQUENCE          \n\
            \x20  19:d=4  hl=2 l=   9 prim:     OBJECT            :sha256\n\
            \x20  30:d=4  hl=2 l=   0 prim:     NULL              \n\
            \x20  32:d=2  hl=2 l=  28 cons:   cont [ 1 ]        \n\
            \x20  34:d=3  hl=2 l=  26 cons:    SEQUENCE          \n\
            \x20  36:d=4  hl=2 l=   9 prim:     OBJECT            :mgf1\n\
            \x20  47:d=4  hl=2 l=  13 cons:     SEQUENCE          \n\
            \x20  49:d=5  hl=2 l=   9 prim:      OBJECT            :sha256\n\
            \x20  60:d=5  hl=2 l=   0 prim:      NULL              \n\
            \x20  62:d=2  hl=2 l=   3 cons:   cont [ 2 ]        \n\
            \x20  64:d=3  hl=2 l=   1 prim:    INTEGER           :0A\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            x/UnD8pyX5vRn1GajXzKPMXAeQJAKfO65RD5sCFA/iOJCOT2wY8HqJxofIaEZpsfHbK6+SUaPIK\n\
            frMtJMIThbsnijViGgHSl1iIWZ91uUo0W/iyfPbTPr2xNzoyEOa84zqqqnOLsrnvI9KWlXjv5bf\n\
            nNV1xPnLMnlRuM3+QIcWg=\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBABHhafL9QLB2Qbl2iiqxmWX7bCfxD88DI/zG0S608cBrMw3aoepQRAevop3p6+A3T+nR59D\n\
            /vV/Bzzo0RuQUVBXSqyT3ibNGTFxDola7wdaSz38EgB2sW7QBpKA6t9VyioYMGeGk3Hl8pULIID\n\
            zsLmAesMUfVn8u2gIrC5693u76\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported(/* bytes of ../tests/signatures/alg-rsapss-sha256-mgf1-sha256-salt10.der */ b"\x06\x09*\x86H\x86\xf7\x0d\x01\x01\n\
            04\xa0\x0f0\x0d\x06\x09`\x86H\x01e\x03\x04\x02\x01\x05\x00\xa1\x1c0\x1a\x06\x09*\x86H\x86\xf7\x0d\x01\
            \x01\x080\x0d\x06\x09`\x86H\x01e\x03\x04\x02\x01\x05\x00\xa2\x03\x02\x01\n"))
    );
}

// Our PSS tests that should work.

#[test]
fn test_rsa_pss_sha256_salt32() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ours/rsa-pss-sha256-salt32.pem */ b"\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAtVDcg1BMqPneiNBL5+mjEB5mxjJzgkm\n\
            ClZR5z1jNht+As6+Mlgflni0bB8LjhWbIt+dZ6Bt4cSHOnAOnkMDOFwtrxJE6Eg1GQ2ux9nDVNv\n\
            rQkoOLznXrxMh/af0pcSo8kItDmkqbV/fi3Q7agpbcWc/4wTZOfO6lns4nb5s08oaUv3uF5Wc0s\n\
            ktNr6he6R3zSQ6YK5KZFzQdnEtGc4gwHWXZ9xt4JeANht3m4RNpMY89qZsZxmqoewYHuXQUAfl7\n\
            W0DC3hoxOoLwSqL2bt2zMMeR8WAo51YY0cJnzAEETcnWIM6ealb5Osj3iSEknxRTley47SsODQ0\n\
            maUUWj8wEjwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=4 l= 290 cons: SEQUENCE          \n\
            \x20   4:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   6:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  17:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  19:d=1  hl=4 l= 271 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MEEGCSqGSIb3DQEBCjA0oA8wDQYJYIZIAWUDBAIBBQChHDAaBgkqhkiG9w0BAQgwDQYJYIZIAWU\n\
            DBAIBBQCiAwIBIA==\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  65 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=  52 cons:  SEQUENCE          \n\
            \x20  15:d=2  hl=2 l=  15 cons:   cont [ 0 ]        \n\
            \x20  17:d=3  hl=2 l=  13 cons:    SEQUENCE          \n\
            \x20  19:d=4  hl=2 l=   9 prim:     OBJECT            :sha256\n\
            \x20  30:d=4  hl=2 l=   0 prim:     NULL              \n\
            \x20  32:d=2  hl=2 l=  28 cons:   cont [ 1 ]        \n\
            \x20  34:d=3  hl=2 l=  26 cons:    SEQUENCE          \n\
            \x20  36:d=4  hl=2 l=   9 prim:     OBJECT            :mgf1\n\
            \x20  47:d=4  hl=2 l=  13 cons:     SEQUENCE          \n\
            \x20  49:d=5  hl=2 l=   9 prim:      OBJECT            :sha256\n\
            \x20  60:d=5  hl=2 l=   0 prim:      NULL              \n\
            \x20  62:d=2  hl=2 l=   3 cons:   cont [ 2 ]        \n\
            \x20  64:d=3  hl=2 l=   1 prim:    INTEGER           :20\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            K5BCjy4hCNAZBmRT+wS4h5wDg7pO67oHFabDt5cXNp8X6sLNH2vjICLtO2niPwZ/Yk2ySxC8MgO\n\
            /+U9sdSXxqA==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4IBAQCZqlXJhviFKOKHe1ssbm0ThtAnAbcuP3ACBZyfpBjfYlxAgltNzBnmEtxjsbZQPMXHDHy\n\
            Y+fdEXwK2vboCz7BzIRXcrcJGzjsBc2zPeNZlmhaadIoa5d8jy3kxnT+f3YVjKGZBqwDaqE5Kie\n\
            jhV0laTK+cNGFXo9a3ylICok+s4jVN2Y7qE+ImgyANbZyn1d6W6VnFf4GVvin2hFwTCcZnKA6Db\n\
            NYnArbbNmHmMB2S+1Kw9dAklnzZmwWgNSRirtTpUHTBIWYq3B0hPL8IzwKk89/iKDaY2fpV/Wnt\n\
            oL2mgM7oa/7+oQWa27BGYftYZmDpIQtNbUeO4VBnaeqGgA5f\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=4 l= 257 prim: BIT STRING        \n"),
        maybe_rsa()
    );
}

#[test]
fn test_rsa_pss_sha384_salt48() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ours/rsa-pss-sha384-salt48.pem */ b"\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAtVDcg1BMqPneiNBL5+mjEB5mxjJzgkm\n\
            ClZR5z1jNht+As6+Mlgflni0bB8LjhWbIt+dZ6Bt4cSHOnAOnkMDOFwtrxJE6Eg1GQ2ux9nDVNv\n\
            rQkoOLznXrxMh/af0pcSo8kItDmkqbV/fi3Q7agpbcWc/4wTZOfO6lns4nb5s08oaUv3uF5Wc0s\n\
            ktNr6he6R3zSQ6YK5KZFzQdnEtGc4gwHWXZ9xt4JeANht3m4RNpMY89qZsZxmqoewYHuXQUAfl7\n\
            W0DC3hoxOoLwSqL2bt2zMMeR8WAo51YY0cJnzAEETcnWIM6ealb5Osj3iSEknxRTley47SsODQ0\n\
            maUUWj8wEjwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=4 l= 290 cons: SEQUENCE          \n\
            \x20   4:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   6:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  17:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  19:d=1  hl=4 l= 271 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MEEGCSqGSIb3DQEBCjA0oA8wDQYJYIZIAWUDBAICBQChHDAaBgkqhkiG9w0BAQgwDQYJYIZIAWU\n\
            DBAICBQCiAwIBMA==\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  65 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=  52 cons:  SEQUENCE          \n\
            \x20  15:d=2  hl=2 l=  15 cons:   cont [ 0 ]        \n\
            \x20  17:d=3  hl=2 l=  13 cons:    SEQUENCE          \n\
            \x20  19:d=4  hl=2 l=   9 prim:     OBJECT            :sha384\n\
            \x20  30:d=4  hl=2 l=   0 prim:     NULL              \n\
            \x20  32:d=2  hl=2 l=  28 cons:   cont [ 1 ]        \n\
            \x20  34:d=3  hl=2 l=  26 cons:    SEQUENCE          \n\
            \x20  36:d=4  hl=2 l=   9 prim:     OBJECT            :mgf1\n\
            \x20  47:d=4  hl=2 l=  13 cons:     SEQUENCE          \n\
            \x20  49:d=5  hl=2 l=   9 prim:      OBJECT            :sha384\n\
            \x20  60:d=5  hl=2 l=   0 prim:      NULL              \n\
            \x20  62:d=2  hl=2 l=   3 cons:   cont [ 2 ]        \n\
            \x20  64:d=3  hl=2 l=   1 prim:    INTEGER           :30\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            TDRlz5dKOqfOQhirwHj00bsVlf+0WEe2qMe9l6SVr9SHB4Eow26r+aU7+pGZFp774O041xIeU2g\n\
            ZHYzNWBjGZQ==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4IBAQBvlL4AuwL3hEobMolBzR/0gzuJ9u4ATWEPO5uTiBtdJ5Nx9O6gFCrtZMwfEU9q4bzazKV\n\
            yWRSpn23GZjlmNYhFCNlfY3l6IlhxGEVz/YeOglrBR8hFbA17835jTmcCR09G6SZ7Wwm8NV7riw\n\
            woW15A1N2axuaAAcCxf9T48uehAmXrfApJygl2PWeKzzATUAuGzLLmQ0hNGVvUraxCJfiehtnMl\n\
            kWUiSZgjvmXKv6N2JtN8dHMHVEzPTBou4a25ozQIRAIGFvZYcDm5DW4CNJqFM1mTv2BEeOCW5hw\n\
            Bt60xm8kXOX4OGwgEyB/aHttWHPdAiFUoODo5j4MtcvajuWt\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=4 l= 257 prim: BIT STRING        \n"),
        maybe_rsa()
    );
}

#[test]
fn test_rsa_pss_sha512_salt64() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ours/rsa-pss-sha512-salt64.pem */ b"\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAtVDcg1BMqPneiNBL5+mjEB5mxjJzgkm\n\
            ClZR5z1jNht+As6+Mlgflni0bB8LjhWbIt+dZ6Bt4cSHOnAOnkMDOFwtrxJE6Eg1GQ2ux9nDVNv\n\
            rQkoOLznXrxMh/af0pcSo8kItDmkqbV/fi3Q7agpbcWc/4wTZOfO6lns4nb5s08oaUv3uF5Wc0s\n\
            ktNr6he6R3zSQ6YK5KZFzQdnEtGc4gwHWXZ9xt4JeANht3m4RNpMY89qZsZxmqoewYHuXQUAfl7\n\
            W0DC3hoxOoLwSqL2bt2zMMeR8WAo51YY0cJnzAEETcnWIM6ealb5Osj3iSEknxRTley47SsODQ0\n\
            maUUWj8wEjwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=4 l= 290 cons: SEQUENCE          \n\
            \x20   4:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   6:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  17:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  19:d=1  hl=4 l= 271 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MEEGCSqGSIb3DQEBCjA0oA8wDQYJYIZIAWUDBAIDBQChHDAaBgkqhkiG9w0BAQgwDQYJYIZIAWU\n\
            DBAIDBQCiAwIBQA==\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  65 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=  52 cons:  SEQUENCE          \n\
            \x20  15:d=2  hl=2 l=  15 cons:   cont [ 0 ]        \n\
            \x20  17:d=3  hl=2 l=  13 cons:    SEQUENCE          \n\
            \x20  19:d=4  hl=2 l=   9 prim:     OBJECT            :sha512\n\
            \x20  30:d=4  hl=2 l=   0 prim:     NULL              \n\
            \x20  32:d=2  hl=2 l=  28 cons:   cont [ 1 ]        \n\
            \x20  34:d=3  hl=2 l=  26 cons:    SEQUENCE          \n\
            \x20  36:d=4  hl=2 l=   9 prim:     OBJECT            :mgf1\n\
            \x20  47:d=4  hl=2 l=  13 cons:     SEQUENCE          \n\
            \x20  49:d=5  hl=2 l=   9 prim:      OBJECT            :sha512\n\
            \x20  60:d=5  hl=2 l=   0 prim:      NULL              \n\
            \x20  62:d=2  hl=2 l=   3 cons:   cont [ 2 ]        \n\
            \x20  64:d=3  hl=2 l=   1 prim:    INTEGER           :40\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            BEnGYY+GrDsvawb08kP/OZ0iWbG5yBlJpCIJ1YLPfTCjEouvBzwAkWpUEsI3zk0N8+xcMyJ3qOi\n\
            pIsX4YnFfPw==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4IBAQBPA1K787NaEycdAHDfil1/F2imI9PcVD5ZuloBz9Qj1q4ZfdZ9PMagunDBVRQoBr1VDhI\n\
            6VkDfyQvhKebIbSsfk/qJoNZGCZtsKhXcGm5ZI2+fUbbMW7EwlKle8SqXCHRAIICND/qwundcqp\n\
            kLNHOqOK8GRUYHnJcMmQbMCBUx9aw3IRu2LRp6FtBwA16stpSat/NlX+aH79f1B/uoFpDVzG7Kw\n\
            oqmAuv81vOVQSCNTn4MrCyxmJTLqbk6frXN7nRF+SQOPksUwXXYgpzGyFhrwgUHwkc3skNx/jOT\n\
            fpWnvjOUVbi80Sa9i7EIOcmt4IP4a3BRPWT/MTYDDPADIgVf\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=4 l= 257 prim: BIT STRING        \n"),
        maybe_rsa()
    );
}

#[test]
fn test_rsa_pss_sha256_salt32_corrupted_data() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ours/rsa-pss-sha256-salt32-corrupted-data.pem */ b"This has had DATA corrupted, so the signature is not valid.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAtVDcg1BMqPneiNBL5+mjEB5mxjJzgkm\n\
            ClZR5z1jNht+As6+Mlgflni0bB8LjhWbIt+dZ6Bt4cSHOnAOnkMDOFwtrxJE6Eg1GQ2ux9nDVNv\n\
            rQkoOLznXrxMh/af0pcSo8kItDmkqbV/fi3Q7agpbcWc/4wTZOfO6lns4nb5s08oaUv3uF5Wc0s\n\
            ktNr6he6R3zSQ6YK5KZFzQdnEtGc4gwHWXZ9xt4JeANht3m4RNpMY89qZsZxmqoewYHuXQUAfl7\n\
            W0DC3hoxOoLwSqL2bt2zMMeR8WAo51YY0cJnzAEETcnWIM6ealb5Osj3iSEknxRTley47SsODQ0\n\
            maUUWj8wEjwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=4 l= 290 cons: SEQUENCE          \n\
            \x20   4:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   6:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  17:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  19:d=1  hl=4 l= 271 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MEEGCSqGSIb3DQEBCjA0oA8wDQYJYIZIAWUDBAIBBQChHDAaBgkqhkiG9w0BAQgwDQYJYIZIAWU\n\
            DBAIBBQCiAwIBIA==\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  65 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=  52 cons:  SEQUENCE          \n\
            \x20  15:d=2  hl=2 l=  15 cons:   cont [ 0 ]        \n\
            \x20  17:d=3  hl=2 l=  13 cons:    SEQUENCE          \n\
            \x20  19:d=4  hl=2 l=   9 prim:     OBJECT            :sha256\n\
            \x20  30:d=4  hl=2 l=   0 prim:     NULL              \n\
            \x20  32:d=2  hl=2 l=  28 cons:   cont [ 1 ]        \n\
            \x20  34:d=3  hl=2 l=  26 cons:    SEQUENCE          \n\
            \x20  36:d=4  hl=2 l=   9 prim:     OBJECT            :mgf1\n\
            \x20  47:d=4  hl=2 l=  13 cons:     SEQUENCE          \n\
            \x20  49:d=5  hl=2 l=   9 prim:      OBJECT            :sha256\n\
            \x20  60:d=5  hl=2 l=   0 prim:      NULL              \n\
            \x20  62:d=2  hl=2 l=   3 cons:   cont [ 2 ]        \n\
            \x20  64:d=3  hl=2 l=   1 prim:    INTEGER           :20\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            K6BCjy4hCNAZBmRT+wS4h5wDg7pO67oHFabDt5cXNp8X6sLNH2vjICLtO2niPwZ/Yk2ySxC8MgO\n\
            /+U9sdSXxqA==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4IBAQCZqlXJhviFKOKHe1ssbm0ThtAnAbcuP3ACBZyfpBjfYlxAgltNzBnmEtxjsbZQPMXHDHy\n\
            Y+fdEXwK2vboCz7BzIRXcrcJGzjsBc2zPeNZlmhaadIoa5d8jy3kxnT+f3YVjKGZBqwDaqE5Kie\n\
            jhV0laTK+cNGFXo9a3ylICok+s4jVN2Y7qE+ImgyANbZyn1d6W6VnFf4GVvin2hFwTCcZnKA6Db\n\
            NYnArbbNmHmMB2S+1Kw9dAklnzZmwWgNSRirtTpUHTBIWYq3B0hPL8IzwKk89/iKDaY2fpV/Wnt\n\
            oL2mgM7oa/7+oQWa27BGYftYZmDpIQtNbUeO4VBnaeqGgA5f\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=4 l= 257 prim: BIT STRING        \n"),
        Err(invalid_rsa_signature())
    );
}

#[test]
fn test_rsa_pss_sha384_salt48_corrupted_data() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ours/rsa-pss-sha384-salt48-corrupted-data.pem */ b"This has had DATA corrupted, so the signature is not valid.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAtVDcg1BMqPneiNBL5+mjEB5mxjJzgkm\n\
            ClZR5z1jNht+As6+Mlgflni0bB8LjhWbIt+dZ6Bt4cSHOnAOnkMDOFwtrxJE6Eg1GQ2ux9nDVNv\n\
            rQkoOLznXrxMh/af0pcSo8kItDmkqbV/fi3Q7agpbcWc/4wTZOfO6lns4nb5s08oaUv3uF5Wc0s\n\
            ktNr6he6R3zSQ6YK5KZFzQdnEtGc4gwHWXZ9xt4JeANht3m4RNpMY89qZsZxmqoewYHuXQUAfl7\n\
            W0DC3hoxOoLwSqL2bt2zMMeR8WAo51YY0cJnzAEETcnWIM6ealb5Osj3iSEknxRTley47SsODQ0\n\
            maUUWj8wEjwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=4 l= 290 cons: SEQUENCE          \n\
            \x20   4:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   6:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  17:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  19:d=1  hl=4 l= 271 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MEEGCSqGSIb3DQEBCjA0oA8wDQYJYIZIAWUDBAICBQChHDAaBgkqhkiG9w0BAQgwDQYJYIZIAWU\n\
            DBAICBQCiAwIBMA==\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  65 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=  52 cons:  SEQUENCE          \n\
            \x20  15:d=2  hl=2 l=  15 cons:   cont [ 0 ]        \n\
            \x20  17:d=3  hl=2 l=  13 cons:    SEQUENCE          \n\
            \x20  19:d=4  hl=2 l=   9 prim:     OBJECT            :sha384\n\
            \x20  30:d=4  hl=2 l=   0 prim:     NULL              \n\
            \x20  32:d=2  hl=2 l=  28 cons:   cont [ 1 ]        \n\
            \x20  34:d=3  hl=2 l=  26 cons:    SEQUENCE          \n\
            \x20  36:d=4  hl=2 l=   9 prim:     OBJECT            :mgf1\n\
            \x20  47:d=4  hl=2 l=  13 cons:     SEQUENCE          \n\
            \x20  49:d=5  hl=2 l=   9 prim:      OBJECT            :sha384\n\
            \x20  60:d=5  hl=2 l=   0 prim:      NULL              \n\
            \x20  62:d=2  hl=2 l=   3 cons:   cont [ 2 ]        \n\
            \x20  64:d=3  hl=2 l=   1 prim:    INTEGER           :30\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            TDrlz5dKOqfOQhirwHj00bsVlf+0WEe2qMe9l6SVr9SHB4Eow26r+aU7+pGZFp774O041xIeU2g\n\
            ZHYzNWBjGZQ==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4IBAQBvlL4AuwL3hEobMolBzR/0gzuJ9u4ATWEPO5uTiBtdJ5Nx9O6gFCrtZMwfEU9q4bzazKV\n\
            yWRSpn23GZjlmNYhFCNlfY3l6IlhxGEVz/YeOglrBR8hFbA17835jTmcCR09G6SZ7Wwm8NV7riw\n\
            woW15A1N2axuaAAcCxf9T48uehAmXrfApJygl2PWeKzzATUAuGzLLmQ0hNGVvUraxCJfiehtnMl\n\
            kWUiSZgjvmXKv6N2JtN8dHMHVEzPTBou4a25ozQIRAIGFvZYcDm5DW4CNJqFM1mTv2BEeOCW5hw\n\
            Bt60xm8kXOX4OGwgEyB/aHttWHPdAiFUoODo5j4MtcvajuWt\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=4 l= 257 prim: BIT STRING        \n"),
        Err(invalid_rsa_signature())
    );
}

#[test]
fn test_rsa_pss_sha512_salt64_corrupted_data() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ours/rsa-pss-sha512-salt64-corrupted-data.pem */ b"This has had DATA corrupted, so the signature is not valid.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAtVDcg1BMqPneiNBL5+mjEB5mxjJzgkm\n\
            ClZR5z1jNht+As6+Mlgflni0bB8LjhWbIt+dZ6Bt4cSHOnAOnkMDOFwtrxJE6Eg1GQ2ux9nDVNv\n\
            rQkoOLznXrxMh/af0pcSo8kItDmkqbV/fi3Q7agpbcWc/4wTZOfO6lns4nb5s08oaUv3uF5Wc0s\n\
            ktNr6he6R3zSQ6YK5KZFzQdnEtGc4gwHWXZ9xt4JeANht3m4RNpMY89qZsZxmqoewYHuXQUAfl7\n\
            W0DC3hoxOoLwSqL2bt2zMMeR8WAo51YY0cJnzAEETcnWIM6ealb5Osj3iSEknxRTley47SsODQ0\n\
            maUUWj8wEjwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=4 l= 290 cons: SEQUENCE          \n\
            \x20   4:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   6:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  17:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  19:d=1  hl=4 l= 271 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MEEGCSqGSIb3DQEBCjA0oA8wDQYJYIZIAWUDBAIDBQChHDAaBgkqhkiG9w0BAQgwDQYJYIZIAWU\n\
            DBAIDBQCiAwIBQA==\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  65 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :rsassaPss\n\
            \x20  13:d=1  hl=2 l=  52 cons:  SEQUENCE          \n\
            \x20  15:d=2  hl=2 l=  15 cons:   cont [ 0 ]        \n\
            \x20  17:d=3  hl=2 l=  13 cons:    SEQUENCE          \n\
            \x20  19:d=4  hl=2 l=   9 prim:     OBJECT            :sha512\n\
            \x20  30:d=4  hl=2 l=   0 prim:     NULL              \n\
            \x20  32:d=2  hl=2 l=  28 cons:   cont [ 1 ]        \n\
            \x20  34:d=3  hl=2 l=  26 cons:    SEQUENCE          \n\
            \x20  36:d=4  hl=2 l=   9 prim:     OBJECT            :mgf1\n\
            \x20  47:d=4  hl=2 l=  13 cons:     SEQUENCE          \n\
            \x20  49:d=5  hl=2 l=   9 prim:      OBJECT            :sha512\n\
            \x20  60:d=5  hl=2 l=   0 prim:      NULL              \n\
            \x20  62:d=2  hl=2 l=   3 cons:   cont [ 2 ]        \n\
            \x20  64:d=3  hl=2 l=   1 prim:    INTEGER           :40\n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            BENGYY+GrDsvawb08kP/OZ0iWbG5yBlJpCIJ1YLPfTCjEouvBzwAkWpUEsI3zk0N8+xcMyJ3qOi\n\
            pIsX4YnFfPw==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4IBAQBPA1K787NaEycdAHDfil1/F2imI9PcVD5ZuloBz9Qj1q4ZfdZ9PMagunDBVRQoBr1VDhI\n\
            6VkDfyQvhKebIbSsfk/qJoNZGCZtsKhXcGm5ZI2+fUbbMW7EwlKle8SqXCHRAIICND/qwundcqp\n\
            kLNHOqOK8GRUYHnJcMmQbMCBUx9aw3IRu2LRp6FtBwA16stpSat/NlX+aH79f1B/uoFpDVzG7Kw\n\
            oqmAuv81vOVQSCNTn4MrCyxmJTLqbk6frXN7nRF+SQOPksUwXXYgpzGyFhrwgUHwkc3skNx/jOT\n\
            fpWnvjOUVbi80Sa9i7EIOcmt4IP4a3BRPWT/MTYDDPADIgVf\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=4 l= 257 prim: BIT STRING        \n"),
        Err(invalid_rsa_signature())
    );
}

#[test]
fn test_rsa_using_ec_key() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa-using-ec-key.pem */ b"This test specifies an RSA PKCS#1 v1.5 signature algorithm (and a valid RSA\n\
            signature), HOWEVER it provides an EC key. Verification should fail.\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEnLDPaTA9r8dh1ORoe07PA55tNKuWSvgIENjVWKS\n\
            o1vctUSM6F4iSCobuCKGWLHnvoxf7eHnil9rSFG25lfoceA==\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=2 l=  89 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=  19 cons:  SEQUENCE          \n\
            \x20   4:d=2  hl=2 l=   7 prim:   OBJECT            :id-ecPublicKey\n\
            \x20  13:d=2  hl=2 l=   8 prim:   OBJECT            :prime256v1\n\
            \x20  23:d=1  hl=2 l=  66 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBCwUA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :sha256WithRSAEncryption\n\
            \x20  13:d=1  hl=2 l=   0 prim:  NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            MIIB46ADAgECAgkA3l4tFOVii0UwDQYJKoZIhvcNAQELBQAwVjELMAkGA1UEBhMCQVUxEzARBgN\n\
            VBAgMClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0ZDEPMA0GA1\n\
            UEAwwGTXkga2V5MB4XDTE1MDcwMjE3MDYzOVoXDTE2MDcwMTE3MDYzOVowVjELMAkGA1UEBhMCQ\n\
            VUxEzARBgNVBAgMClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0\n\
            ZDEPMA0GA1UEAwwGTXkga2V5MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQCqR+B2Mj1irNp\n\
            1JnY2zQIQRQPz7ybs6mUjHT3hf5APyaig2u6fBPThqxssgg0YviqIj/70hVK/JXcqP1zgR5AhsA\n\
            0agnwAjfB/ow4EH+3HEYV52qpxN98pUxC+1l2hgVtn8xCS/JGyjK+6dv+lZw3ixJoX2RjVtdJ4/\n\
            cn318EhhQIDAQABo1AwTjAdBgNVHQ4EFgQUzQBVKTEknyLndWd2HTsBdTKvyikwHwYDVR0jBBgw\n\
            FoAUzQBVKTEknyLndWd2HTsBdTKvyikwDAYDVR0TBAUwAwEB/w==\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4GBADrHSmFSJw/Gv7hs5PNzpaJwAri/sitarIZfzN/SjR+n8L8yeTEoiDb1+BkxlFvXvPHTaOK\n\
            oO3WlslNNOxh1W5/JkYYGOUkCcyIjnln6qS560imcr3VNjomT/M8M2Iss+rJiKau1TRuaP7H8i6\n\
            +Gqf3saGdr8/LnvFAdNQvkalQt\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=3 l= 129 prim: BIT STRING        \n"),
        Err(unsupported_for_rsa(
            &alg_id::RSA_PKCS1_SHA256,
            &alg_id::ECDSA_P256
        ))
    );
}

#[test]
fn test_rsa2048_pkcs1_sha512() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/rsa2048-pkcs1-sha512.pem */ b"This test data was produced by creating a self-signed RSA cert using OpenSSL,\n\
            and then extracting the relevant fields.\n\
            \n\
            It uses RSA PKCS#1 v1.5 with SHA-512 and a 2048-bit key.\n\
            \n\
            (1) Generate self-signed certificate\n\
            \n\
            \x20 openssl genrsa -out rsa_key.pem 2048\n\
            \x20 openssl req -new -key rsa_key.pem -x509 -nodes -days 365 -sha512 -out cert.pem\n\
            \n\
            (2) Extract public key\n\
            \n\
            \x20 openssl x509 -in cert.pem -pubkey -noout > pubkey.pem\n\
            \x20 cat pubkey.pem\n\
            \n\
            (3) Extract signed data (tbsCertificate)\n\
            \n\
            \x20 openssl asn1parse -in cert.pem -out tbs -noout -strparse 4\n\
            \x20 base64 tbs\n\
            \n\
            (4) Extract signature algorithm\n\
            \n\
            \x20 # Find the offset of the signature algorithm near the end (589 in this case)\n\
            \x20 openssl asn1parse -in cert.pem\n\
            \n\
            \x20 openssl asn1parse -in cert.pem -out alg -noout -strparse 589\n\
            \x20 base64 alg\n\
            \n\
            (5) Extract the signature\n\
            \n\
            \x20 # Find the final offset of BIT STRING (506 in this case)\n\
            \x20 openssl asn1parse -in cert.pem\n\
            \n\
            \x20 openssl asn1parse -in cert.pem -out sig -noout -strparse 506\n\
            \x20 base64 sig\n\
            \n\
            \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAzcu2shJRrXFAwMkf30y2AY1zIg9VF/h\n\
            egYcejzdR2AzUb8vU2TXld2i8pp44l+DrvtqmzS7G+yxx3uOx+zsoqBaUT0c9HfkbE+IRmcLkQF\n\
            vYpSpm6Eu8OS14CSmEtiR91Et8LR0+bd0Gn3pgmb+epFJBaBPeDSiI/smqKCs7yP04+tS4Q4r47\n\
            G04LhSp4/hmqH32b4Gcm9nsihHV9FfPfVdxDQUEJp3AgyBPwhPZEAyhoQS73TjjxXHqJRSz37Sl\n\
            ueMVPuNncqbT4nAMKz25J1CtRlQh21uZzfY2QRP3m6rAZquQUos1febC6A7qmhQljWKKmXtfVY+\n\
            fAamstdHrWwIDAQAB\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=4 l= 290 cons: SEQUENCE          \n\
            \x20   4:d=1  hl=2 l=  13 cons:  SEQUENCE          \n\
            \x20   6:d=2  hl=2 l=   9 prim:   OBJECT            :rsaEncryption\n\
            \x20  17:d=2  hl=2 l=   0 prim:   NULL              \n\
            \x20  19:d=1  hl=4 l= 271 prim:  BIT STRING        \n\
            \n\
            \n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MA0GCSqGSIb3DQEBDQUA\n\
            -----END ALGORITHM-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  13 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   9 prim:  OBJECT            :sha512WithRSAEncryption\n\
            \x20  13:d=1  hl=2 l=   0 prim:  NULL              \n\
            \n\
            \n\
            \n\
            -----BEGIN DATA-----\n\
            MIICRaADAgECAgkA7jWRLkwHvHswDQYJKoZIhvcNAQENBQAwRTELMAkGA1UEBhMCQVUxEzARBgN\n\
            VBAgMClNvbWUtU3RhdGUxITAfBgNVBAoMGEludGVybmV0IFdpZGdpdHMgUHR5IEx0ZDAeFw0xNT\n\
            A3MjgwMjIyMzFaFw0xNjA3MjcwMjIyMzFaMEUxCzAJBgNVBAYTAkFVMRMwEQYDVQQIDApTb21lL\n\
            VN0YXRlMSEwHwYDVQQKDBhJbnRlcm5ldCBXaWRnaXRzIFB0eSBMdGQwggEiMA0GCSqGSIb3DQEB\n\
            AQUAA4IBDwAwggEKAoIBAQDNy7ayElGtcUDAyR/fTLYBjXMiD1UX+F6Bhx6PN1HYDNRvy9TZNeV\n\
            3aLymnjiX4Ou+2qbNLsb7LHHe47H7OyioFpRPRz0d+RsT4hGZwuRAW9ilKmboS7w5LXgJKYS2JH\n\
            3US3wtHT5t3QafemCZv56kUkFoE94NKIj+yaooKzvI/Tj61LhDivjsbTguFKnj+GaoffZvgZyb2\n\
            eyKEdX0V899V3ENBQQmncCDIE/CE9kQDKGhBLvdOOPFceolFLPftKW54xU+42dyptPicAwrPbkn\n\
            UK1GVCHbW5nN9jZBE/ebqsBmq5BSizV95sLoDuqaFCWNYoqZe19Vj58Bqay10etbAgMBAAGjUDB\n\
            OMB0GA1UdDgQWBBRsCPajkEscZM6SpLbNTa/7dY5azzAfBgNVHSMEGDAWgBRsCPajkEscZM6SpL\n\
            bNTa/7dY5azzAMBgNVHRMEBTADAQH/\n\
            -----END DATA-----\n\
            \n\
            \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A4IBAQAhKSNq+X/CfzhtNsMo6MJpTBjJBV5fhHerIZr6e3ozCTBCR29vYsVnJ4/6i5lL1pNeOhM\n\
            ldthnuSlMzTS1Zme1OqRWB3U8QmwCFwhDxW/i4fdT8kxDAmELNp4z0GcXbe27V895PE0R/m8P47\n\
            B6xbra+SQlEMW12K1EndUqrO6vgLbobV14mveWdgc0KIOnDKgsTHV8NTV1w3qtp1ujfvizYfBZu\n\
            yyMOA1yZPDpREZtClro7lufwDQ7+LgSdtNLMDAMzapfIjAEPVNVLmJzMgzaHqMsZM8gP8vWAdfc\n\
            R4mCmWXVotrM6d1rjJGdRADAONYCC4/+d1IMkVGoVfpaej6I\n\
            -----END SIGNATURE-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=4 l= 257 prim: BIT STRING        \n"),
        maybe_rsa()
    );
}

#[test]
fn test_ecdsa_prime256v1_sha256() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ours/ecdsa-prime256v1-sha256.pem */ b"The key, message, and signature come from wycheproof ecdsa_secp256r1_sha256_test.json\n\
            \n\
            The signature was wrapped in an additional BITSTRING.\n\
            \n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=2 l=  89 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=  19 cons:  SEQUENCE          \n\
            \x20   4:d=2  hl=2 l=   7 prim:   OBJECT            :id-ecPublicKey\n\
            \x20  13:d=2  hl=2 l=   8 prim:   OBJECT            :prime256v1\n\
            \x20  23:d=1  hl=2 l=  66 prim:  BIT STRING        \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEBKrsc2NXJvIT+4qeZNo7hjLkFJWpRNAEW1IuunJ\n\
            A+tWH2TFXmKqjpboBd1eHztBeqve04J/IHW0apUboNl1SXQ==\n\
            -----END PUBLIC KEY-----\n\
            \n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  10 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   8 prim:  OBJECT            :ecdsa-with-SHA256\n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MAoGCCqGSM49BAMC\n\
            -----END ALGORITHM-----\n\
            \n\
            -----BEGIN DATA-----\n\
            MTIzNDAw\n\
            -----END DATA-----\n\
            \n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=2 l=  73 prim: BIT STRING        \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A0kAMEYCIQCo6hUMuAEl1zgcTB8dqOneJxH5kXBgQGpz15BFGeUTiAIhAPOrn6aL1HlzpzstQEg\n\
            MK6UMIsnXbsIXJXKIKTKFRJuG\n\
            -----END SIGNATURE-----\n"),
        (Ok(()))
    );
}

#[test]
fn test_ecdsa_prime256v1_sha256_compressed() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ours/ecdsa-prime256v1-sha256-compressed.pem */ b"Copy of the uncompressed version, but with the public key compressed manually\n\
            using `openssl ec`.\n\
            \n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=2 l=  57 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=  19 cons:  SEQUENCE          \n\
            \x20   4:d=2  hl=2 l=   7 prim:   OBJECT            :id-ecPublicKey\n\
            \x20  13:d=2  hl=2 l=   8 prim:   OBJECT            :prime256v1\n\
            \x20  23:d=1  hl=2 l=  34 prim:  BIT STRING        \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MDkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDIgADBKrsc2NXJvIT+4qeZNo7hjLkFJWpRNAEW1IuunJ\n\
            A+tU=\n\
            -----END PUBLIC KEY-----\n\
            \n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  10 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   8 prim:  OBJECT            :ecdsa-with-SHA256\n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MAoGCCqGSM49BAMC\n\
            -----END ALGORITHM-----\n\
            \n\
            -----BEGIN DATA-----\n\
            MTIzNDAw\n\
            -----END DATA-----\n\
            \n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=2 l=  73 prim: BIT STRING        \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A0kAMEYCIQCo6hUMuAEl1zgcTB8dqOneJxH5kXBgQGpz15BFGeUTiAIhAPOrn6aL1HlzpzstQEg\n\
            MK6UMIsnXbsIXJXKIKTKFRJuG\n\
            -----END SIGNATURE-----\n"),
        OK_IF_POINT_COMPRESSION_SUPPORTED
    );
}

#[test]
fn test_ecdsa_prime256v1_sha256_spki_inside_spki() {
    assert_eq!(
        test_verify_signed_data(/* bytes of ../third-party/chromium/data/verify_signed_data/ours/ecdsa-prime256v1-sha256-spki-inside-spki.pem */ b"This is a copy of ecdsa-prime256v1-sha256.pem, but\n\
            with the SPKI BIT STRING being the SPKI again.\n\
            \n\
            \n\
            $ openssl asn1parse -i < [PUBLIC KEY]\n\
            \x20   0:d=0  hl=2 l= 115 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=  19 cons:  SEQUENCE          \n\
            \x20   4:d=2  hl=2 l=   7 prim:   OBJECT            :id-ecPublicKey\n\
            \x20  13:d=2  hl=2 l=   8 prim:   OBJECT            :prime256v1\n\
            \x20  23:d=1  hl=2 l=  92 prim:  BIT STRING        \n\
            \n\
            -----BEGIN PUBLIC KEY-----\n\
            MHMwEwYHKoZIzj0CAQYIKoZIzj0DAQcDXAAwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAAQEqux\n\
            zY1cm8hP7ip5k2juGMuQUlalE0ARbUi66ckD61YfZMVeYqqOlugF3V4fO0F6q97Tgn8gdbRqlRu\n\
            g2XVJd\n\
            -----END PUBLIC KEY-----\n\
            \n\
            $ openssl asn1parse -i < [ALGORITHM]\n\
            \x20   0:d=0  hl=2 l=  10 cons: SEQUENCE          \n\
            \x20   2:d=1  hl=2 l=   8 prim:  OBJECT            :ecdsa-with-SHA256\n\
            \n\
            -----BEGIN ALGORITHM-----\n\
            MAoGCCqGSM49BAMC\n\
            -----END ALGORITHM-----\n\
            \n\
            -----BEGIN DATA-----\n\
            MTIzNDAw\n\
            -----END DATA-----\n\
            \n\
            $ openssl asn1parse -i < [SIGNATURE]\n\
            \x20   0:d=0  hl=2 l=  73 prim: BIT STRING        \n\
            \n\
            -----BEGIN SIGNATURE-----\n\
            A0kAMEYCIQCo6hUMuAEl1zgcTB8dqOneJxH5kXBgQGpz15BFGeUTiAIhAPOrn6aL1HlzpzstQEg\n\
            MK6UMIsnXbsIXJXKIKTKFRJuG\n\
            -----END SIGNATURE-----\n"),
        Err(Error::InvalidSignatureForPublicKey)
    );
}

#[test]
fn test_signature_algorithms() {
    // Keratine: the algorithms are keratine_alg_tests.rs's, which holds this module itself, and Ed25519 isn't one of
    // them; upstream has `use super::super::{` and `ECDSA_P384_SHA384, ED25519,`.
    use super::{
        ECDSA_P256_SHA256, ECDSA_P256_SHA384, ECDSA_P384_SHA256, ECDSA_P384_SHA384,
        RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_2048_8192_SHA256_ABSENT_PARAMS,
        RSA_PKCS1_2048_8192_SHA384, RSA_PKCS1_2048_8192_SHA384_ABSENT_PARAMS,
        RSA_PKCS1_2048_8192_SHA512, RSA_PKCS1_2048_8192_SHA512_ABSENT_PARAMS,
        RSA_PKCS1_3072_8192_SHA384, RSA_PSS_2048_8192_SHA256_LEGACY_KEY,
        RSA_PSS_2048_8192_SHA384_LEGACY_KEY, RSA_PSS_2048_8192_SHA512_LEGACY_KEY,
    };

    check_signature_alg_id(
        ECDSA_P256_SHA256,
        "OBJECT IDENTIFIER { 1.2.840.10045.4.3.2 }",
    );
    check_signature_alg_id(
        ECDSA_P256_SHA384,
        "OBJECT IDENTIFIER { 1.2.840.10045.4.3.3 }",
    );
    check_signature_alg_id(
        ECDSA_P384_SHA256,
        "OBJECT IDENTIFIER { 1.2.840.10045.4.3.2 }",
    );
    check_signature_alg_id(
        ECDSA_P384_SHA384,
        "OBJECT IDENTIFIER { 1.2.840.10045.4.3.3 }",
    );
    check_signature_alg_id(
        RSA_PKCS1_2048_8192_SHA256,
        "OBJECT IDENTIFIER { 1.2.840.113549.1.1.11 }, NULL",
    );
    check_signature_alg_id(
        RSA_PKCS1_2048_8192_SHA384,
        "OBJECT IDENTIFIER { 1.2.840.113549.1.1.12 }, NULL",
    );
    check_signature_alg_id(
        RSA_PKCS1_2048_8192_SHA512,
        "OBJECT IDENTIFIER { 1.2.840.113549.1.1.13 }, NULL",
    );
    check_signature_alg_id(
        RSA_PKCS1_2048_8192_SHA256_ABSENT_PARAMS,
        "OBJECT IDENTIFIER { 1.2.840.113549.1.1.11 }",
    );
    check_signature_alg_id(
        RSA_PKCS1_2048_8192_SHA384_ABSENT_PARAMS,
        "OBJECT IDENTIFIER { 1.2.840.113549.1.1.12 }",
    );
    check_signature_alg_id(
        RSA_PKCS1_2048_8192_SHA512_ABSENT_PARAMS,
        "OBJECT IDENTIFIER { 1.2.840.113549.1.1.13 }",
    );
    check_signature_alg_id(
        RSA_PKCS1_3072_8192_SHA384,
        "OBJECT IDENTIFIER { 1.2.840.113549.1.1.12 }, NULL",
    );

    /*
     * OpenSSL output for comparison:
     *
     *     0:d=0  hl=2 l=   9 prim: OBJECT            :rsassaPss
     *    11:d=0  hl=2 l=  52 cons: SEQUENCE
     *    13:d=1  hl=2 l=  15 cons:  cont [ 0 ]
     *    15:d=2  hl=2 l=  13 cons:   SEQUENCE
     *    17:d=3  hl=2 l=   9 prim:    OBJECT            :sha256
     *    28:d=3  hl=2 l=   0 prim:    NULL
     *    30:d=1  hl=2 l=  28 cons:  cont [ 1 ]
     *    32:d=2  hl=2 l=  26 cons:   SEQUENCE
     *    34:d=3  hl=2 l=   9 prim:    OBJECT            :mgf1
     *    45:d=3  hl=2 l=  13 cons:    SEQUENCE
     *    47:d=4  hl=2 l=   9 prim:     OBJECT            :sha256
     *    58:d=4  hl=2 l=   0 prim:     NULL
     *    60:d=1  hl=2 l=   3 cons:  cont [ 2 ]
     *    62:d=2  hl=2 l=   1 prim:   INTEGER           :20
     */
    check_signature_alg_id(
        RSA_PSS_2048_8192_SHA256_LEGACY_KEY,
        "OBJECT IDENTIFIER { 1.2.840.113549.1.1.10 }, \
        SEQUENCE { \
        [0] { SEQUENCE { OBJECT IDENTIFIER { 2.16.840.1.101.3.4.2.1 }, NULL } }, \
        [1] { SEQUENCE { OBJECT IDENTIFIER { 1.2.840.113549.1.1.8 }, SEQUENCE { OBJECT IDENTIFIER { 2.16.840.1.101.3.4.2.1 }, NULL } } }, \
        [2] { INTEGER 0x20 } \
        }",
    );
    check_signature_alg_id(
        RSA_PSS_2048_8192_SHA384_LEGACY_KEY,
        "OBJECT IDENTIFIER { 1.2.840.113549.1.1.10 }, \
        SEQUENCE { \
        [0] { SEQUENCE { OBJECT IDENTIFIER { 2.16.840.1.101.3.4.2.2 }, NULL } }, \
        [1] { SEQUENCE { OBJECT IDENTIFIER { 1.2.840.113549.1.1.8 }, SEQUENCE { OBJECT IDENTIFIER { 2.16.840.1.101.3.4.2.2 }, NULL } } }, \
        [2] { INTEGER 0x30 } \
        }",
    );
    check_signature_alg_id(
        RSA_PSS_2048_8192_SHA512_LEGACY_KEY,
        "OBJECT IDENTIFIER { 1.2.840.113549.1.1.10 }, \
        SEQUENCE { \
        [0] { SEQUENCE { OBJECT IDENTIFIER { 2.16.840.1.101.3.4.2.3 }, NULL } }, \
        [1] { SEQUENCE { OBJECT IDENTIFIER { 1.2.840.113549.1.1.8 }, SEQUENCE { OBJECT IDENTIFIER { 2.16.840.1.101.3.4.2.3 }, NULL } } }, \
        [2] { INTEGER 0x40 } \
        }",
    );
    // Keratine: kera_webpki_algs has no Ed25519; upstream has
    // `check_signature_alg_id(ED25519, "OBJECT IDENTIFIER { 1.3.101.112 }");`.

    fn check_signature_alg_id(alg: &dyn pki_types::SignatureVerificationAlgorithm, expect: &str) {
        std::println!("checking {alg:?}");
        untrusted::Input::from(alg.signature_alg_id().as_ref())
            .read_all((), |rd| {
                assert_eq!(der2text(rd), expect);
                Ok(())
            })
            .unwrap();
    }
}

fn der2text(rd: &mut untrusted::Reader<'_>) -> String {
    let mut items = Vec::new();

    while !rd.at_end() {
        let (tag, value) = der::read_tag_and_get_value(rd).unwrap();
        let output = match tag {
            tag if tag == der::Tag::OID.into() => {
                let mut output = String::from("OBJECT IDENTIFIER { ");
                output.push_str(
                    &crate::verify_cert::OidDecoder::new(value.as_slice_less_safe())
                        .map(|limb| limb.to_string())
                        .collect::<Vec<String>>()
                        .join("."),
                );
                output.push_str(" }");
                output
            }
            TAG_NULL => "NULL".to_string(),
            tag if tag == der::Tag::Integer.into() => {
                let mut output = String::from("INTEGER 0x");
                for byte in value.as_slice_less_safe() {
                    output.push_str(&format!("{:02x?}", byte));
                }
                output
            }
            tag if tag == der::Tag::Sequence.into() => {
                let mut output = String::from("SEQUENCE { ");
                output.push_str(&der2text(&mut untrusted::Reader::new(value)));
                output.push_str(" }");
                output
            }
            tag if tag & (der::CONTEXT_SPECIFIC | der::CONSTRUCTED)
                == (der::CONTEXT_SPECIFIC | der::CONSTRUCTED) =>
            {
                let mut output = format!("[{}] {{ ", tag & 0xf);
                output.push_str(&der2text(&mut untrusted::Reader::new(value)));
                output.push_str(" }");
                output
            }
            unhandled => panic!("extend der2text for tag 0x{unhandled:x?}"),
        };
        items.push(output);
    }

    items.join(", ")
}

const TAG_NULL: u8 = 0x05;

struct TestSignedData {
    spki: Vec<u8>,
    data: Vec<u8>,
    algorithm: Vec<u8>,
    signature: Vec<u8>,
}

fn parse_test_signed_data(file_contents: &[u8]) -> TestSignedData {
    let mut lines = core::str::from_utf8(file_contents).unwrap().lines();
    let spki = read_pem_section(&mut lines, "PUBLIC KEY");
    let algorithm = read_pem_section(&mut lines, "ALGORITHM");
    let data = read_pem_section(&mut lines, "DATA");
    let signature = read_pem_section(&mut lines, "SIGNATURE");

    TestSignedData {
        spki,
        data,
        algorithm,
        signature,
    }
}

use core::str::Lines;

fn read_pem_section(lines: &mut Lines<'_>, section_name: &str) -> Vec<u8> {
    // Skip comments and header
    let begin_section = format!("-----BEGIN {section_name}-----");
    loop {
        let line = lines.next().unwrap();
        if line == begin_section {
            break;
        }
    }

    let mut base64 = String::new();

    let end_section = format!("-----END {section_name}-----");
    loop {
        let line = lines.next().unwrap();
        if line == end_section {
            break;
        }
        base64.push_str(line);
    }

    general_purpose::STANDARD.decode(&base64).unwrap()
}
