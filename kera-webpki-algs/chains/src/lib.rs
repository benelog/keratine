//! A crate of tests alone: kera-x509's test chains, checked by webpki with `kera_webpki_algs`.
//!
//! They can't be `kera_webpki_algs`'s own tests, since webpki's tests take that crate, and a crate's tests are built
//! with it.

#[cfg(test)]
mod tests;
