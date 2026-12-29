//! A connection to one context of a kubeconfig.

use std::future::Future;
use std::time::Duration;

use kube::config::{ExecInteractiveMode, KubeConfigOptions};
use kube::{Client, Config};

use crate::error::{Error, Result};
use crate::kubeconfig::Source;
use crate::resources::check_resource_name;

/// How long one request may take (streams only have to start within it).
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// What may be done beyond reading. Read-only by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Permissions {
    /// exec, shell and port-forward.
    pub exec: bool,
    /// restart, scale and delete.
    pub write: bool,
}

/// Choices for one connection.
#[derive(Debug, Clone, Default)]
pub struct ConnectOptions {
    /// Context to use instead of the remembered or current one.
    pub context: Option<String>,
    /// Namespace to use instead of the remembered one.
    pub namespace: Option<String>,
    /// A credential program may use the terminal (to ask for a code, say). Leave off in a GUI.
    pub interactive_auth: bool,
}

/// A connected context and namespace.
#[derive(Clone)]
pub struct Session {
    pub(crate) client: Client,
    context: String,
    namespace: String,
    permissions: Permissions,
    label: String,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("context", &self.context)
            .field("namespace", &self.namespace)
            .field("permissions", &self.permissions)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Connect. Refuses when the context runs a program that is not approved. Nothing is sent
    /// to the cluster yet, but a credential program runs here.
    pub async fn connect(source: &Source, options: ConnectOptions) -> Result<Self> {
        let context = options
            .context
            .clone()
            .or_else(|| source.default_context())
            .ok_or_else(|| {
                Error::Kubeconfig(
                    "no current context: choose one (`rigel k8s use <context>`)".into(),
                )
            })?;
        let found = source
            .config
            .contexts
            .iter()
            .find(|c| c.name == context)
            .and_then(|c| c.context.as_ref())
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "no context named {context:?} (see `rigel k8s contexts`)"
                ))
            })?;
        let untrusted = source.untrusted_programs(&context);
        if !untrusted.is_empty() {
            return Err(Error::ProgramNotTrusted(untrusted));
        }
        // A remembered namespace belongs to the remembered (or default) context.
        let remembered = options
            .context
            .as_ref()
            .is_none_or(|c| source.default_context().as_ref() == Some(c))
            .then(|| source.selected.1.clone())
            .flatten();
        let namespace = options
            .namespace
            .or(remembered)
            .or_else(|| found.namespace.clone().filter(|n| !n.is_empty()))
            .unwrap_or_else(|| "default".into());
        check_resource_name("namespace", &namespace)?;

        let choice = KubeConfigOptions {
            context: Some(context.clone()),
            cluster: None,
            user: None,
        };
        let mut config = Config::from_custom_kubeconfig(source.config.clone(), &choice)
            .await
            // These errors can quote values from the file.
            .map_err(|_| {
                Error::Kubeconfig(format!(
                    "context {context:?} cannot be used: check its cluster, server and \
                     certificates"
                ))
            })?;
        if !options.interactive_auth
            && let Some(exec) = &mut config.auth_info.exec
        {
            exec.interactive_mode = Some(ExecInteractiveMode::Never);
        }
        // Another part of the process may have installed it already.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        // Building the client runs the credential program, which blocks.
        let client = tokio::task::spawn_blocking(move || Client::try_from(config))
            .await
            .map_err(|_| Error::Auth("getting credentials failed".into()))?
            .map_err(|e| Error::from_kube(&e))?;
        Ok(Self {
            client,
            context,
            namespace,
            permissions: source.permissions,
            label: source.label.clone(),
        })
    }

    /// The context in use.
    pub fn context(&self) -> &str {
        &self.context
    }

    /// The namespace in use.
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// What this session may do.
    pub fn permissions(&self) -> Permissions {
        self.permissions
    }

    pub(crate) fn need_exec(&self) -> Result<()> {
        if self.permissions.exec {
            return Ok(());
        }
        Err(Error::NotAllowed(format!(
            "exec, shell and port-forward are off for this {}: turn them on for a profile with \
             `rigel k8s profile set <name> --allow-exec true`",
            self.what()
        )))
    }

    pub(crate) fn need_write(&self) -> Result<()> {
        if self.permissions.write {
            return Ok(());
        }
        Err(Error::NotAllowed(format!(
            "this {} is read-only: allow changes for a profile with \
             `rigel k8s profile set <name> --allow-write true`",
            self.what()
        )))
    }

    fn what(&self) -> String {
        if self.label == "kubeconfig file" {
            "kubeconfig file (used without a profile)".into()
        } else {
            format!("profile ({})", self.label)
        }
    }

    /// One request with a time limit.
    pub(crate) async fn call<T>(
        &self,
        request: impl Future<Output = kube::Result<T>>,
    ) -> Result<T> {
        tokio::time::timeout(REQUEST_TIMEOUT, request)
            .await
            .map_err(|_| {
                Error::Unreachable("the cluster did not answer in time (timed out)".into())
            })?
            .map_err(|e| Error::from_kube(&e))
    }
}
