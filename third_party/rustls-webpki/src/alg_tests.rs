// Copyright 2015 Brian Smith.
//
// Permission to use, copy, modify, and/or distribute this software for any
// purpose with or without fee is hereby granted, provided that the above
// copyright notice and this permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHORS DISCLAIM ALL WARRANTIES
// WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
// MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHORS BE LIABLE FOR
// ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
// WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
// ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
// OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.

#![allow(clippy::duplicate_mod)]

use alloc::string::String;
use alloc::vec::Vec;

use base64::{Engine as _, engine::general_purpose};
use pki_types::alg_id;

use crate::error::{DerTypeId, Error, UnsupportedSignatureAlgorithmForPublicKeyContext};
use crate::verify_cert::Budget;
use crate::{der, signed_data};

use super::{
    OK_IF_POINT_COMPRESSION_SUPPORTED, SUPPORTED_ALGORITHMS_IN_TESTS, invalid_rsa_signature,
    maybe_rsa, unsupported, unsupported_for_ecdsa, unsupported_for_rsa,
};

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

    signed_data::verify_signed_data(
        SUPPORTED_ALGORITHMS_IN_TESTS,
        spki_value,
        &signed_data,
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
        Err(Error::UnsupportedSignatureAlgorithmForPublicKeyContext(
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
        Err(Error::UnsupportedSignatureAlgorithmForPublicKeyContext(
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

#[cfg(all(feature = "aws-lc-rs", not(feature = "aws-lc-rs-fips")))]
mod ml_dsa {
    use pki_types::CertificateDer;
    use pki_types::pem::PemObject;
    use untrusted::Input;

    use super::*;
    use crate::cert::Cert;
    use crate::signed_data::verify_signed_data;

    /// From <https://www.ietf.org/archive/id/draft-ietf-lamps-dilithium-certificates-11.html#name-example-certificates>.
    #[test]
    fn self_signed_ml_dsa_44() {
        let pem = /* bytes of ../tests/tls_server_certs/ml-dsa-44-certificate.pem */ b"-----BEGIN CERTIFICATE-----\n\
            MIIPlDCCBgqgAwIBAgIUFZ/+byL9XMQsUk32/V4o0N44804wCwYJYIZIAWUDBAMR\n\
            MCIxDTALBgNVBAoTBElFVEYxETAPBgNVBAMTCExBTVBTIFdHMB4XDTIwMDIwMzA0\n\
            MzIxMFoXDTQwMDEyOTA0MzIxMFowIjENMAsGA1UEChMESUVURjERMA8GA1UEAxMI\n\
            TEFNUFMgV0cwggUyMAsGCWCGSAFlAwQDEQOCBSEA17K0clSq4NtF55MNSpjSyX2P\n\
            E5fReJ2voXAksxbpvslPyZRtQvGbeadBO7qjPnFJy0LtURVpOsBB+suYit61/g4d\n\
            hjEYSZW1ksOX0ilOLhT5CqQUujgmiZrEP0zMrLwm6agyuVEY1ctDPL75ZgsAE44I\n\
            F/YediyidMNq1VTrIqrBFi5KsBrLoeOMTv2PgLZbMz0PcuVd/nHOnB67mInnxWEG\n\
            wP1zgDoq7P6v3teqPLLO2lTRK9jNNqeM+XWUO0er0l6ICsRS5XQu0ejRqCr6huWQ\n\
            x1jBWuTShA2SvKGlCQ9ASWWX/KfYuVE/GhvabpUKqpjeRnUH1KT1pPBZkhZYLDVy\n\
            9i7aiQWrNYFnDEoCd3oz4Mpylf2PT/bRoKOnaD1l9fX3/GDaAj6CbF+SFEwC99G6\n\
            EHWYdVPqk2f8122ZC3+pnNRa/biDbUPkWfUYffBYR5cJoB6mg1k1+nBGCZDNPcG6\n\
            QBupS6sd3kGsZ6szGdysoGBI1MTu8n7hOpwX0FOPQw8tZC3CQVZg3niHfY2KvHJS\n\
            OXjAQuQoX0MZhGxEEmJCl2hEwQ5Va6IVtacZ5Z0MayqW05hZBx/cws3nUkp77a5U\n\
            6FsxjoVOj+Ky8+36yXGRKCcKr9HlBEw6T9r9n/MfkHhLjo5FlhRKDa9YZRHT2ZYr\n\
            nqla8Ze05fxg8rHtFd46W+9fib3HnZEFHZsoFudPpUUx79wcvnTUSIV/R2vNWPIc\n\
            C2U7O3ak4HamVZowJxhVXMY/dIWaq6uSXwI4YcqM0Pe62yhx9n1VMm10URNa1F9K\n\
            G6aRGPuyyKMO7JOS7z+XcGbJrdXHEMxkexUU0hfZWMcBfD6Q/SDATmdLkEhuk3Cj\n\
            GgAdMvRzl55JBnSefkd/oLdFCPil8jeDErg8Jb04jKCw//dHi69CtxZn7arJfEax\n\
            KWQ+WG5bBVoMIRlG1PNuZ1vtWGD6BCoxXZgmFk1qkjfDWl+/SVSQpb1N8ki5XEqu\n\
            d4S2BWcxZqxCRbW0sIKgnpMj5i8geMW3Z4NEbe/XNq06NwLUmwiYRJAKYYMzl7xE\n\
            GbMNepegs4fBkRR0xNQbU+Mql3rLbw6nXbZbs55Z5wHnaVfe9vLURVnDGncSK1IE\n\
            47XCGfFoixTtC8C4AbPm6C3NQ+nA6fQXRM2YFb0byIINi7Ej8E+s0bG2hd1aKxuN\n\
            u/PtkzZw8JWhgLTxktCLELj6u9/MKyRRjjLuoKXgyQTKhEeACD87DNLQuLavZ7w1\n\
            W5SUAl3HsKePqA46Lb/rUTKIUdYHgZjpSTZRrnh+wCUfkiujDp9R32Km1yeEzz3S\n\
            BTkxdt+jJKUSvZSXCjbdNKUUqGeR8Os28BRbCatkZRtKAxOymWEaKhxIiRYnWYdo\n\
            oxFAYLpEQ0ht9RUioc6IswmFwhb45u0XjdVnswSg1Mr7qIKig0LxepqiauWNtjAI\n\
            PSw1j99WbD9dYqQoVnvJ6ozpXKoPNUdLC/qPM5olCrTfzyCDvo7vvBBV4Y/hU3Du\n\
            yyYFZtg/8GshGq7EPKKbVMzQD4gVokZe8LRlFcx+QfMSTwnv/3OTCatYspoUWaAL\n\
            zlA46TjJZ49y6w5O5f2q5m2fhXP8l/xCtJWfS/i2HXhDPoawM11ukZHE2L9IezkF\n\
            wQjP1qwksM633LfPUfhNDtaHuV6uscUzwG8NlwI9kqcIJYN7Wbpst9TlawqHwgOG\n\
            KujzFbpZJejt76Z5NpoiAnZhUfFqll+fgeznbMBwtVhp5NuXhM8FyDCzJCyDEqNC\n\
            MEAwDgYDVR0PAQH/BAQDAgGGMA8GA1UdEwEB/wQFMAMBAf8wHQYDVR0OBBYEFDKa\n\
            B7H6u0j1KjCfEaGJj4SOIyL/MAsGCWCGSAFlAwQDEQOCCXUAZ6iVH8MI4S9oZ2Ef\n\
            3CVL9Ly1FPf18v3rcvqOGgMAYWd7hM0nVZfYMVQZWWaxQWcMsOiBE0YNl4oaejiV\n\
            wRykGZV3XAnWTd60e8h8TovxyTJ/xK/Vw3hlU+F9YpsPJxQnZUgUMrXnzNC6YeUc\n\
            rT3Y+Vk4wjXr7O6vixauM2bzAMU1jse+nrI6HqGj2lhoZwTwSD+Wim5LH4lnCgE0\n\
            s2oY1scn3JsCexJ5R5OkjHq2bt9XrBgRORTADQoRtlplL0d3Eze/dDZm/Klby9OR\n\
            Ia4HUL7FWtWoy86Y5TiuUjlH1pKZdjMPyj/JXAHRQDtJ5cuoGBL0NlDdATEJNCee\n\
            zQfMqzTCyjCn091QkuFjDhQjzJ+sQ6G02w49lw8Kpm1ASuh7BLTPcuz7Z+rLpNjN\n\
            jmW67rR6+hHMK474mSKIZnuO3vVKnidntjLhSYc1soxvYPCLWWnl4m3XyjlrnlzD\n\
            4Soec2I2AjKNZKCO9KKa81cRzIcNJjc7sbnrLv/hKXNUTESn4s3yAyRPU7N6bVIy\n\
            N9ifBvb1U07WMRPI8A7/f9zVCaLYx87ym9P7GGpMjDYrPUQpOaKQdu4ycWuPrlEA\n\
            2BoHIVzbHHm9373BT1LjcxjR5SbbhNFg+42hwG284VlVzcLW/XiipaWN8jnONmxt\n\
            kLMui9R/wf0TCehilMDDtRznfm37b2ci5o9MP/LrTDRpMVBudDuwIZmLgPQ/bj08\n\
            n+VHd8D2WADpR/kEMpDhSwG2P44mwwE4CUKGbHS0qQLOSRwMlQVEzwxpOOrLMusw\n\
            JmzoLE0KNsUR6o/3xAlUmjqCZMqYPYxtXgNfJEJDp3V1iqyZK1iES3EQ0/h8m7oZ\n\
            3YqNKrEpTgVV7EmVpUjcVszjWgXcSKynVVsWQd3j0Zf83zXRLwmq8+anJ3XNGCSa\n\
            IecO2sZxDbaiHhwFYRkt0BGRM2QM//IPMYeXhRa/1svmbOEHGxJG9LqTffkBs+01\n\
            Bp7r3/9lRZ+5t3eukpinpJrCT0AgeV3l3ujbzyCiQbboFDaPS4+kKvi+iS2eHjiu\n\
            S/WkfP1Go5jksxhkceJFNPsTmGCyXGPy2/haU9hkiMg9/wmuIKm/gxRfIBh/DoIr\n\
            1HWZjTuWcBGWTu2NuXeAVO/MbMtpB0u6mWYktHQcVxA2LenU+N5LEPbbHp+AmPQC\n\
            RZPqBziTyx/nuVnFD+/EAbPKzeqMKhcTW6nfkKt/Md4zmi1vhWxx7c+wDlo9cyAf\n\
            vsS0p5uXKK1wzaC4mBIVdPYNlZtAjBCK8asKpH3/NyYJ8xhsBjxXLLiQifKiGOpA\n\
            LLBy/LyJWmo4R4zkAtUILD4FcsIyLMIJlsqWjaNdey7bwGI75hZQkBIF8QJxFVtT\n\
            n4HQBtuNe2ek7e72d+bayceJvlUAFXTu6oeX9/UuS7AhuY4giNzI1pNOgNwWXRxx\n\
            REmwvPrzJatZZ7cwfsKTezSSQlv2O4q70+2X2h0VtUg/pkz3GknE07S3ggDR9Qkg\n\
            bywQS/42luPIADbbAKXhHaBaX/TaD/uZVn+BOZ5sqWmxEbbHtvzlSea02J1Fk4Hq\n\
            kWbpuzByCJ25SuDRr+Xyn84ZDnetumQ0lBkc2ro+rZKXw8YGMyt0aX8ZwJxL4qNB\n\
            /WFFEproVsOru8G7iwXgt4QP8WRBSp2kTlQUbNTF3gxOTsslkUErTnvcRQ0GpK06\n\
            DRQG8wbjgewpHyw7O8Sfi34EjAzic0gwtIp501/MWmKpRUgAow9LPreiaLq2TBIQ\n\
            DXEhUb9fEhY77QKeir8cpue3sShqcz9TLa5REJGqsP/8/URk7lZjiI+YWbRLp2U2\n\
            D//0NPEq8fxrzNtacZRxSdx2id/yTWumtj5swjFA4yk0tunadltDMgEYuKgR+Jw9\n\
            G3/yFTDnepHK41V6x8eE/4JjUAvIJWADDWxudO7oF/wsY0AnUuWe9DkW09g8IWhk\n\
            NukDTdpsl08hCLF06qH3MSHJrdUAzs2GGLMCvtrXK2L3k70PcLqMXhbPSr7d1RGW\n\
            gW0BlRfR4l+2LJ952SMv3xzuxgT43aX3FFVBxXk7nFrhWJWIpJpuYXRhTqASkzoZ\n\
            KzsIRyW0ZbsaIsy0tgzzyhQvdoOoJn+2sKjcCzpfY6tgRD9sfucOm1sGet/cM5YP\n\
            iJYei2qKMeYcvACWiI8GNGY37OzhlikbleO4xXnfJwEOYx66NjTHZqkz1/TiCBGU\n\
            a7h+l/fnut6VfkxS1yZ2r5Gsdx7DUfNkEeKyzIMnYRA3zw3047lHqH714rV5VbE3\n\
            yYEQWvdtYlHMFM2z9DDta59RRATOemm7AA1fYsfodrV/QPJi5qPmvpHtCvfItbdL\n\
            Fg88Zh1zV5nV+0doUTXFVR9poJRE9fASlfU5qCJ9Jx5ISfvIkGz1fmfqXhUN9fE7\n\
            C0Evl7IYQLguTXFznRvsXvnliwR9Ut/g85JtXUiku4F2ThCBMHBDbov6p128kP+2\n\
            7LBgShM4IG80clxon8sWh6y0RLUz1MTamEYZKCXAPZzJoWhbzdNns/QTsjNP8wlu\n\
            vBRtdkb6w4Vrm6GO2BXY6pQUBPcoDuymAhfAF9TxRn860OQeMcT/NRsU9Z/8nRnz\n\
            3KbAuMTYsQ6qbjuLTDwfF9B4b4YUDQR22z8wlzCNLzgwFlGSI12xhf3ejRlwjGZJ\n\
            J/11Up4pEegRS/c+Li2OUvQr9Jxi8XGIdEJZY1T8oVpzDJf3C29gpARWSDAXrFn0\n\
            lgZHnqFyebeC1uDW8r/wGtYmI2EC53+FlOF5AFcH+3LzObZzerqwror4UMOA+B5c\n\
            QMU5vDv1LFcWLzvJHMXJfCHL5nVSukXCMawr+DbeKjrkseG0UX0gpUbQy0vHIH1K\n\
            2geD2xyl3TJ8jCaKOxb/Hu+KfkvtOCsh07TA+cnTV1WHR77svUcMErzHXWOFm8+U\n\
            omIXALO1EiDbpu38gERRLkC84eMhRBQjKcdmlcBFsmilt3cfIofypuhMRiIFjIke\n\
            00y2GEdQVsZGA/LX1HILqD4dEFDDQI2LPvCG5qe28HTfWspzsqK94IRESzm+Vmdp\n\
            IjNzkTyrPI06yMvxaHGajwUtLWCReJOG/uXhswbX7EviVYyqCR4vzDLDVXAulxo/\n\
            OsHaQhMX8xYOLXontx7SNCBlu/EEBww5QklKUldgd5igr7bDxsvZ6vHy/wcNIzY3\n\
            RUdidnuDkpSm1hIoLz4/SW2Tm6C2u9La5evu7xAfIy1ul8LE3/P0AAAAAAAAAAAA\n\
            AAAAABcmOEM=\n\
            -----END CERTIFICATE-----\n";
        let der = CertificateDer::from_pem_slice(pem).unwrap();
        let cert = Cert::from_der(Input::from(&der)).unwrap();
        verify_signed_data(
            SUPPORTED_ALGORITHMS_IN_TESTS,
            cert.spki,
            &cert.signed_data,
            &mut Budget::default(),
        )
        .unwrap();
    }

    /// From <https://www.ietf.org/archive/id/draft-ietf-lamps-dilithium-certificates-11.html#name-example-certificates>.
    #[test]
    fn self_signed_ml_dsa_65() {
        let pem = /* bytes of ../tests/tls_server_certs/ml-dsa-65-certificate.pem */ b"-----BEGIN CERTIFICATE-----\n\
            MIIVjTCCCIqgAwIBAgIUFZ/+byL9XMQsUk32/V4o0N44804wCwYJYIZIAWUDBAMS\n\
            MCIxDTALBgNVBAoTBElFVEYxETAPBgNVBAMTCExBTVBTIFdHMB4XDTIwMDIwMzA0\n\
            MzIxMFoXDTQwMDEyOTA0MzIxMFowIjENMAsGA1UEChMESUVURjERMA8GA1UEAxMI\n\
            TEFNUFMgV0cwggeyMAsGCWCGSAFlAwQDEgOCB6EASGg9kZeOMes93biwRzSC0riK\n\
            X2JZSf2PWKVh5pa9TCfQWzjbsu3wHmZO/YG+HqiTaIzmiqLVHFlY+LvG606J7mfS\n\
            wDIJVNVyEsrHIp/x1urwOSi9UVEfjYjYR3NsfeJzDVl45UEHExYJeIZ3Eb9VOaC/\n\
            xMNQwr5XK68O4uL7Fsz+oIAo2ZrEmuu3WTfdzhEc2rYv/zzqi6IjPR5W+8XFoecm\n\
            3mP63SrwFrEZF3+j2XGi2Sdxc/zlW2d0WvC3wh1Zfb65Pmoy80HEmlqL6eglCI0f\n\
            KqRRVdbIrhU2fk6wA7j994UQcZSXOfn/8JAj6vRRBNKoSkWQbu1GcaRNwo0nmHu1\n\
            XfaenoVh9hqApyaZUDhl/tm37nKo4XoZxAgUT0spr+9wMcOm2FcWELQsn0ISRaiP\n\
            GX4WgSsDEVm2W5aH5bPpNMUiWumKebpz0rOZ1zUQ7/rRnlO4RQ8LqPzhAS/ZjSYK\n\
            dKqqE/riSaAGscNPW6C4gvJjeCIvs28ig8JD8P/rXxu0FKCnDVXj1ApWtsvIiuHw\n\
            O3sogtmN7qKOFFyd7f2OrxzvLtlKiwUPiWT0bR6g0MKkPg3aYYKtv09u0XW2dCJX\n\
            hZvyLzpBfs8fnYkxe15TnVh68WueExPgRRT/pkuos/8rgyH4gRyz+wIsj2ROcKS4\n\
            Ci+/7mBKu3N5CR6o5sXHTfwCg2ZrQMB5OHACggShNr9dqVaOt5jTSQOL2wwR4DRF\n\
            54R8tQacdc8orGAcd5nZWCEN28siblGv758d5HsHOHPW0/l0Vr7eCFCC50opiyzU\n\
            j0swkxVfNmyPpgHGr4WN+jLAhJGyopiH+QM1lJpdbtqmeYgqOpXWv22XCiIfS509\n\
            jL84SvgarJXisylOBHiayDcnpdwEVZ+Wr0HYoFNRb+7uvFJ0brarKBngkQhxDYNf\n\
            AR+mMGWHKtM01c3/srIxBQfpL8mTrjF9qX9PMJza8PZ+2Z2QIVV2CDhJ+VOyRtf+\n\
            2z/bZ2eYUKWtQE5kFH+3z09q7d0Fr7S4NJaNH+iAFJYNzl2UIjZSbhKkeNaeX75p\n\
            cDELMIwGhFAYz8eyq0MKE6axrHuwLMy7PZEawvEQaGE/vgKb/c4Cz1zTiVDtcsg5\n\
            RO37x1YVr4f4ZMBR88VUVsVBKGOkDAbR2rVivf8FcbjTw5F7vTAIgLul6Zgjm5X6\n\
            kbfWQW1POYs6280wmD7TWStNnvfUI2/QD1DZiqU6I1rEFycg932WFyZymAz+j/el\n\
            pwJ4PtwroxsiWQFaES/H9GipwvlGQDkALTDvZ4tMt5i8EWIWv3qafBi6A7e1j9B1\n\
            FdMRUEnTYUvnoH50QwB1DfHSxYdTOJBZ6vw9eFzN0xwHZIvtwDpcO4rUbQZNWcE9\n\
            VzdHKfxOKVNi4qUZEgRTBCi8FSKvoo/1/hZV4wTKW8jCetDgxqOd1N8olWwUs4zJ\n\
            NoLO/kArvV6C0pxGTkTrXTe0j8Vo3+DMbo4WuuoF5RNVkPGSlOc+g2ewIW27gVAw\n\
            ud5VkT8IA5xCNRxZ5VFd1a+OCJoV5iXo9t7mOThsRkl9eiYyiHdN5YGn3pYptBtE\n\
            JBQfl4+4MxII797DxuDeObxXBj89zWxHA3PAiJHqKcvHzG1kg7iIkIOs6GqntRsc\n\
            LP5uKtGNl842+8VupC+ul+anrBFIZEeMNm3x67HnsRqQmFBP1Zdb3x9J3HAAK2PB\n\
            c5qdJj+61Ac/ap9sK4r0tMMyoQOgz/pd7rLQYso8IV/TYAJr58UWT0pEJO90lIgE\n\
            1m9GSHcyyCAseVR4ZHtOpx1ifAhgJMyjVKQfCHezjxmzd0rSCVyNpTsGniHHauLS\n\
            AH4WcZ7UAIDTNPfaUun1pZkEOcrwg6lbgz8CrRCgjBptDyYMAHKFvUovR3A6Wu9G\n\
            UofSU7GKwiUUMWIQ/1ZoFLEPh6KT1vGZ08OVmZDQwSaLT1DV+fzvu/I3vQwouAGC\n\
            1mWXQfFPEL+7IbuhKrYgqiOW9WwGhrTqkBeZAiQhay/orXbEqRSO75qGo2Naaqd7\n\
            wdz7b7pZp339qbdTDcDKhkjI2XNzjgG6uPCLSQXoSqRkG9YCQQzZdSAmXy8jHys1\n\
            4V6y+gTSvZTVp3q68eDhYQEKmQCH9bRuqYiyvAUS/aD6kj2t1sRcUwHQlINnMmW1\n\
            qy4Q9LpSD2u61WSlw9Xie9sID30g4TKWoxgZVMOcZJyUPr4X31wfeq4Kj+EmxHdY\n\
            Wl1NZIoNAItq9ejNMb5pqSltTz/SXthvIh5Lk/ZfWSmWdTNiS5I1dQwwcHVQtYU2\n\
            0QmnExxaW75KVxVWfBJTSux2YHYe67n64okcd0WJuA5WatVX3e9zZxlrcifqmHDv\n\
            Cd3+x51rkxmmh5tSBddr96ulrPM6+1nRf8VOaDg9a+Wgjptm2lPc3gCLspS4WCvR\n\
            Ms3MSZWf28IeUnIYgMitA1LHnwOkO72ExM39xsUpAF4efNmjSacWijVWm6XeqBiW\n\
            jVqRRmvW5k4gv2JBcZivxOgcKN137UAoIyOYtS+96GvIT0dbkBZxDOKqvBGga026\n\
            yQHsFs82XKPy1TgTlIppOg+T55xGyl1abco9KMpQrRi9E/ylUFndmxhfefnEcZak\n\
            6BshBLxGCgUeAvLoRE+jQjBAMA4GA1UdDwEB/wQEAwIBhjAPBgNVHRMBAf8EBTAD\n\
            AQH/MB0GA1UdDgQWBBQbBWPjzTNGFJyMnrzyOwpOWpAO6jALBglghkgBZQMEAxID\n\
            ggzuABGBaGipDGaTS9ux0ZxTpqXcMFNf9tzIZpskKErpMQ6aV8eRhwK1+knGM75H\n\
            XVSS2dfuo5FCaBmpJpq1lPQ0lCtN/LulqD3M01O+evbv3WYJch6O5zkUALRH5Xg9\n\
            NKps3fGNrf+wyuCjyJn+D/Y75gWpM25S7jXrsu4vu2TNqlzkyzYehJx6zu3B70QJ\n\
            0vfBCLthjdBepjQ33aA5bAgJoIMDd3UUJwtDdeYP+WOf6qRq3CaYEigq/hfBb5sY\n\
            m6MS6lY8ICDjHve05b2iguECEkeZGXfxSF0w/tIgyhPoRx6PvIuyuVI14a43ttSP\n\
            zATqALqoA6nUifcgr+RpWMeNQBMTJlc6EnMXxB+H0wq/ZfVmx7ixgTgOm8kIzcHv\n\
            rO6yQkbyrD4hOXsYN7eabJvuZIpFTPyxfG8kwBUl/8Vrp5hl8z9F1fJU3J8bOUha\n\
            XmTrHU+gM8oNVrnUHYufcLpJkhiufVWvuXtHsmyvZm9N6nkOCDCkJwUop91d0Pde\n\
            2dBHOKcb2L1lWfKy4N43nt9ntldr4s0LieIb1XDFM+eJmMpv6/mb1no7W9koXf+j\n\
            zIrbeY9nMGvQW+opV2XA8HEYyJ2iaFrAn9bcyO/CFCsyPRchJ7sO6FfSFISEw6ak\n\
            D3hTCMqSaPYk4THepKBi73/PdKcyVXEZLXFTT1wPv+PacRE4rgPlfpWe+6lOtsZW\n\
            8AG+FqzLE1Ag87Hj5W1xmTPC0R/47lnsQ+HVWEfMGtt1kCuWqfA9OkQNyK5ogLkK\n\
            f1KBYF6Ie5Ay2vw6cKZOlHSmAynwskgqzuPOGAqEUdbomnSbulLH/Xut8YfR0gNH\n\
            5q2vzA6lr7Hw6NpCMiH3SJ3+9ST1wDS1KS9HN6gPh8q2Vps67Ezg8BnEsJ2w2Qt1\n\
            WfFSXlNtwGZSLLZVcZbk6IRsvg5E19egM7Uozmc621rdZEOU56n24XyWDP3oVJrC\n\
            y9/m7mMPesIo5+Sa0oZyG9QYf8mjqckUbS8+z1xFX4s+aJB3bk+ACbJBS2EnJUjM\n\
            Pi2vvQ60nU+euOLxRBBizMkShiWUoAsM/1Gk7OM2WU0mdNPsrWVNih4F0LLsxhBl\n\
            DBa/7+Kk9X9XqvMaTP+RJU2Z6r0Xhz/0QODSH1aefm2AYCgmv/fUIj8SQsMFxnrb\n\
            ocarCVc0BbJLMPrQm71SPsVzZCqHwME+aLDMlTE6Mqj4uR8feilTgK8mclcUgLQL\n\
            CsjAM/xT2B3RGVUSx4W21q0FYPy4L9NCyKMfFOg8+3ChmCg5u6XYKncSHltyoEE8\n\
            XVDgEKgxONy5huCYPpDo087Ke1AGg6Br6WTmDGwnXOIzyQNMEJlaOZaCCKUqitfu\n\
            d+DvAD3+bzk6WTwsj7OMUEeqo5NBUxMR/eWTJRBmVT97f+6SnGld+UBliVi6V/Sx\n\
            OeTWQMO9ljKd9lMar8uT/WyyvByUCevHzEAe5YiLMezPS8hw7lu4XRhe+3uD5JsX\n\
            854zVKOrraOh1t0sZHlxdNO+656htKo4dO5ObGbqp1tWmvWw5VEcX233yqSnN0vj\n\
            +/0l9lUfS7YOYrCQHtbds+gLlL8ZhpBhdcZd/HLwfuShBdvjwRRmNglG5lKF9G1x\n\
            qAxLr9ZIuooPKDG9IWD3RRDSuXcBCJcPh1FQ4JVZDgxc2vnraC9ikS7iBdnrcFbM\n\
            ASjTvoHNuo5j42aqca8dStxXW4WX9gNd1Ld+ItLA2GaBi1EK+mf+f+37xC46xZ/B\n\
            g/kWxT9HYHF5SwxZ7zszZZLSKykJd0ziUIdeYMgZ4Yo6v08SU51/2ZSzAxQW4TZ6\n\
            j88YJBsuX8ariqiCKOTF+lHavSK7RjsaN+McvJ0KR6RZw9iBeO9najevlYT1HxZP\n\
            KfvVQVWfyhmevOoyo3ZhQP07zORuoXqXOidypQWpY2RS+g7WU+HaFyeFzZAbYFEL\n\
            M5Eibh16apEtPOXglDKWTiLNdU6ws0T5ymHNgrAZLtq308RhQkTCFR7/yYnlbcMh\n\
            9MApe0Z8/aNFEU3jbmTFBRZGYX7tfqJMHgYAaVW6I2u27Ix/bcsLDN+K1hwK1QmH\n\
            IzpxaAAeSh6fOq7DDcm1ahEuxMZX/mV7SA8a8LQvYMk0KTeuexHw6B+hSipLUReK\n\
            bMIYSwYS2qMJLkI+TFP7nY4KvPGaKiIIbFDHMTRKH9jS2B+rUiVaDqCMZW7rZ8De\n\
            EGjGYTb0dnrT0ItmVRypQyi36PyUybAr39Ry7XDdQOJwdXOhq/qrL8IMQOhXgGAV\n\
            WD3VGVcJAaQHHgEM8nVENxtuDl62S71zn03EKo82x3F7MGnYfDaHFShb1UCRxIC2\n\
            SPrAAn8iH31smTl3CD+5HdEBv3xzeY+d/TKL2z1395SOMQNNEwWnJ2tyYwkueRdc\n\
            4O1EomIp9vm2gjZiV6nAnqaac87vdzOjGx2u0hLWfR+77tfL2P9q9BAd28yCTAie\n\
            i+OcgjBG0ooisI9qxAXRFMkgNJtEsoe0Fk37az3MBPOo9jWiPlKfGKn/n8/YcAHk\n\
            f5z30IiwK/BenYLJPFfWCdXW3OxXOECmPzKmt++iOHjpAeNiGJU8OBvjhHn8oGBx\n\
            ONb+XmvgNuzOkS6XtcPjt5bzbQBFFXnxiqbW5F9qPfgg28I397cQDI4ysGw460+e\n\
            hf7lSqfCFUhKENkkpPcUF2eSByni3VLLmdw5WscUk3Ey4kmiouvLk5opVdfJruyR\n\
            lbuZMTqThXRZMqdxicwEonZZaGzWBFm4MFFRm3oXJ9Nap+1QgIM6uqHVSBwR27rP\n\
            7ph5iP93E9L4lr78xUXPlbEq8sB2u/5luvS+jIu01Rjk1U+hIBLML6uOmNTHX8RU\n\
            AjyQas+bOQ3rhvik2bPaybLzWEhYuDpBaiOyn7aWtZHd5hRmZrobo3WcVBnnWv+p\n\
            bjn3bKluMhEtnXI4OtOP5TVAGUKP0k2eab5PRhHRvdzg7Zn4DZctA37w+pxwr/TC\n\
            hXAa2eyUnxhrxv8Hu9FrF8omCRyyW8s4Hmc+WVg16VXQl1bE0WKK1CtRUKQaiNCB\n\
            Ha6UYRczREGIFYwkY1RMAoQwwSuqeJG3yaPT7ezYSDqEZBAVr6j3RzgNsf0MMk/q\n\
            VDPOA6g/D99DIB6D9ghUFSgai/1Rvo5eaVs7B9X7c0+qK8H0zusYGDFd5fr9b+7W\n\
            9j0Zo54bGu4uAW+7vh7pq8jqOG+L3bMkth8b/7ZsLfkkYCtlqP2VfOL8qwWGzOFL\n\
            X6k9anNFgd5Ip52e5KvReNCHSKuHp7zrzk/WyVzU81ZLJYHCv4P3RHxStQHMdaqn\n\
            qxtPEXgX9ORWF2aw8mf9XbXarHrkHOkyhwi+tF7dLxVDPMREJKm1y/jqfSaJP1aP\n\
            0es4QSdF5CEBha7oixy00ejqGx5z3HoG6maIAOGUTb/aTQpPR8OmCzccP6rqERwS\n\
            6Sl+TznKi6nbbrjRcyDO/9TnM8G1Aj3T0fiU9h2hXJQnD3vuRwI5H8TkRDK4804C\n\
            MmzKH/pnAWl9UmOl/066Pz4g0XEX/jg8wPKHvnMyd6QbSud5Y1swOqcnperhhkVN\n\
            +mJqTkSujjFr7EMdkUsG1SK0BeTVS9lSb6iu7bLa2rOha9l/zPI1Fp7WiHqANnOW\n\
            xgcl3QJHVkvxqijDIrShYlS2bcn8xYL6e1PNxfJCqxEfDJHmkQwYDiqRZpkuMJ2Z\n\
            5+uYPCtX6+6bpIrmLBQZFxR/YgFLlF5t5rtHadL3DCjOWyvT0tOhvQfaoeOojgSa\n\
            rYrm5GzvClE0SF1PPsn/qsFY0s8fpjpVOwuU+E3qi59V6LVZB4NEYn8x8qTsdyeZ\n\
            +Z+d7LbnsPirvSFU+r/ZUCTP8Rzd2ejH8akGoUepeXgqUXHdqi86jvgoTds8vHUg\n\
            7E3OGjBH4my94VaNx6O8HIEhtY6zq2X18IkRvwUhO9dLIUZqYNAgC5n/8NQrxRqi\n\
            iY0RxJ9UObtef5YlNsNNoXmL4tXvJ9esMNTMFR5bHLlFW5dpfHd2TCzAZKxRPeGr\n\
            uKQ14KFmXfvcmw18tV7YXNTitPtBb+5osiJIX8GBG91eipxNytxK/qoVqvvfjytS\n\
            f4Bi0XC/I1E4xQ46UwTvGQKLTtRHyeg3vG+gX5raRK2Ny6IXDJj0scYE79q83TAc\n\
            uWXH6mJ0D04Edb/ut+2n5xL5VDde/rXlzntbCYTwxa4BbJmYjwQCiKVzDeknXdMj\n\
            xsV0Euw3Okm3CIQp7biPo7108y5keJll6HEpx7sWT37mNOoj4AFdm79wzEJQhl6p\n\
            KOo4Bpfj1etTFQAcU6E3weyVD9ROi7WtSBH4EFhFOfgfga1CHD8DHbwDdsa+dhIj\n\
            9mORCp7dEUPjt5Qi5mimlqQwYFfCHI+ap6VYsrhpzWr3gPi8EENRsbTUEWWezM/n\n\
            +BH4UnmFmQY7SGZyeHuDvFNzdNIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAYNDxMc\n\
            IA==\n\
            -----END CERTIFICATE-----\n";
        let der = CertificateDer::from_pem_slice(pem).unwrap();
        let cert = Cert::from_der(Input::from(&der)).unwrap();
        verify_signed_data(
            SUPPORTED_ALGORITHMS_IN_TESTS,
            cert.spki,
            &cert.signed_data,
            &mut Budget::default(),
        )
        .unwrap();
    }

    /// From <https://www.ietf.org/archive/id/draft-ietf-lamps-dilithium-certificates-11.html#name-example-certificates>.
    #[test]
    fn self_signed_ml_dsa_87() {
        let pem = /* bytes of ../tests/tls_server_certs/ml-dsa-87-certificate.pem */ b"---\n\
            -----BEGIN CERTIFICATE-----\n\
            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\n\
            -----END CERTIFICATE-----\n";
        let der = CertificateDer::from_pem_slice(pem).unwrap();
        let cert = Cert::from_der(Input::from(&der)).unwrap();
        verify_signed_data(
            SUPPORTED_ALGORITHMS_IN_TESTS,
            cert.spki,
            &cert.signed_data,
            &mut Budget::default(),
        )
        .unwrap();
    }
}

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

use alloc::str::Lines;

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
