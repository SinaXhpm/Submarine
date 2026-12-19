# ironrdp-mstsgu, vendored

A copy of [IronRDP](https://github.com/Devolutions/IronRDP)'s `crates/ironrdp-mstsgu` at commit
`62246b364a0282bab85087f658a81fe4207b6b31`, the one Submarine pins for its built-in RDP client: the client of
Microsoft's RD Gateway (MS-TSGU). MIT OR Apache-2.0, like the rest of IronRDP (`LICENSE-MIT`, `LICENSE-APACHE`).
Its tests are left out.

## The changes

1. `src/lib.rs`, `GwClient::connect_with_port_certificate_validation_and_consent`: a new entry point that checks
   the gateway's certificate (strict, with a callback for one the system doesn't trust) and asks about the
   gateway's consent message, both. Upstream offers one or the other; the one with the consent callback
   accepts any certificate, so the gateway login could go to whoever answered.
2. `src/http_auth.rs`, `NoKdc`: HTTP Negotiate gets a network client that refuses, so Kerberos falls back to
   NTLM, as Submarine's RDP login does (`rdp_client::NoNetwork`). Upstream used sspi's `network_client`
   feature, which brings sspi's own reqwest and rustls on aws-lc-rs and installs that as the process's crypto
   provider; the rest of the app uses ring.
3. `Cargo.toml`: a `rustls-ring` feature (ironrdp-tls on ring), sspi without `network_client`, the workspace
   values written out.
4. `src/packet_io.rs`, `build_rdg_request`: a `User-Agent: MS-RDGateway/1.0` header, as Windows' Remote Desktop
   Connection and FreeRDP send; a gateway (or a proxy in front of it) may drop requests without it (#475: a
   gateway reset the connection at the first request).
5. `src/packet_io.rs`, `open_gateway_transport`: the whole attempt is made again on fresh connections without
   the WebSocket upgrade headers when the gateway leaves a request of the first attempt unanswered, so the
   dual HTTP channels older clients use are tried too (#475). Upstream only falls back when the gateway
   *answers* the upgrade request with 200, but the headers ride on every `RDG_OUT_DATA` request of the login,
   and a gateway that ends the connection instead of answering one looks like a reset in the middle of the
   login. `RdgRequestContext` therefore carries an `answered` flag, cleared before each request and set when
   its answer arrives; only an attempt that ends with that flag down is tried again. An answer of any kind (an
   HTTP status, a gateway code, a declined consent notice) is taken as the outcome, so a login the gateway
   turns down is never offered to it twice.