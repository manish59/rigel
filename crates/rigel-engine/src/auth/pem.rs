//! PEM private-key loading and JOSE signing shared by JWT and ASAP.
//!
//! Supports RS256/384/512 (PKCS#1 v1.5), PS256/384/512 (PSS, salt = digest
//! length) and ES256/ES384 (signatures are the fixed-width JOSE `r||s`).

use rigel_model::JwtAlgorithm;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::sha2::{Sha256, Sha384, Sha512};
use rsa::signature::{SignatureEncoding, Signer};
use rsa::{PrivateKey as RsaKey, pkcs1v15, pss};

use super::AuthError;

/// The JOSE `alg` name for `alg`.
pub fn alg_name(alg: JwtAlgorithm) -> &'static str {
    match alg {
        JwtAlgorithm::HS256 => "HS256",
        JwtAlgorithm::HS384 => "HS384",
        JwtAlgorithm::HS512 => "HS512",
        JwtAlgorithm::RS256 => "RS256",
        JwtAlgorithm::RS384 => "RS384",
        JwtAlgorithm::RS512 => "RS512",
        JwtAlgorithm::PS256 => "PS256",
        JwtAlgorithm::PS384 => "PS384",
        JwtAlgorithm::PS512 => "PS512",
        JwtAlgorithm::ES256 => "ES256",
        JwtAlgorithm::ES384 => "ES384",
    }
}

/// True for the RS*/PS*/ES* algorithms (those that use a PEM private key).
pub fn is_asymmetric(alg: JwtAlgorithm) -> bool {
    !matches!(
        alg,
        JwtAlgorithm::HS256 | JwtAlgorithm::HS384 | JwtAlgorithm::HS512
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Pkcs8,
    Pkcs1,
    Sec1,
}

/// Normalise the PEM text and detect its container format.
fn classify(pem: &str) -> Result<(String, Format), AuthError> {
    let mut text = pem.trim().to_owned();
    // Variables often carry the key on one line with literal `\n` escapes.
    if !text.contains('\n') && text.contains("\\n") {
        text = text.replace("\\n", "\n");
    }
    let format = if text.contains("-----BEGIN PRIVATE KEY-----") {
        Format::Pkcs8
    } else if text.contains("-----BEGIN RSA PRIVATE KEY-----") {
        Format::Pkcs1
    } else if text.contains("-----BEGIN EC PRIVATE KEY-----") {
        Format::Sec1
    } else if text.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----") {
        return Err(AuthError::Config(
            "encrypted private keys are not supported; decrypt the PEM first".into(),
        ));
    } else {
        return Err(AuthError::Config(
            "private key is not a PEM (expected BEGIN PRIVATE KEY, BEGIN RSA PRIVATE KEY or BEGIN EC PRIVATE KEY)".into(),
        ));
    };
    Ok((text, format))
}

fn bad_key(e: impl std::fmt::Display) -> AuthError {
    AuthError::Config(format!("invalid private key: {e}"))
}

fn rsa_key(pem: &str) -> Result<RsaKey, AuthError> {
    let (text, fmt) = classify(pem)?;
    match fmt {
        Format::Pkcs8 => RsaKey::from_pkcs8_pem(&text).map_err(bad_key),
        Format::Pkcs1 => RsaKey::from_pkcs1_pem(&text).map_err(bad_key),
        Format::Sec1 => Err(AuthError::Config(
            "an EC private key cannot be used with an RSA algorithm".into(),
        )),
    }
}

macro_rules! ec_sign {
    ($curve:ident, $pem:expr, $input:expr) => {{
        let (text, fmt) = classify($pem)?;
        let secret = match fmt {
            Format::Pkcs8 => $curve::SecretKey::from_pkcs8_pem(&text).map_err(bad_key)?,
            Format::Sec1 => $curve::SecretKey::from_sec1_pem(&text).map_err(bad_key)?,
            Format::Pkcs1 => {
                return Err(AuthError::Config(
                    "an RSA private key cannot be used with an ECDSA algorithm".into(),
                ));
            }
        };
        let key = $curve::ecdsa::SigningKey::from(&secret);
        let sig: $curve::ecdsa::Signature = key
            .try_sign($input)
            .map_err(|e| AuthError::Config(format!("signing failed: {e}")))?;
        sig.to_bytes().to_vec()
    }};
}

/// Sign `input` with the PEM private key under `alg` (RS*/PS*/ES* only).
pub fn sign(alg: JwtAlgorithm, pem: &str, input: &[u8]) -> Result<Vec<u8>, AuthError> {
    fn fail(e: impl std::fmt::Display) -> AuthError {
        AuthError::Config(format!("signing failed: {e}"))
    }
    macro_rules! rsa_sign {
        ($mod:ident, $hash:ty) => {{
            let key = $mod::SigningKey::<$hash>::new(rsa_key(pem)?);
            key.try_sign(input).map_err(fail)?.to_vec()
        }};
    }
    Ok(match alg {
        JwtAlgorithm::RS256 => rsa_sign!(pkcs1v15, Sha256),
        JwtAlgorithm::RS384 => rsa_sign!(pkcs1v15, Sha384),
        JwtAlgorithm::RS512 => rsa_sign!(pkcs1v15, Sha512),
        JwtAlgorithm::PS256 => rsa_sign!(pss, Sha256),
        JwtAlgorithm::PS384 => rsa_sign!(pss, Sha384),
        JwtAlgorithm::PS512 => rsa_sign!(pss, Sha512),
        JwtAlgorithm::ES256 => ec_sign!(p256, pem, input),
        JwtAlgorithm::ES384 => ec_sign!(p384, pem, input),
        JwtAlgorithm::HS256 | JwtAlgorithm::HS384 | JwtAlgorithm::HS512 => {
            return Err(AuthError::Config(format!(
                "{} is not an asymmetric algorithm",
                alg_name(alg)
            )));
        }
    })
}

/// Throwaway test keys. RSA and P-256 are the RFC 7515 A.2 / A.3 keys; P-384 is generated.
#[cfg(test)]
pub(crate) mod testkeys {
    pub const RSA_PKCS8: &str = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQCh+BYK4uPJtGXO\njS1lYmM2K5J9vinh8CR3/BYlzJChNuOL2TSXxbbqY913EeZ8dCn5VrD7io8ImtxL\naYk8wTM/U+3QGbh3hCUv7JFP5IV3aVlL6kKA0ywPVb9ilE8TA5a8bpvfbr3SvaNn\njuygxmj3AbONv/s4yDQs4v5tJ/reSlpIdJed1LnPmt7Ex1sFhSwsD174pcF1A5L5\nROjtZMEQxrZHYJqkeDrrnGya11UxMFBji4NmXG9veoKjlnAqH2QbgtPr8jkiGUkf\ntoaHLFcW9Qr4NY2ai50Xw0Byj3+H2JoY2PyrZ62EWQwuz3WTOTY8BwNNb2BvniHg\nVFbK5emhAgMBAAECggEAEq5xpGnNCivDflJsRQBXHx1hdR1k6Ulwe2JZD50LpXyW\nPEAeP88vLNO97IjlA7/GQ5sLKMgvfTeXZx9SE+7YwVol2NXOoAJe46sui395IW/G\nO+pWJ1O0BkTGoVEn2bKVRUCgu+GjBVaYLU6f3l9kJfFNS3E0QbVdxzubSu3Mkqzj\nkn439X0M/V51gfpRLI9JYanrC4D4qAdGcopV/0ZHHzQlBjudU2QvXt4ehNYTCBr6\nXCLQUShb1juUO1ZdiYoFaFQT5Tw8bGUl/x/jTj3ccPDVZFD9pIuhLhBOneufuBiB\n4cS98l2SR/RQyGWSeWjnczT0QU91p1DhOVRuOopznQKBgQDgHMQQ60imZV1URk0K\npLttoLhyt3SmqdEf/kgHePDdtzEafpAu+cS191R2JiuoF2yzWXnwFDcqGigp5BNr\n0AHQfD8/Lk8l1Mk09jxxCfui5nYooNyac8YFjm3vItzVCVDnEd3BbVWG8qf6deqE\nlMGAg+C2V0L4oNXnP7LZcPAZRwKBgQC5A8R+CZW2MvRTLLHzwZkUXV866cff7tx6\nkqa0finGG0KgeqlaZPxgCZnFp7AeAcCMtiynVlJ7vMVgePsLq6XtON4tB5kP9jAP\nrq3rbAOal78eUH5OcED6eNuCV8ixEu1eWcPNCS/l1OW1EnXUEoEHKl54Xrrz2uNw\nkgMTP1FZ1wKBgAcCn1dwJKufzBWQxWQp1vsM5fggqPN1qGb5y0MAk3g7/Ls5bkUp\n5u9SN0Ai3Ya6hNnvWJMb7sXQX6U/zyO2M/hTip7tUeh7CXgwo59dkpN75gJLVds2\n9+DAncu3KXU4f2Fa+7bLNrur53k8KwPOq2bbuTG69QtV7Jr5MR0AHWKNAoGBAIf/\nevpitUf+4JYbLpvNXWcY052Mpz22aR84mY3nh3F2LF2mjMJDpTg7FmuyPcVw6EcG\nyoAe9fa65iNqCq+jdw6PVNGo2hxfjSiZ8IIzHdsPXI89//pMjZcQK9r+CCoRjaZj\nOYiIDktVWZzmevJuv6WywUqd57LE3Zar3dLSIkx1AoGAIYd7DHOhrWvxkwPQsRM2\ntOgrjbcrfvtQJipd+DlcxyVuuM9sQLdgjVk2oy26F0EmpScGLq2MowX7fhd/QJQ3\nydy5cY7YIBi87w93IKLEdfnbJtoOPLUW0ITrJReOgo1cq9SbsxYawBgfp/gh6A56\n03k2+ZQwVK0JKSHuLFkuQ3U=\n-----END PRIVATE KEY-----\n";
    pub const RSA_PKCS1: &str = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAofgWCuLjybRlzo0tZWJjNiuSfb4p4fAkd/wWJcyQoTbji9k0\nl8W26mPddxHmfHQp+Vaw+4qPCJrcS2mJPMEzP1Pt0Bm4d4QlL+yRT+SFd2lZS+pC\ngNMsD1W/YpRPEwOWvG6b32690r2jZ47soMZo9wGzjb/7OMg0LOL+bSf63kpaSHSX\nndS5z5rexMdbBYUsLA9e+KXBdQOS+UTo7WTBEMa2R2CapHg665xsmtdVMTBQY4uD\nZlxvb3qCo5ZwKh9kG4LT6/I5IhlJH7aGhyxXFvUK+DWNmoudF8NAco9/h9iaGNj8\nq2ethFkMLs91kzk2PAcDTW9gb54h4FRWyuXpoQIDAQABAoIBABKucaRpzQorw35S\nbEUAVx8dYXUdZOlJcHtiWQ+dC6V8ljxAHj/PLyzTveyI5QO/xkObCyjIL303l2cf\nUhPu2MFaJdjVzqACXuOrLot/eSFvxjvqVidTtAZExqFRJ9mylUVAoLvhowVWmC1O\nn95fZCXxTUtxNEG1Xcc7m0rtzJKs45J+N/V9DP1edYH6USyPSWGp6wuA+KgHRnKK\nVf9GRx80JQY7nVNkL17eHoTWEwga+lwi0FEoW9Y7lDtWXYmKBWhUE+U8PGxlJf8f\n40493HDw1WRQ/aSLoS4QTp3rn7gYgeHEvfJdkkf0UMhlknlo53M09EFPdadQ4TlU\nbjqKc50CgYEA4BzEEOtIpmVdVEZNCqS7baC4crd0pqnRH/5IB3jw3bcxGn6QLvnE\ntfdUdiYrqBdss1l58BQ3KhooKeQTa9AB0Hw/Py5PJdTJNPY8cQn7ouZ2KKDcmnPG\nBY5t7yLc1QlQ5xHdwW1VhvKn+nXqhJTBgIPgtldC+KDV5z+y2XDwGUcCgYEAuQPE\nfgmVtjL0Uyyx88GZFF1fOunH3+7cepKmtH4pxhtCoHqpWmT8YAmZxaewHgHAjLYs\np1ZSe7zFYHj7C6ul7TjeLQeZD/YwD66t62wDmpe/HlB+TnBA+njbglfIsRLtXlnD\nzQkv5dTltRJ11BKBBypeeF6689rjcJIDEz9RWdcCgYAHAp9XcCSrn8wVkMVkKdb7\nDOX4IKjzdahm+ctDAJN4O/y7OW5FKebvUjdAIt2GuoTZ71iTG+7F0F+lP88jtjP4\nU4qe7VHoewl4MKOfXZKTe+YCS1XbNvfgwJ3Ltyl1OH9hWvu2yza7q+d5PCsDzqtm\n27kxuvULVeya+TEdAB1ijQKBgQCH/3r6YrVH/uCWGy6bzV1nGNOdjKc9tmkfOJmN\n54dxdixdpozCQ6U4OxZrsj3FcOhHBsqAHvX2uuYjagqvo3cOj1TRqNocX40omfCC\nMx3bD1yPPf/6TI2XECva/ggqEY2mYzmIiA5LVVmc5nrybr+lssFKneeyxN2Wq93S\n0iJMdQKBgCGHewxzoa1r8ZMD0LETNrToK423K377UCYqXfg5XMclbrjPbEC3YI1Z\nNqMtuhdBJqUnBi6tjKMF+34Xf0CUN8ncuXGO2CAYvO8PdyCixHX52ybaDjy1FtCE\n6yUXjoKNXKvUm7MWGsAYH6f4IegOetN5NvmUMFStCSkh7ixZLkN1\n-----END RSA PRIVATE KEY-----\n";
    pub const EC256_SEC1: &str = "-----BEGIN EC PRIVATE KEY-----\nMHcCAQEEII6bEJ5xkJi/mASH3x9dd+nLKWBuvtImO19XwhPfhPSyoAoGCCqGSM49\nAwEHoUQDQgAEf83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEXH8UTNG72b\nfocs3+257rn0s2ldbqkLJK2KRiMohYjlrQ==\n-----END EC PRIVATE KEY-----\n";
    pub const EC256_PKCS8: &str = "-----BEGIN PRIVATE KEY-----\nMIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgjpsQnnGQmL+YBIff\nH1136cspYG6+0iY7X1fCE9+E9LKhRANCAAR/zc4ncPbEXUGDy+5v20t7WAczNXvp\n7xO6z248e9FURcfxRM0bvZt+hyzf7bnuufSzaV1uqQskrYpGIyiFiOWt\n-----END PRIVATE KEY-----\n";
    pub const EC384_SEC1: &str = "-----BEGIN EC PRIVATE KEY-----\nMIGkAgEBBDCNbvo+jkV/q/G6AN1JMSePDtDxpdpG6qi/az14yFZBmXdES+ysezhf\nLTCgTAxM1AWgBwYFK4EEACKhZANiAASRBpcDmE6LBN3i3y+MClg0Or34EVas/vuB\njPDSGXU4eLOuu2Qh/pYEBYWsnHQfA5eSi92uBtRoCttpSXSEXjmf1eOzjjuZPtia\nQFhRUdUi8e73M/KvuUsPplsIP709URo=\n-----END EC PRIVATE KEY-----\n";
    pub const EC384_PKCS8: &str = "-----BEGIN PRIVATE KEY-----\nMIG2AgEAMBAGByqGSM49AgEGBSuBBAAiBIGeMIGbAgEBBDCNbvo+jkV/q/G6AN1J\nMSePDtDxpdpG6qi/az14yFZBmXdES+ysezhfLTCgTAxM1AWhZANiAASRBpcDmE6L\nBN3i3y+MClg0Or34EVas/vuBjPDSGXU4eLOuu2Qh/pYEBYWsnHQfA5eSi92uBtRo\nCttpSXSEXjmf1eOzjjuZPtiaQFhRUdUi8e73M/KvuUsPplsIP709URo=\n-----END PRIVATE KEY-----\n";
}

#[cfg(test)]
mod tests {
    use super::testkeys::*;
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use p256::ecdsa::signature::Verifier;

    // RFC 7515 A.2.1 / A.3.1 signing input (header.payload).
    const A2_INPUT: &str = "eyJhbGciOiJSUzI1NiJ9.eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ";
    const A2_SIG: &str = "cC4hiUPoj9Eetdgtv3hF80EGrhuB__dzERat0XF9g2VtQgr9PJbu3XOiZj5RZmh7AAuHIm4Bh-0Qc_lF5YKt_O8W2Fp5jujGbds9uJdbF9CUAr7t1dnZcAcQjbKBYNX4BAynRFdiuB--f_nZLgrnbyTyWzO75vRK5h6xBArLIARNPvkSjtQBMHlb1L07Qe7K0GarZRmB_eSN9383LcOLn6_dO--xi12jzDwusC-eOkHWEsqtFZESc6BfI7noOPqvhJ1phCnvWh6IeYI2w9QOYEUipUTI8np6LbgGY9Fs98rqVt5AXLIhWkWywlVmtVrBp0igcN_IoypGlUPQGe77Rw";
    const A3_INPUT: &str = "eyJhbGciOiJFUzI1NiJ9.eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ";
    const A3_SIG: &str =
        "DtEhU3ljbEg8L38VWAfUAqOyKAM6-Xx-F4GawxaepmXFCgfTjDxw5djxLa8ISlSApmWQxfKTUJqPP3-Kg6NU1Q";
    // A.3 public key (x, y).
    const A3_X: &str = "f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU";
    const A3_Y: &str = "x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0";

    fn b64(s: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(s).unwrap()
    }

    #[test]
    fn rfc7515_a2_rs256_exact() {
        for pem in [RSA_PKCS1, RSA_PKCS8] {
            let sig = sign(JwtAlgorithm::RS256, pem, A2_INPUT.as_bytes()).unwrap();
            assert_eq!(sig, b64(A2_SIG));
        }
    }

    #[test]
    fn rfc7515_a3_es256_verifies() {
        let mut sec1 = vec![4u8];
        sec1.extend(b64(A3_X));
        sec1.extend(b64(A3_Y));
        let vk = p256::ecdsa::VerifyingKey::from_sec1_bytes(&sec1).unwrap();
        // The published signature verifies under the published key...
        let published = p256::ecdsa::Signature::from_slice(&b64(A3_SIG)).unwrap();
        vk.verify(A3_INPUT.as_bytes(), &published).unwrap();
        // ...and ours does too (ECDSA output is not byte-comparable).
        for pem in [EC256_SEC1, EC256_PKCS8] {
            let sig = sign(JwtAlgorithm::ES256, pem, A3_INPUT.as_bytes()).unwrap();
            assert_eq!(sig.len(), 64);
            let sig = p256::ecdsa::Signature::from_slice(&sig).unwrap();
            vk.verify(A3_INPUT.as_bytes(), &sig).unwrap();
        }
    }

    #[test]
    fn round_trip_every_algorithm() {
        let msg = b"header.payload";
        let rsa_priv = rsa::PrivateKey::from_pkcs8_pem(RSA_PKCS8).unwrap();
        let rsa_pub = rsa_priv.to_public_key();
        macro_rules! rsa_case {
            ($alg:expr, $m:ident, $h:ty) => {{
                let sig = sign($alg, RSA_PKCS8, msg).unwrap();
                assert_eq!(sig.len(), 256);
                let sig = rsa::$m::Signature::try_from(sig.as_slice()).unwrap();
                rsa::$m::VerifyingKey::<$h>::new(rsa_pub.clone())
                    .verify(msg, &sig)
                    .unwrap();
            }};
        }
        rsa_case!(JwtAlgorithm::RS256, pkcs1v15, Sha256);
        rsa_case!(JwtAlgorithm::RS384, pkcs1v15, Sha384);
        rsa_case!(JwtAlgorithm::RS512, pkcs1v15, Sha512);
        rsa_case!(JwtAlgorithm::PS256, pss, Sha256);
        rsa_case!(JwtAlgorithm::PS384, pss, Sha384);
        rsa_case!(JwtAlgorithm::PS512, pss, Sha512);

        let sk = p256::SecretKey::from_pkcs8_pem(EC256_PKCS8).unwrap();
        let vk = p256::ecdsa::VerifyingKey::from(&p256::ecdsa::SigningKey::from(&sk));
        let sig = sign(JwtAlgorithm::ES256, EC256_PKCS8, msg).unwrap();
        vk.verify(msg, &p256::ecdsa::Signature::from_slice(&sig).unwrap())
            .unwrap();

        for pem in [EC384_SEC1, EC384_PKCS8] {
            let sk = p384::SecretKey::from_pkcs8_pem(EC384_PKCS8).unwrap();
            let vk = p384::ecdsa::VerifyingKey::from(&p384::ecdsa::SigningKey::from(&sk));
            let sig = sign(JwtAlgorithm::ES384, pem, msg).unwrap();
            assert_eq!(sig.len(), 96);
            vk.verify(msg, &p384::ecdsa::Signature::from_slice(&sig).unwrap())
                .unwrap();
        }
    }

    #[test]
    fn bad_pem_is_config_error() {
        for alg in [
            JwtAlgorithm::RS256,
            JwtAlgorithm::PS384,
            JwtAlgorithm::ES256,
        ] {
            for pem in [
                "",
                "garbage",
                "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----",
            ] {
                assert!(matches!(sign(alg, pem, b"x"), Err(AuthError::Config(_))));
            }
        }
        // Wrong key type for the algorithm.
        assert!(matches!(
            sign(JwtAlgorithm::ES256, RSA_PKCS1, b"x"),
            Err(AuthError::Config(_))
        ));
        assert!(matches!(
            sign(JwtAlgorithm::RS256, EC256_SEC1, b"x"),
            Err(AuthError::Config(_))
        ));
        assert!(matches!(
            sign(JwtAlgorithm::ES384, EC256_PKCS8, b"x"),
            Err(AuthError::Config(_))
        ));
    }

    #[test]
    fn escaped_newlines_accepted() {
        let one_line = RSA_PKCS8.trim().replace('\n', "\\n");
        assert!(sign(JwtAlgorithm::RS256, &one_line, b"x").is_ok());
    }
}
