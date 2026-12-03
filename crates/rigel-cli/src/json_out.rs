//! Machine-readable output (`--json`): one stable JSON document on stdout and
//! documented exit codes. See `docs/cli.md` for the schema.

use std::ffi::OsString;
use std::process::ExitCode;

use serde::Serialize;

/// Version of the envelope schema; bumped only on breaking changes.
pub const SCHEMA_VERSION: u32 = 1;

/// Documented process exit codes.
pub mod exit {
    /// Success.
    pub const OK: u8 = 0;
    /// The run finished but requests or tests failed.
    pub const TEST_FAILURES: u8 = 1;
    /// Invalid command line.
    pub const USAGE: u8 = 2;
    /// Network or file I/O failure.
    pub const NETWORK_IO: u8 = 3;
    /// Bad configuration: collection, environment or input files.
    pub const CONFIG: u8 = 4;
}

/// Category of a failure, mapped to an exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// Invalid arguments or flags.
    Usage,
    /// Network or file I/O failure.
    Io,
    /// Invalid collection, environment or input.
    Config,
}

impl ErrorKind {
    /// The process exit code for this kind.
    pub fn exit_code(self) -> u8 {
        match self {
            ErrorKind::Usage => exit::USAGE,
            ErrorKind::Io => exit::NETWORK_IO,
            ErrorKind::Config => exit::CONFIG,
        }
    }
}

/// Error details inside an [`Envelope`].
#[derive(Debug, Serialize)]
pub struct ErrorBody {
    /// Failure category.
    pub kind: ErrorKind,
    /// Human-readable message (full cause chain).
    pub message: String,
}

/// The single document printed by every command in `--json` mode.
#[derive(Debug, Serialize)]
pub struct Envelope<'a, T: Serialize> {
    /// Envelope schema version.
    pub schema: u32,
    /// Subcommand name.
    pub command: &'a str,
    /// True when the exit code is 0.
    pub ok: bool,
    /// The process exit code.
    pub exit_code: u8,
    /// Command-specific payload; null on error.
    pub data: Option<&'a T>,
    /// Non-fatal problems.
    pub warnings: &'a [String],
    /// Set when the command failed before producing a result.
    pub error: Option<ErrorBody>,
}

/// Print a result envelope; `ok` false means test failures (exit 1).
pub fn emit<T: Serialize>(command: &str, ok: bool, data: &T, warnings: &[String]) {
    let code = if ok { exit::OK } else { exit::TEST_FAILURES };
    print_envelope(&Envelope {
        schema: SCHEMA_VERSION,
        command,
        ok,
        exit_code: code,
        data: Some(data),
        warnings,
        error: None,
    });
}

/// Print a result envelope with an explicit exit code (e.g. 10 from `update check`).
pub fn emit_code<T: Serialize>(command: &str, ok: bool, code: u8, data: &T, warnings: &[String]) {
    print_envelope(&Envelope {
        schema: SCHEMA_VERSION,
        command,
        ok,
        exit_code: code,
        data: Some(data),
        warnings,
        error: None,
    });
}

/// Print an error envelope and return the matching exit code.
pub fn emit_error(command: &str, err: &anyhow::Error) -> ExitCode {
    let kind = classify(err);
    emit_error_kind(command, kind, format!("{err:#}"))
}

/// Print an error envelope of an explicit kind and return its exit code.
pub fn emit_error_kind(command: &str, kind: ErrorKind, message: String) -> ExitCode {
    let code = kind.exit_code();
    print_envelope(&Envelope::<()> {
        schema: SCHEMA_VERSION,
        command,
        ok: false,
        exit_code: code,
        data: None,
        warnings: &[],
        error: Some(ErrorBody { kind, message }),
    });
    ExitCode::from(code)
}

fn print_envelope<T: Serialize>(e: &Envelope<'_, T>) {
    match serde_json::to_string_pretty(e) {
        Ok(s) => println!("{s}"),
        Err(err) => println!(
            "{{\"schema\":{SCHEMA_VERSION},\"ok\":false,\"error\":{{\"kind\":\"io\",\"message\":\"{err}\"}}}}"
        ),
    }
}

/// Map an error to a failure category by inspecting its cause chain.
pub fn classify(err: &anyhow::Error) -> ErrorKind {
    use rigel_model::fs::FsError;
    for cause in err.chain() {
        if let Some(fs) = cause.downcast_ref::<FsError>() {
            return match fs {
                FsError::Io { .. } => ErrorKind::Io,
                _ => ErrorKind::Config,
            };
        }
        if cause
            .downcast_ref::<crate::cmd_policy::PolicyViolation>()
            .is_some()
            || cause.downcast_ref::<rigel_policy::PolicyError>().is_some()
        {
            return ErrorKind::Config;
        }
        if let Some(sp) = cause.downcast_ref::<rigel_spec::SpecError>() {
            return match sp {
                rigel_spec::SpecError::Io { .. } => ErrorKind::Io,
                rigel_spec::SpecError::Invalid(_) => ErrorKind::Config,
            };
        }
        if cause.downcast_ref::<rigel_import::ImportError>().is_some() {
            return ErrorKind::Config;
        }
        if cause.downcast_ref::<std::io::Error>().is_some() {
            return ErrorKind::Io;
        }
    }
    let msg = format!("{err:#}").to_ascii_lowercase();
    if [
        "error sending request",
        "connection",
        "dns error",
        "timed out",
    ]
    .iter()
    .any(|m| msg.contains(m))
    {
        ErrorKind::Io
    } else if [
        "no environment named",
        "workspace not trusted",
        "not a collection",
        "already contains",
        "no baseline pinned",
    ]
    .iter()
    .any(|m| msg.contains(m))
    {
        ErrorKind::Config
    } else {
        ErrorKind::Usage
    }
}

/// Remove a global `--json` from `args` and report whether it was present.
///
/// `ws` and `sse` define their own `--json` (one JSON object per line), so
/// their arguments are left untouched.
pub fn take_json_flag(args: Vec<OsString>) -> (Vec<OsString>, bool) {
    let sub = args
        .iter()
        .skip(1)
        .find(|a| !a.to_string_lossy().starts_with('-'))
        .map(|a| a.to_string_lossy().into_owned());
    if matches!(sub.as_deref(), Some("ws" | "sse")) {
        return (args, false);
    }
    let before = args.len();
    let rest: Vec<OsString> = args.into_iter().filter(|a| a != "--json").collect();
    let found = rest.len() != before;
    (rest, found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn strips_json_flag() {
        let (rest, json) = take_json_flag(os(&["rigel", "run", "--json", "dir"]));
        assert!(json);
        assert_eq!(rest, os(&["rigel", "run", "dir"]));
        let (_, json) = take_json_flag(os(&["rigel", "--json", "new", "x"]));
        assert!(json);
    }

    #[test]
    fn ws_keeps_its_own_flag() {
        let (rest, json) = take_json_flag(os(&["rigel", "ws", "wss://x", "--json"]));
        assert!(!json);
        assert_eq!(rest.len(), 4);
    }

    #[test]
    fn classifies_errors() {
        let io = anyhow::Error::new(std::io::Error::other("disk"));
        assert_eq!(classify(&io), ErrorKind::Io);
        let cfg = anyhow::anyhow!("no environment named \"x\" (available: a)");
        assert_eq!(classify(&cfg), ErrorKind::Config);
        let usage = anyhow::anyhow!("expected KEY=VALUE, got \"x\"");
        assert_eq!(classify(&usage), ErrorKind::Usage);
        assert_eq!(ErrorKind::Config.exit_code(), 4);
    }

    #[test]
    fn envelope_shape() {
        let v = serde_json::to_value(Envelope {
            schema: SCHEMA_VERSION,
            command: "new",
            ok: true,
            exit_code: 0,
            data: Some(&serde_json::json!({"path": "x"})),
            warnings: &[],
            error: None,
        })
        .unwrap();
        assert_eq!(v["schema"], 1);
        assert_eq!(v["data"]["path"], "x");
        assert!(v["error"].is_null());
    }
}
