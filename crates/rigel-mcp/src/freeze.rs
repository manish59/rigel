//! `protocol_status`: the read-only view of a protocol's freeze tag.
//!
//! Agents can look but never freeze: freezing a protocol is the human approval, done by a
//! person with `rigel protocol freeze` or in the app. This module is a child of `server` (it
//! needs the server's call bookkeeping) and registers its own tool router.

use std::time::Instant;

use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{Peer, RoleServer, tool, tool_router};
use serde_json::{Value, json};

use super::{Call, CollectionArgs, RigelMcp, Trust, authoring, project_redactor};

#[tool_router(router = freeze_router, vis = "pub(super)")]
impl RigelMcp {
    /// Where the protocol stands against its freeze tags.
    #[tool(
        description = "Read-only: the freeze status of the validation protocol. Returns the latest freeze tag (annotated git tag carrying the Rigel marker, with its commit, date, requirement and test counts and protocol digest), whether HEAD is that tag, and the requirement and test files changed since it (committed or not), or 'never frozen'. Freezing is the human approval and agents cannot do it: a person runs `rigel protocol freeze <project> --tag <name>` or uses Freeze in the Requirements screen of the app. Needs a trusted project (git reads the repository's configuration)."
    )]
    async fn protocol_status(
        &self,
        peer: Peer<RoleServer>,
        Parameters(a): Parameters<CollectionArgs>,
    ) -> CallToolResult {
        let started = Instant::now();
        let mut call = Call::new("protocol_status");
        let r = self.do_protocol_status(&mut call, a).await;
        self.finish(&peer, started, call, r).await
    }
}

impl RigelMcp {
    async fn do_protocol_status(
        &self,
        call: &mut Call,
        a: CollectionArgs,
    ) -> Result<Value, String> {
        let root = self.resolve_write_root(a.collection.as_deref())?;
        let project = authoring::project_root(&root);
        if self.inner.cfg.trust_for(&root) != Trust::Full
            || self.inner.cfg.trust_for(&project) != Trust::Full
        {
            call.decision = "deny: project not trusted".into();
            return Err(format!(
                "protocol_status is only available in trusted projects: git reads the \
                 repository's configuration. Ask the user to start the server with `--trust {}` \
                 (rigel mcp install --trust), or to run `rigel protocol status {}` themselves.",
                project.display(),
                project.display()
            ));
        }
        let own = project.clone();
        let (s, red) = tokio::task::spawn_blocking(move || {
            (rigel_assure::freeze::status(&own), project_redactor(&own))
        })
        .await
        .map_err(|e| e.to_string())?;
        call.redactor = red;
        Ok(json!({
            "frozen": s.is_frozen(),
            "digest_mismatch": s.digest_mismatch,
            "error": s.error,
            "summary": s.headline(),
            "head": s.head,
            "frozen_tag": s.frozen_tag,
            "latest": s.latest,
            "changed_since_freeze": s.changed,
            "git_error": s.git_error,
            "note": "Freezing is done by a person: `rigel protocol freeze <project> --tag <name>` or the app. Agents cannot freeze.",
        }))
    }
}
