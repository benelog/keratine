# keratine-tls

HTTPS for Keratine's server: `kera-tls`'s TLS 1.3 under a listener, as `Listen::tls(address, Tls::from_pem_files(chain, key)?)`, with `h2` and `http/1.1` offered by ALPN.
`notes/decisions/https.md` ("HTTPS: TLS from a crate beside the server (#39)") says why it is a crate of its own and what bounds handshakes.

## `example-todo` against curl

A P-256 CA and a certificate for `localhost` and `127.0.0.1` can be made with OpenSSL:

```sh
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out ca.key
openssl req -x509 -new -key ca.key -sha256 -days 3650 -subj "/CN=Keratine HTTPS Test CA" \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca.pem
openssl ecparam -name prime256v1 -genkey -noout -out leaf.key
openssl req -new -key leaf.key -subj "/CN=localhost" -out leaf.csr
printf "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n" > leaf.ext
openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 3650 -sha256 -extfile leaf.ext -out leaf.pem
cat leaf.pem ca.pem > chain.pem
```

Then, with absolute paths, since `bazel run` runs elsewhere:

```sh
bazel run //example-todo:todo -- --cert $PWD/chain.pem --key $PWD/leaf.key    # HTTP on 8080, HTTPS on 8443
curl --cacert ca.pem https://localhost:8443/api/todos -w ' %{http_version}\n'
curl --http1.1 --cacert ca.pem https://localhost:8443/api/todos -w ' %{http_version}\n'
```

On 20 December 2026, with curl 8.18.0 over OpenSSL 3.5.5 and nghttp2 1.68.0, against `example-todo` with `--port 18080 --https-port 18443`:

- The server printed `Todo: http://localhost:18080` and `Todo: https://localhost:18443`.
- `curl --cacert ca.pem -X POST -H 'Content-Type: application/json' -d '{"title":"over TLS"}'` got `201` over HTTP/2, and `GET /api/todos` gave the list with it, `200` with `%{http_version}` `2`.
- `curl -v --http2` printed `ALPN: curl offers h2,http/1.1`, `SSL connection using TLSv1.3 / TLS_AES_128_GCM_SHA256 / x25519 / id-ecPublicKey`, `ALPN: server accepted h2`, `subjectAltName: "localhost" matches cert's "localhost"` and `HTTP/2 200`.
- `curl --http1.1` got `200` over `1.1`, and `http://localhost:18080/health` the same in cleartext.
- `curl` without `--cacert` stopped at `SSL certificate OpenSSL verify result: self-signed certificate in certificate chain (19)`.
- Eight clients that sent the first 8 bytes of a ClientHello's record and stopped, against 4 workers, didn't hold up `curl https://localhost:18443/health`, which got `200` over HTTP/2 in 8 ms; each of the eight was closed 10.01 seconds after it connected, the default `head_timeout`.

`bazel test //keratine-tls:keratine_tls_test` covers the same on the loopback with a certificate made the same way: `keratine-client` over HTTP/1.1 and HTTP/2, `kera-tls`'s client with and without ALPN, `Tls::http2(false)`, close_notify both ways, a handshake that stalls, cleartext sent to the TLS port and records that don't open, with megabytes behind them, clients that close halfway, and mistakes in the certificate or the key.

## Load

`bazel run //keratine-tls/bench:load -- $PWD/ca.pem 127.0.0.1:8080 localhost:8443 /health 10 50 10` loads a running server over HTTP/1.1 in cleartext and over TLS with kept-alive connections, then over HTTP/2 in cleartext with prior knowledge and over TLS with `h2` chosen by ALPN, 10 streams open on each connection, then over TLS with a handshake for each request; a last argument of 0 streams leaves HTTP/2 out.
A TLS connection on which the server doesn't choose `h2` counts as failed, and so does a request that has no answer after 10 seconds.
The rate is of the requests answered within the seconds asked for, and a line whose last answer came later says how many did, when the last came, and the rate with them (`notes/load.md`, "What the load tools divide by (#202)").
`notes/load.md` ("HTTPS: handshakes and kept-alive requests (#39)" and "HTTPS over HTTP/2 (#95)") has the numbers.
