# rustls-webpki, ported to the Rust dialect

rustls-webpki 0.103.17, with rustls-pki-types 1.16.0 (`../rustls-pki-types`) and untrusted 0.9.0 (`../untrusted`), taken from crates.io on 20 December 2026 and compiled as Rattle's Rust dialect, with the features `alloc` and `std` and without `ring` or `aws-lc-rs`.
The unit tests come from the repository's tag `v/0.103.17`, whose `src/` matches the crate's but for `test_utils.rs`, which is left out.
Each crate keeps its licence file: ISC for webpki and untrusted, MIT or Apache-2.0 for pki-types.
`notes/decisions/tls.md` ("rustls-webpki in place of kera-x509") says why it is here and what it replaced.

## What was changed

Every change but the written-out bytes is marked in place by a comment that starts with `Keratine:` and quotes the upstream line, so `grep -rn Keratine: third_party/` lists them.

- **`include_bytes!`, written out.**
  Rattle has no `include_bytes!`, so `../write-out-bytes.py` replaced each one with a byte string, marked `/* bytes of PATH */`: pki-types' 19 algorithm identifiers in `src/alg_id.rs`, webpki's 8 distrusted SPKIs in `src/verify_cert.rs`, and the files that webpki's unit tests read.
- **pki-types, `server_name.rs`:** `Self::Borrowed(s) => *s` in `DnsNameInner`'s `Hash`, where the dialect doesn't coerce `&&str`.
- **pki-types, `server_name.rs`:** `From<[u16; 8]> for Ipv6Addr` copies the bytes in a loop in place of `mem::transmute`, which the prover would need a proof by hand for.
- **pki-types, `pem.rs`:** `read_until_newline` and `from_buf_inner` are generic over a sized reader, and `from_buf` passes its `&mut dyn BufRead` as one.
  The dialect refuses a `dyn` for `R: ?Sized`, and the prover can't yet follow a coercion to a `dyn` that borrows from a value whose type may not be `'static`, which `ReadIter::next` made.
- **pki-types, `pem.rs`:** `PemObjectFilter` has no `PemObject` supertrait, since the dialect's trait solver went round between it and the blanket impl that already makes every filter a `PemObject`.
- **pki-types, `base64.rs`:** the test that runs under Valgrind through crabgrind is off.
- **webpki:** the tests that make certificates with rcgen, which builds on ring or aws-lc-rs, are off (`test_utils`, and the `tests` modules of `end_entity.rs` and `trust_anchor.rs`); one test of `ip_address.rs` concatenates two boxed slices by hand.
- **webpki, `verify_cert.rs`:** `OidDecoder::next` takes 7 bits of an arc from each byte, where 0.103 takes 8, and saturates a longer arc than a `usize` holds, as upstream's main has it since rustls/webpki#401 and rustls/webpki#478, which the 0.103 line doesn't have.
  The cases of upstream's `roundtrip`, which sits in the `tests` module that needs ring or aws-lc-rs, run in the module `keratine_oid_tests` that follows it, with arcs too long for a `usize`.
  Both go when a version that has the fix is taken.
- **webpki, `src/keratine_alg_tests.rs`:** a file of Keratine's, which runs `alg_tests.rs`, the signature tests that webpki runs against ring and aws-lc-rs, against `//kera-webpki-algs`.

`ring_algs.rs`, `aws_lc_rs_algs.rs` and `test_utils.rs` are not here: nothing compiled needs them.

One unsafe call is left as upstream wrote it, `str::from_utf8_unchecked` in pki-types' `strip_trailing_dot`, a `const fn` for which the dialect has no checked substitute.
`../rustls-pki-types/proofs/Lib.antt` proves its `requires`: a UTF-8 text without its last byte, a full stop, is still UTF-8.

## Proved and tested

`bazel build //third_party/...` proves the three crates and their tests memory safe.
`bazel test //third_party/...` runs webpki's unit tests, with Chromium's signature vectors through `kera_webpki_algs`, and pki-types' own; `//kera-webpki-algs/chains` runs kera-x509's test chains through webpki.

## Taking a new version

1. Download the crates from crates.io, and the webpki repository at the version's tag for its tests' files.
2. Copy `src/` over these folders, leaving out what is listed as left out above.
3. Run `python3 third_party/write-out-bytes.py FILE...` over the files that name `include_bytes!`, from the repository's copy so that the tests' files are found; for `alg_tests.rs`, add `--macro test_file_bytes=../third-party/chromium/data/verify_signed_data/`.
4. Apply the `Keratine:` changes again, build, and see what else the dialect or the prover refuses.
