//! `rigel-server audit verify`: offline verification of the audit hash chains.
//!
//! ```text
//! rigel-server audit verify [--org <uuid>] [--platform] [--expect <seq>:<hash>]
//! ```
//! Reads `RIGEL_DATABASE_URL`. Without `--org` every chain is verified. `--expect` compares the
//! chain head with an externally stored anchor and detects tail truncation. Exit code 0 when
//! every chain verifies, 1 on tampering, 2 on usage or connection errors.

use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

use super::{PLATFORM_CHAIN, VerifyResult, verify};

const USAGE: &str =
    "usage: rigel-server audit verify [--org <uuid>] [--platform] [--expect <seq>:<hash>]";

/// Parsed `audit verify` arguments.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct VerifyArgs {
    /// Chains to verify (empty = all).
    pub chains: Vec<Uuid>,
    /// Expected `(seq, hash)` of the head (single chain only).
    pub expect: Option<(i64, String)>,
}

/// Parse arguments after `audit verify`.
pub fn parse_args(args: &[String]) -> Result<VerifyArgs, String> {
    let mut out = VerifyArgs::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--org" => {
                let v = it.next().ok_or("--org needs a value")?;
                out.chains
                    .push(v.parse().map_err(|_| "--org must be a UUID")?);
            }
            "--platform" => out.chains.push(PLATFORM_CHAIN),
            "--expect" => {
                let v = it.next().ok_or("--expect needs seq:hash")?;
                let (s, h) = v.split_once(':').ok_or("--expect needs seq:hash")?;
                out.expect = Some((s.parse().map_err(|_| "bad seq")?, h.to_ascii_lowercase()));
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if out.expect.is_some() && out.chains.len() != 1 {
        return Err("--expect needs exactly one --org or --platform".into());
    }
    Ok(out)
}

/// Whether a result satisfies the external anchor.
pub fn anchor_ok(r: &VerifyResult, expect: &Option<(i64, String)>) -> bool {
    match expect {
        None => true,
        Some((seq, hash)) => r.head_seq == *seq && &r.head_hash == hash,
    }
}

/// Run the command; returns the process exit code.
pub async fn run(args: &[String]) -> i32 {
    if args.first().map(String::as_str) != Some("verify") {
        eprintln!("{USAGE}");
        return 2;
    }
    let parsed = match parse_args(&args[1..]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return 2;
        }
    };
    let Ok(url) = std::env::var("RIGEL_DATABASE_URL") else {
        eprintln!("RIGEL_DATABASE_URL is not set");
        return 2;
    };
    let pool = match PgPoolOptions::new().max_connections(2).connect(&url).await {
        Ok(p) => p,
        Err(_) => {
            eprintln!("cannot connect to the database");
            return 2;
        }
    };
    let chains = if parsed.chains.is_empty() {
        match sqlx::query_scalar::<_, Uuid>(
            "SELECT chain_id FROM audit_log UNION SELECT chain_id FROM audit_anchors ORDER BY 1",
        )
        .fetch_all(&pool)
        .await
        {
            Ok(c) => c,
            Err(_) => {
                eprintln!("cannot list chains");
                return 2;
            }
        }
    } else {
        parsed.chains
    };
    let mut bad = false;
    for chain in chains {
        let label = if chain == PLATFORM_CHAIN {
            "platform".to_string()
        } else {
            chain.to_string()
        };
        match verify(&pool, chain).await {
            Ok(r) if r.ok && anchor_ok(&r, &parsed.expect) => {
                println!(
                    "ok       {label} records={} head={}:{}",
                    r.checked, r.head_seq, r.head_hash
                );
            }
            Ok(r) if r.ok => {
                bad = true;
                println!(
                    "MISMATCH {label} head={}:{} does not match the expected anchor (truncated or rewritten)",
                    r.head_seq, r.head_hash
                );
            }
            Ok(r) => {
                bad = true;
                println!(
                    "TAMPERED {label} first bad seq={} reason={}",
                    r.first_bad_seq.unwrap_or(0),
                    r.reason.unwrap_or_default()
                );
            }
            Err(_) => {
                eprintln!("cannot verify {label}");
                return 2;
            }
        }
    }
    i32::from(bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn parses_arguments() {
        let org = "9b2f0c5e-0000-0000-0000-000000000001";
        let p = parse_args(&a(&["--org", org, "--expect", "7:ABCD"])).unwrap();
        assert_eq!(p.chains, vec![org.parse::<Uuid>().unwrap()]);
        assert_eq!(p.expect, Some((7, "abcd".into())));
        assert!(parse_args(&a(&["--expect", "7:ab"])).is_err());
        assert!(parse_args(&a(&["--org", "nope"])).is_err());
        assert!(parse_args(&a(&["--wat"])).is_err());
        assert_eq!(parse_args(&[]).unwrap(), VerifyArgs::default());
    }
}
