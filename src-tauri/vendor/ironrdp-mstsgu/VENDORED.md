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
   Connection and FreeRDP send.
5. `src/channel_binding.rs`, with `src/http_auth.rs` and `src/packet_io.rs`: the login carries the
   `tls-server-end-point` channel binding of the TLS connection it is sent on, on both the OUT and the IN
   connection. A Windows RD Gateway asks for it unless its administrator turned that off, and resets the
   connection at a login without it (#475). After https://github.com/Devolutions/IronRDP/pull/2888, with two
   differences: the hash covers the certificate as it came over the wire (the PR hashes the parsed one written
   out again), and an RSASSA-PSS certificate gets a binding too, with SHA-256, which is what Windows takes
   whatever hash the certificate names (asked of Windows 11's own TLS for each kind of certificate).
   The RPC over HTTP part (`src/rpch.rs`), which Submarine doesn't use, sends none. The login inside the
   tunnel (`SSPI_NTLM`, `extended_auth_sspi_ntlm` in `src/lib.rs`) carries it as well, as FreeRDP's does: it is
   the gateway that picks that one, so whoever answers for it could have done without the binding.
6. `src/http_auth.rs`, `from_challenges`: NTLM's own scheme is taken when the gateway offers it, before
   Negotiate. The login is NTLM either way (change 2), and a gateway may offer both and read only NTLM's own
   messages (rdpgw does). Negotiate, where it's the only one, has NTLM alone in its package list: with
   Kerberos in it, sspi asked DNS for the user's domain's KDC first, for nothing.
7. `src/packet_io.rs`, `authenticated_rdg_request`: a 401 in answer to the login itself is a refused login
   (`GwErrorKind::HttpStatus(401)`); it ended in an error of the login library's. And the error of a request
   left unanswered names how far the login was (`STEP_NO_LOGIN_YET`, `STEP_LOGIN_ASKED_FOR`, `STEP_LOGIN` in
   `src/lib.rs`), because only the last one is the gateway's word on the login.
8. `src/lib.rs` and `src/packet_io.rs` (`PacketReader`, `PacketWriter`), the tunnel's task: the two directions
   run by themselves. In upstream's one loop a send that waits stops the reading: against a server that reads
   nothing while it sends (xrdp is one) the session stood still for good after some 80 KB of upload, and a slow
   line up held up the picture. A packet the reader has no room for waits without holding up the sending, as
   upstream's https://github.com/Devolutions/IronRDP/pull/2889 has it.
9. `src/lib.rs`, `GwClient::poll_write`: no more data at once than one packet of the tunnel takes, 8,192 bytes
   (`MAX_DATA_SIZE`). Upstream encodes a packet in a buffer of 8,192 bytes, so a write of more than 8,182 didn't
   fit, which ended the session: the app copies 8,192 at a time, so any longer paste or file did.
10. `src/packet_io.rs`, `PacketIo::read_packet_buf`: the WebSocket's own ping and pong messages are left out.
    They were read as packets of the tunnel, and the first one ended the session.
11. `src/packet_io.rs`, `connect_tcp`: `TCP_NODELAY`, as upstream's https://github.com/Devolutions/IronRDP/pull/2302.
12. `src/lib.rs`: an answer of the gateway's with a wrong length, or of another kind than asked for, is an error
    instead of a panic (`assert!`).
13. `src/packet_io.rs`: a request goes out once the connection is ready for it (`SendRequest::ready`). Sent as soon
    as the answer before it was read, it was refused now and then ("connection was not ready"), and the login
    failed for no reason the user could see.
14. `src/lib.rs`, `GwClient::close_code`: the code the gateway closed the channel with, so the app can say why a
    session ended. Upstream only logs it.
15. `src/packet_io.rs`, `authenticated_rdg_request`: no login with HTTP Basic, which is the password itself.
    Upstream sends it whenever the gateway, or whoever answers for it, offers nothing else, also in the middle of
    an NTLM login. It is an error now (`ONLY_BASIC` in `src/lib.rs`). A proxy's own login (CONNECT) and the RPC
    over HTTP part, neither of which Submarine uses, are as they were.
16. `src/packet_io.rs`, `connect_tcp`: TCP keepalive, as the app's direct connections have it, for a line that
    went silent.
17. `dial_gateway` in `src/lib.rs`: the connection to the gateway by itself, for the app's look at the
    certificate, which goes through `HTTPS_PROXY` as the real connection does. `Error` is public for it.
18. `src/packet_io.rs`, the proxy of the environment: `HTTPS_PROXY` set to nothing names none, `proxy:3128` is an
    HTTP proxy (both ended every connection), and an `https://` proxy needs a certificate this computer trusts,
    since it gets the login in the URL.

Changes 5 and 11 go away when the pinned commit has them.
