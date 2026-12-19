//! (Submarine) What ties a login to the TLS connection it is sent on: the
//! `tls-server-end-point` channel binding.
//!
//! A Windows RD Gateway asks for one unless its administrator turned that off
//! (`EnforceChannelBinding`, part of Extended Protection for Authentication):
//! it resets the connection at an NTLM login without it, and says so only in
//! its Security log (#475). Windows' own client always sends one. After
//! <https://github.com/Devolutions/IronRDP/pull/2888>.

use sha2::{Digest as _, Sha256, Sha384, Sha512};

/// The binding of a gateway whose certificate is `der` (as it came over the
/// wire), signed with the algorithm `signed_with` (a dotted object identifier):
/// the binding's name, then the certificate's hash. RFC 5929 section 4.1: the
/// hash the certificate is signed with, SHA-256 in place of MD5 and SHA-1.
///
/// RSASSA-PSS names its hash in its parameters, and the RFC doesn't say whether
/// that one counts. Windows takes SHA-256 whatever they say, and the two ends
/// have to agree, so this does too.
///
/// None for a signature without a hash of its own (EdDSA), which the RFC leaves
/// undefined: the login goes without a binding then.
pub(crate) fn tls_server_end_point(der: &[u8], signed_with: &str) -> Option<Vec<u8>> {
    let hash = match signed_with {
        // RSA with MD5, SHA-1, PSS and SHA-256; ECDSA with SHA-1 and SHA-256.
        "1.2.840.113549.1.1.4"
        | "1.2.840.113549.1.1.5"
        | "1.2.840.113549.1.1.10"
        | "1.2.840.113549.1.1.11"
        | "1.2.840.10045.4.1"
        | "1.2.840.10045.4.3.2" => Sha256::digest(der).to_vec(),
        // RSA and ECDSA with SHA-384.
        "1.2.840.113549.1.1.12" | "1.2.840.10045.4.3.3" => Sha384::digest(der).to_vec(),
        // RSA and ECDSA with SHA-512.
        "1.2.840.113549.1.1.13" | "1.2.840.10045.4.3.4" => Sha512::digest(der).to_vec(),
        other => {
            log::debug!("No channel binding for a certificate signed with {other}");
            return None;
        }
    };
    Some([b"tls-server-end-point:".as_slice(), &hash].concat())
}

/// `binding` in the form SSPI takes it in, a `SEC_CHANNEL_BINDINGS`: eight
/// little-endian numbers (type, length and offset of an initiator address and
/// of an acceptor address, both empty, then the length and offset of the
/// binding), then the binding.
pub(crate) fn sec_channel_bindings(binding: &[u8]) -> Vec<u8> {
    const FIXED_PART_SIZE: u32 = 8 * 4;
    let length = u32::try_from(binding.len()).expect("a hash and its name are under a hundred bytes");
    let mut out: Vec<u8> = [0, 0, 0, 0, 0, 0, length, FIXED_PART_SIZE]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    out.extend_from_slice(binding);
    out
}
