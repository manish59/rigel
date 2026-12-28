//! Errors. No variant ever carries kubeconfig content, credentials or a credential plugin's
//! output; anything a server sends is cleaned and shortened first.

use kube::client::AuthError;

use crate::kubeconfig::LocalProgram;
use crate::sanitize::clean_message;

/// Result alias of this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// What kind of failure an [`Error`] is, for exit codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// Bad arguments.
    Usage,
    /// Profile, kubeconfig or permission problem.
    Config,
    /// The cluster or a file could not be reached, or refused.
    Io,
}

/// Everything that can go wrong.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A bad argument.
    #[error("{0}")]
    Invalid(String),
    /// A profile problem.
    #[error("{0}")]
    Profile(String),
    /// A kubeconfig that cannot be used.
    #[error("{0}")]
    Kubeconfig(String),
    /// The kubeconfig runs a local program that was not approved (or changed since).
    #[error(
        "this kubeconfig runs a program on your computer that you have not approved (or that \
         changed since you approved it): {}",
        .0.iter().map(|p| p.program.as_str()).collect::<Vec<_>>().join(", ")
    )]
    ProgramNotTrusted(Vec<LocalProgram>),
    /// The profile does not allow this.
    #[error("{0}")]
    NotAllowed(String),
    /// Nothing of that name.
    #[error("{0}")]
    NotFound(String),
    /// The API server answered with an error.
    #[error("the cluster answered {code} {reason}: {message}")]
    Api {
        /// HTTP status.
        code: u16,
        /// Kubernetes reason, such as `Forbidden`.
        reason: String,
        /// Server message, cleaned and shortened.
        message: String,
    },
    /// No answer from the cluster, or a broken connection.
    #[error("{0}")]
    Unreachable(String),
    /// Credentials could not be obtained.
    #[error("{0}")]
    Auth(String),
    /// The secrets vault failed.
    #[error("{0}")]
    Secrets(String),
    /// A local file or socket failed.
    #[error("{0}")]
    Io(String),
}

impl Error {
    /// Which exit code family this is.
    pub fn class(&self) -> ErrorClass {
        match self {
            Self::Invalid(_) => ErrorClass::Usage,
            Self::Profile(_)
            | Self::Kubeconfig(_)
            | Self::ProgramNotTrusted(_)
            | Self::NotAllowed(_)
            | Self::NotFound(_)
            | Self::Secrets(_) => ErrorClass::Config,
            Self::Api { .. } | Self::Unreachable(_) | Self::Auth(_) | Self::Io(_) => ErrorClass::Io,
        }
    }

    /// Turn a client error into a safe one. Client errors can quote kubeconfig values, proxy
    /// URLs with passwords and credential plugin output, so only chosen parts are kept.
    pub(crate) fn from_kube(e: &kube::Error) -> Self {
        // A credential failure can be wrapped (a token refresh arrives as a `Service`
        // error), and its own text can quote the program's output.
        if let Some(auth) = chain(e).find_map(|c| c.downcast_ref::<AuthError>()) {
            return Self::from_auth(auth);
        }
        match e {
            kube::Error::Api(s) => Self::Api {
                code: s.code,
                reason: clean_message(&s.reason, 100),
                message: clean_message(&s.message, 1000),
            },
            kube::Error::RustlsTls(_) => {
                Self::Kubeconfig("the certificate or key in this kubeconfig cannot be used".into())
            }
            kube::Error::ProxyProtocolUnsupported { .. }
            | kube::Error::ProxyProtocolDisabled { .. } => Self::Kubeconfig(
                "the proxy for this cluster uses an unsupported protocol (use an http or https \
                 proxy)"
                    .into(),
            ),
            kube::Error::UpgradeConnection(u) => Self::Unreachable(format!(
                "the cluster refused the stream connection: {}",
                clean_message(&u.to_string(), 300)
            )),
            kube::Error::HyperError(_) | kube::Error::Service(_) => {
                Self::Unreachable(format!("connection to the cluster failed{}", causes(e)))
            }
            kube::Error::SerdeError(_) | kube::Error::FromUtf8(_) => {
                Self::Unreachable("unexpected response from the cluster".into())
            }
            _ => Self::Unreachable("the request to the cluster failed (connection error)".into()),
        }
    }

    /// Fixed messages: nothing the credential program wrote is repeated.
    fn from_auth(e: &AuthError) -> Self {
        Self::Auth(match e {
            AuthError::AuthExecRun { cmd, out } => format!(
                "the credential program `{}` failed ({}); run it yourself to see why",
                clean_message(cmd, 200),
                out.status
            ),
            AuthError::AuthExecStart(io) => {
                format!("cannot start the credential program: {}", io.kind())
            }
            _ => "cannot get credentials from this kubeconfig (the login may have expired, or \
                  the authentication method is not supported)"
                .into(),
        })
    }
}

/// `e` and everything under it.
fn chain<'a>(
    e: &'a (dyn std::error::Error + 'static),
) -> impl Iterator<Item = &'a (dyn std::error::Error + 'static)> {
    std::iter::successors(Some(e), |c| c.source())
}

/// What may be said about a connection failure: only errors of types known to describe the
/// network or TLS, never the text of a wrapper.
fn causes(e: &(dyn std::error::Error + 'static)) -> String {
    let said = chain(e).find_map(|c| {
        if let Some(tls) = c.downcast_ref::<rustls::Error>() {
            return Some(tls.to_string());
        }
        let io = c.downcast_ref::<std::io::Error>()?;
        Some(match io.get_ref() {
            Some(inner) => {
                let inner: &(dyn std::error::Error + 'static) = inner;
                match chain(inner).find_map(|i| i.downcast_ref::<rustls::Error>()) {
                    Some(tls) => tls.to_string(),
                    None => io.kind().to_string(),
                }
            }
            None => io.to_string(),
        })
    });
    said.map_or_else(String::new, |s| format!(": {}", clean_message(&s, 300)))
}
