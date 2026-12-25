# kera-tls

A TLS 1.3 client and server; `notes/decisions/tls.md` ("`kera-tls`", "The server's side (#38)" and "The client as a state machine (#206)") says what each does and why.

## The client against public servers

`bazel run //kera-tls:live_check -- www.google.com 443` fetches a page with the system's CA bundle and prints the suite, the ALPN protocol and the status line; a third argument, such as `TLS_CHACHA20_POLY1305_SHA256`, offers that suite alone.
It prints how long the handshake's parts took too, and `--connections N` makes N connections one after another; `notes/load.md` ("A TLS client's handshake, by part") has the figures of 20 December 2026 against `api.turso.tech`, `www.google.com` and `github.com`.
On 22 December 2026, after unprotected alerts became errors (#103), it passed against `www.google.com`, `github.com`, `example.com` and `www.rfc-editor.org`: the last three ended by close_notify under their keys, and Google without one, as before.
On 25 December 2026, after the client became a state machine (#206), it passed against the same four, and so did `//keratine-client:live_check`.

## The server against curl and OpenSSL

`live_server` serves a page on 127.0.0.1 with a certificate chain and key in PEM, answers a number of connections one after another, and prints what each chose.
A P-256 CA and a certificate for `localhost` and `127.0.0.1` can be made with OpenSSL:

```sh
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out ca.key
openssl req -x509 -new -key ca.key -sha256 -days 3650 -subj "/CN=Keratine Test CA" \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca.pem
openssl ecparam -name prime256v1 -genkey -noout -out leaf.key
openssl req -new -key leaf.key -subj "/CN=localhost" -out leaf.csr
printf "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n" > leaf.ext
openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 3650 -sha256 -extfile leaf.ext -out leaf.pem
cat leaf.pem ca.pem > chain.pem
```

Then, with absolute paths, since `bazel run` runs elsewhere:

```sh
bazel run //kera-tls:live_server -- $PWD/chain.pem $PWD/leaf.key 18443 4 h2,http/1.1
echo Q | openssl s_client -connect 127.0.0.1:18443 -servername localhost -tls1_3 -alpn h2,http/1.1 -CAfile ca.pem
printf 'GET / HTTP/1.1\r\nHost: localhost\r\n\r\n' | openssl s_client -connect 127.0.0.1:18443 -tls1_3 -alpn http/1.1 -CAfile ca.pem -ign_eof
curl --tlsv1.3 --http1.1 --cacert ca.pem https://localhost:18443/
curl --tlsv1.3 --cacert ca.pem --tls13-ciphers TLS_AES_256_GCM_SHA384 https://localhost:18443/
```

The last argument of `live_server` is the server's ALPN list in its order, `http/1.1` by default; a curl that is offered `h2` first speaks HTTP/2, which this page doesn't.

On 20 December 2026, with OpenSSL 3.5.5 and curl 8.18.0:

- `openssl s_client -tls1_3 -alpn h2,http/1.1` against `h2,http/1.1` printed `ALPN protocol: h2`, `Cipher is TLS_AES_128_GCM_SHA256`, `Peer signature type: ecdsa_secp256r1_sha256` and `Verify return code: 0 (ok)`, and the server printed `TLS_AES_128_GCM_SHA256, x25519, ALPN h2, server_name localhost`.
- With `-alpn http/1.1 -groups P-256 -ciphersuites TLS_CHACHA20_POLY1305_SHA256`, it printed `ALPN protocol: http/1.1` and the server `TLS_CHACHA20_POLY1305_SHA256, secp256r1, ALPN http/1.1`.
- Against the default `http/1.1`, `s_client` with a request printed `HTTP/1.1 200 OK` and the page, and `curl --tlsv1.3 --cacert ca.pem` fetched it with each of the three suites, `200` over HTTP/1.1 each time.
- `openssl s_client -tls1_2` got the alert `protocol version` (70), and the server printed `the client does not offer TLS 1.3 (sent protocol_version)`.
