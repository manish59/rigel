//! NTLMv2 challenge-response (MS-NLMP), HTTP flavour (`Authorization: NTLM <b64>`).
//!
//! Flow: [`apply`] sends the type 1 (negotiate) message; the server answers
//! `401` with a type 2 (challenge) in `WWW-Authenticate: NTLM <b64>`;
//! [`challenge`] answers with the type 3 (authenticate) message.
//!
//! # Connection reuse
//!
//! NTLM authenticates the *connection*, not the request: the type 1 and
//! type 3 legs must travel over the same keep-alive TCP connection. We rely
//! on reqwest's connection pool reusing the idle connection to the same host
//! between the two sequential sends; nothing here pins it. Behind a proxy or
//! load balancer that spreads requests over connections, the handshake can
//! fail with a second 401.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use md4::{Digest, Md4};
use md5::Md5;
use rigel_model::NtlmAuth;
use rigel_script::Header;

use super::AuthError;
use crate::http::{HttpResponse, PreparedRequest};

const SIGNATURE: &[u8; 8] = b"NTLMSSP\0";

const UNICODE: u32 = 0x1;
const OEM: u32 = 0x2;
const REQUEST_TARGET: u32 = 0x4;
const NTLM: u32 = 0x200;
const DOMAIN_SUPPLIED: u32 = 0x1000;
const WORKSTATION_SUPPLIED: u32 = 0x2000;
const ALWAYS_SIGN: u32 = 0x8000;
const EXTENDED_SESSION_SECURITY: u32 = 0x8_0000;
const TARGET_INFO: u32 = 0x80_0000;
const BITS_128: u32 = 0x2000_0000;
const BITS_56: u32 = 0x8000_0000;

/// Flags we ask for in type 1, and the subset we echo back in type 3.
const OFFERED: u32 = UNICODE
    | OEM
    | REQUEST_TARGET
    | NTLM
    | ALWAYS_SIGN
    | EXTENDED_SESSION_SECURITY
    | TARGET_INFO
    | BITS_128
    | BITS_56;

const AV_EOL: u16 = 0;
const AV_FLAGS: u16 = 6;
const AV_TIMESTAMP: u16 = 7;

fn err(msg: &str) -> AuthError {
    AuthError::Config(format!("NTLM: {msg}"))
}

// ---------------------------------------------------------------------------
// Primitives
// ---------------------------------------------------------------------------

fn utf16le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// OEM encoding: Latin-1 where possible, `?` otherwise.
fn oem(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect()
}

fn hmac_md5(key: &[u8], parts: &[&[u8]]) -> [u8; 16] {
    let mut mac = <Hmac<Md5> as KeyInit>::new_from_slice(key).unwrap_or_else(|_| unreachable!());
    for p in parts {
        mac.update(p);
    }
    mac.finalize().into_bytes().into()
}

/// `NTOWFv2`: `HMAC_MD5(MD4(UTF16LE(password)), UTF16LE(UPPER(user) + domain))`.
fn response_key_nt(user: &str, password: &str, domain: &str) -> [u8; 16] {
    let nt_hash = Md4::digest(utf16le(password));
    let ident = utf16le(&format!("{}{}", user.to_uppercase(), domain));
    hmac_md5(&nt_hash, &[&ident])
}

/// Split `DOMAIN\user` when no explicit domain is configured.
fn identity(cfg: &NtlmAuth) -> (&str, &str) {
    if cfg.domain.is_empty()
        && let Some((d, u)) = cfg.username.split_once('\\')
    {
        return (d, u);
    }
    (&cfg.domain, &cfg.username)
}

fn put_field(buf: &mut Vec<u8>, len: usize, offset: usize) {
    let l = u16::try_from(len).unwrap_or(u16::MAX);
    buf.extend_from_slice(&l.to_le_bytes());
    buf.extend_from_slice(&l.to_le_bytes());
    buf.extend_from_slice(&u32::try_from(offset).unwrap_or(u32::MAX).to_le_bytes());
}

// ---------------------------------------------------------------------------
// Type 1
// ---------------------------------------------------------------------------

fn negotiate_message(cfg: &NtlmAuth) -> Vec<u8> {
    let (domain, _) = identity(cfg);
    let domain = oem(&domain.to_uppercase());
    let ws = oem(&cfg.workstation.to_uppercase());
    let mut flags = OFFERED;
    if !domain.is_empty() {
        flags |= DOMAIN_SUPPLIED;
    }
    if !ws.is_empty() {
        flags |= WORKSTATION_SUPPLIED;
    }
    let mut m = Vec::with_capacity(32 + domain.len() + ws.len());
    m.extend_from_slice(SIGNATURE);
    m.extend_from_slice(&1u32.to_le_bytes());
    m.extend_from_slice(&flags.to_le_bytes());
    put_field(&mut m, domain.len(), 32);
    put_field(&mut m, ws.len(), 32 + domain.len());
    m.extend_from_slice(&domain);
    m.extend_from_slice(&ws);
    m
}

// ---------------------------------------------------------------------------
// Type 2 parsing
// ---------------------------------------------------------------------------

struct Challenge<'a> {
    flags: u32,
    server_challenge: [u8; 8],
    target_info: &'a [u8],
}

fn u16_at(m: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(m.get(i..i + 2)?.try_into().ok()?))
}

fn u32_at(m: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(m.get(i..i + 4)?.try_into().ok()?))
}

fn parse_challenge(m: &[u8]) -> Result<Challenge<'_>, AuthError> {
    if m.len() < 32 || &m[..8] != SIGNATURE || u32_at(m, 8) != Some(2) {
        return Err(err("malformed type 2 (challenge) message"));
    }
    let flags = u32_at(m, 20).ok_or_else(|| err("truncated type 2 message"))?;
    let mut server_challenge = [0u8; 8];
    server_challenge.copy_from_slice(&m[24..32]);
    let mut target_info: &[u8] = &[];
    if flags & TARGET_INFO != 0
        && let (Some(len), Some(off)) = (u16_at(m, 40), u32_at(m, 44))
    {
        let (len, off) = (usize::from(len), off as usize);
        target_info = m
            .get(off..off.checked_add(len).ok_or_else(|| err("bad target info"))?)
            .ok_or_else(|| err("target info out of bounds"))?;
    }
    Ok(Challenge {
        flags,
        server_challenge,
        target_info,
    })
}

/// Walk the AV_PAIR list. Returns `(timestamp, rewritten list)` where the
/// rewritten list has `MsvAvFlags |= 0x2` (MIC present) when a timestamp exists.
fn process_target_info(ti: &[u8]) -> Result<(Option<[u8; 8]>, Vec<u8>), AuthError> {
    let mut out = Vec::with_capacity(ti.len() + 8);
    let mut timestamp = None;
    let mut saw_flags = false;
    let mut i = 0;
    let mut pairs: Vec<(u16, &[u8])> = Vec::new();
    while i + 4 <= ti.len() {
        let id = u16_at(ti, i).unwrap_or(0);
        let len = usize::from(u16_at(ti, i + 2).unwrap_or(0));
        if id == AV_EOL {
            break;
        }
        let v = ti
            .get(i + 4..i + 4 + len)
            .ok_or_else(|| err("malformed target info"))?;
        if id == AV_TIMESTAMP && len == 8 {
            let mut t = [0u8; 8];
            t.copy_from_slice(v);
            timestamp = Some(t);
        }
        saw_flags |= id == AV_FLAGS;
        pairs.push((id, v));
        i += 4 + len;
    }
    for (id, v) in pairs {
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&u16::try_from(v.len()).unwrap_or(0).to_le_bytes());
        if id == AV_FLAGS && timestamp.is_some() && v.len() == 4 {
            let f = u32::from_le_bytes([v[0], v[1], v[2], v[3]]) | 0x2;
            out.extend_from_slice(&f.to_le_bytes());
        } else {
            out.extend_from_slice(v);
        }
    }
    if timestamp.is_some() && !saw_flags {
        out.extend_from_slice(&AV_FLAGS.to_le_bytes());
        out.extend_from_slice(&4u16.to_le_bytes());
        out.extend_from_slice(&0x2u32.to_le_bytes());
    }
    out.extend_from_slice(&[0, 0, 0, 0]); // MsvAvEOL
    Ok((timestamp, out))
}

// ---------------------------------------------------------------------------
// Type 3
// ---------------------------------------------------------------------------

/// Current time as a Windows FILETIME (100 ns ticks since 1601-01-01).
fn filetime_now() -> [u8; 8] {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let ticks = (d.as_secs() + 11_644_473_600) * 10_000_000 + u64::from(d.subsec_nanos() / 100);
    ticks.to_le_bytes()
}

/// Build the authenticate message. `client_challenge` and `now` are
/// injected so tests are deterministic; `now` is used only when the server
/// sent no `MsvAvTimestamp`.
fn authenticate_message(
    cfg: &NtlmAuth,
    type1: &[u8],
    type2: &[u8],
    client_challenge: [u8; 8],
    now: [u8; 8],
) -> Result<Vec<u8>, AuthError> {
    let ch = parse_challenge(type2)?;
    let (domain, user) = identity(cfg);
    let (server_ts, target_info) = process_target_info(ch.target_info)?;
    let with_mic = server_ts.is_some();
    let ts = server_ts.unwrap_or(now);

    let key = response_key_nt(user, &cfg.password, domain);
    let mut blob = Vec::with_capacity(32 + target_info.len());
    blob.extend_from_slice(&[1, 1, 0, 0, 0, 0, 0, 0]);
    blob.extend_from_slice(&ts);
    blob.extend_from_slice(&client_challenge);
    blob.extend_from_slice(&[0; 4]);
    blob.extend_from_slice(&target_info);
    blob.extend_from_slice(&[0; 4]);

    let proof = hmac_md5(&key, &[&ch.server_challenge, &blob]);
    let session_base_key = hmac_md5(&key, &[&proof]);
    let mut nt_response = proof.to_vec();
    nt_response.extend_from_slice(&blob);

    // With a server timestamp the LM response must be all zeros.
    let lm_response = if with_mic {
        vec![0u8; 24]
    } else {
        let mut v = hmac_md5(&key, &[&ch.server_challenge, &client_challenge]).to_vec();
        v.extend_from_slice(&client_challenge);
        v
    };

    let unicode = ch.flags & UNICODE != 0;
    let enc = |s: &str| if unicode { utf16le(s) } else { oem(s) };
    let (d, u, w) = (enc(domain), enc(user), enc(&cfg.workstation));

    let mut flags = ch.flags & OFFERED;
    if unicode {
        flags &= !OEM;
    }

    const HEADER: usize = 88; // fields + flags + version + MIC
    let payload = [&d, &u, &w, &lm_response, &nt_response];
    let mut offs = [0usize; 5];
    let mut at = HEADER;
    for (o, p) in offs.iter_mut().zip(payload) {
        *o = at;
        at += p.len();
    }

    let mut m = Vec::with_capacity(at);
    m.extend_from_slice(SIGNATURE);
    m.extend_from_slice(&3u32.to_le_bytes());
    put_field(&mut m, lm_response.len(), offs[3]);
    put_field(&mut m, nt_response.len(), offs[4]);
    put_field(&mut m, d.len(), offs[0]);
    put_field(&mut m, u.len(), offs[1]);
    put_field(&mut m, w.len(), offs[2]);
    put_field(&mut m, 0, at); // no session key exchange
    m.extend_from_slice(&flags.to_le_bytes());
    m.extend_from_slice(&[0; 8]); // version
    m.extend_from_slice(&[0; 16]); // MIC, filled below
    debug_assert_eq!(m.len(), HEADER);
    for p in payload {
        m.extend_from_slice(p);
    }

    if with_mic {
        let mic = hmac_md5(&session_base_key, &[type1, type2, &m]);
        m[72..88].copy_from_slice(&mic);
    }
    Ok(m)
}

// ---------------------------------------------------------------------------
// HTTP glue
// ---------------------------------------------------------------------------

fn set_authorization(headers: &mut Vec<Header>, msg: &[u8]) {
    headers.retain(|h| !h.key.eq_ignore_ascii_case("authorization"));
    headers.push(Header {
        key: "Authorization".into(),
        value: format!("NTLM {}", STANDARD.encode(msg)),
    });
}

/// The NTLM message in the request's `Authorization` header, if any.
fn sent_message(req: &PreparedRequest) -> Option<Vec<u8>> {
    let h = req
        .headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case("authorization"))?;
    let b64 = h.value.strip_prefix("NTLM ")?;
    STANDARD.decode(b64.trim()).ok()
}

/// Add the NTLM type 1 (negotiate) header.
pub fn apply(cfg: &NtlmAuth, req: &mut PreparedRequest) -> Result<(), AuthError> {
    if cfg.username.is_empty() {
        return Err(err("username is required"));
    }
    set_authorization(&mut req.headers, &negotiate_message(cfg));
    Ok(())
}

/// On a 401 carrying a type 2 challenge, return the request with a type 3 header.
pub fn challenge(
    cfg: &NtlmAuth,
    req: &PreparedRequest,
    resp: &HttpResponse,
) -> Result<Option<PreparedRequest>, AuthError> {
    let type1 = match sent_message(req) {
        // Already answered once: a second 401 means bad credentials.
        Some(m) if u32_at(&m, 8) == Some(3) => return Ok(None),
        Some(m) => m,
        None => negotiate_message(cfg),
    };
    let type2 = resp
        .headers
        .iter()
        .filter(|h| h.key.eq_ignore_ascii_case("www-authenticate"))
        .filter_map(|h| {
            let (scheme, rest) = h.value.trim().split_once(' ')?;
            scheme
                .eq_ignore_ascii_case("ntlm")
                .then(|| STANDARD.decode(rest.trim()).ok())
                .flatten()
        })
        .next();
    let Some(type2) = type2 else {
        return Ok(None);
    };

    let mut cc = [0u8; 8];
    cc.copy_from_slice(&uuid::Uuid::new_v4().as_bytes()[..8]);
    let msg = authenticate_message(cfg, &type1, &type2, cc, filetime_now())?;
    let mut retry = req.clone();
    set_authorization(&mut retry.headers, &msg);
    Ok(Some(retry))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> NtlmAuth {
        NtlmAuth {
            username: "User".into(),
            password: "Password".into(),
            domain: "Domain".into(),
            workstation: "COMPUTER".into(),
        }
    }

    // Vectors: MS-NLMP 4.2.4 (NTLMv2). Values cross-checked with an
    // independent python3 hashlib/hmac computation.
    #[test]
    fn response_key_nt_vector() {
        assert_eq!(
            hex::encode(response_key_nt("User", "Password", "Domain")),
            "0c868a403bfd7a93a3001ef22ef02e3f"
        );
    }

    /// Type 2 with flags 0xe2888235 and target info Domain/Server.
    pub fn type2_for_vector(with_ts: bool) -> Vec<u8> {
        let av = |id: u16, s: &str| {
            let d = utf16le(s);
            let mut v = id.to_le_bytes().to_vec();
            v.extend_from_slice(&(d.len() as u16).to_le_bytes());
            v.extend(d);
            v
        };
        let mut ti = av(2, "Domain");
        ti.extend(av(1, "Server"));
        if with_ts {
            ti.extend_from_slice(&[7, 0, 8, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
        }
        ti.extend_from_slice(&[0; 4]);
        let mut m = SIGNATURE.to_vec();
        m.extend_from_slice(&2u32.to_le_bytes());
        put_field(&mut m, 0, 56); // target name
        m.extend_from_slice(&0xe288_8235u32.to_le_bytes());
        m.extend_from_slice(&hex::decode("0123456789abcdef").unwrap());
        m.extend_from_slice(&[0; 8]);
        put_field(&mut m, ti.len(), 56);
        m.extend_from_slice(&[0; 8]); // version
        m.extend(ti);
        m
    }

    #[test]
    fn type3_full_vector() {
        let t3 = authenticate_message(
            &cfg(),
            &negotiate_message(&cfg()),
            &type2_for_vector(false),
            [0xaa; 8],
            [0; 8],
        )
        .unwrap();
        let hexs = hex::encode(&t3);
        // NTProofStr from MS-NLMP 4.2.4.2.2
        assert!(hexs.contains("68cd0ab851e51c96aabc927bebef6a1c"));
        // LMv2 response from MS-NLMP 4.2.4.2.1
        assert!(hexs.contains("86c35097ac9cec102554764a57cccc19aaaaaaaaaaaaaaaa"));
        // Whole message, generated by an independent python3 builder.
        assert_eq!(
            hexs,
            "4e544c4d5353500003000000180018007c00000054005400940000000c000c00580000000800080064000000100010006c00000000000000e8000000058288a000000000000000000000000000000000000000000000000044006f006d00610069006e00550073006500720043004f004d005000550054004500520086c35097ac9cec102554764a57cccc19aaaaaaaaaaaaaaaa68cd0ab851e51c96aabc927bebef6a1c01010000000000000000000000000000aaaaaaaaaaaaaaaa0000000002000c0044006f006d00610069006e0001000c005300650072007600650072000000000000000000"
        );
    }

    #[test]
    fn type3_with_timestamp_has_mic_and_zero_lm() {
        let t1 = negotiate_message(&cfg());
        let t2 = type2_for_vector(true);
        let t3 = authenticate_message(&cfg(), &t1, &t2, [0xaa; 8], [0; 8]).unwrap();
        let lm_off = u32_at(&t3, 16).unwrap() as usize;
        assert!(t3[lm_off..lm_off + 24].iter().all(|b| *b == 0));
        let nt_off = u32_at(&t3, 24).unwrap() as usize;
        assert_eq!(&t3[nt_off + 24..nt_off + 32], &[1, 2, 3, 4, 5, 6, 7, 8]);
        let key = response_key_nt("User", "Password", "Domain");
        let sbk = hmac_md5(&key, &[&t3[nt_off..nt_off + 16]]);
        let mut zeroed = t3.clone();
        zeroed[72..88].fill(0);
        assert_eq!(&t3[72..88], &hmac_md5(&sbk, &[&t1, &t2, &zeroed]));
        // MsvAvFlags with the MIC bit was added to the target info.
        assert!(hex::encode(&t3[nt_off..]).contains("060004000200000000000000"));
    }

    #[test]
    fn oem_negotiation_uses_single_byte_strings() {
        let mut t2 = type2_for_vector(false);
        t2[20..24].copy_from_slice(&(OEM | NTLM | TARGET_INFO).to_le_bytes());
        let t3 = authenticate_message(&cfg(), &negotiate_message(&cfg()), &t2, [0xaa; 8], [0; 8])
            .unwrap();
        let (len, off) = (
            u16_at(&t3, 36).unwrap() as usize,
            u32_at(&t3, 40).unwrap() as usize,
        );
        assert_eq!(&t3[off..off + len], b"User");
        assert_eq!(u32_at(&t3, 60).unwrap() & UNICODE, 0);
    }

    #[test]
    fn negotiate_message_shape() {
        let m = negotiate_message(&cfg());
        assert_eq!(&m[..8], SIGNATURE);
        assert_eq!(u32_at(&m, 8), Some(1));
        let flags = u32_at(&m, 12).unwrap();
        assert!(flags & UNICODE != 0 && flags & OEM != 0);
        assert!(flags & DOMAIN_SUPPLIED != 0 && flags & WORKSTATION_SUPPLIED != 0);
        assert_eq!(&m[32..], b"DOMAINCOMPUTER");
    }

    #[test]
    fn domain_backslash_username() {
        let c = NtlmAuth {
            username: "CORP\\bob".into(),
            ..NtlmAuth::default()
        };
        assert_eq!(identity(&c), ("CORP", "bob"));
    }

    #[test]
    fn rejects_malformed_type2() {
        assert!(parse_challenge(b"nope").is_err());
        let mut m = type2_for_vector(false);
        m[8] = 3;
        assert!(parse_challenge(&m).is_err());
    }
}
