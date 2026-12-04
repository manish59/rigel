//! The failed-request view: classify the raw transport error into a friendly
//! category with a hint, keep the raw chain behind a disclosure.

/// What kind of failure it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    /// The host name did not resolve.
    Dns,
    /// Nothing listening, or the connection was reset or refused.
    Connect,
    /// Certificate or handshake problem.
    Tls,
    /// No answer in time.
    Timeout,
    /// The user cancelled.
    Cancelled,
    /// The URL or request was invalid before sending.
    Invalid,
    /// A script or policy stopped it.
    Blocked,
    /// Not sent: the request's OAuth 2.0 grant signs in through a browser
    /// and there is no token yet ("Get new token" fixes it).
    SignIn,
    /// Not sent: a `{{variable}}` is not set and nothing can set it. The raw
    /// text is the message (it names the variables).
    Unset,
    /// Anything else.
    Other,
}

/// A classified error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    /// Category.
    pub category: Category,
    /// Short title.
    pub title: &'static str,
    /// One-line explanation.
    pub message: &'static str,
    /// What to try next.
    pub hint: &'static str,
}

/// Classify a raw error message (the engine's `Display` chain).
pub fn classify(raw: &str) -> Info {
    let l = raw.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| l.contains(n));
    let (category, title, message, hint) = if l.contains("not set. select an environment") {
        (
            Category::Unset,
            "Variable not set",
            "",
            "Nothing was sent. Set it in the active environment, the collection or globals, or from a pre-request script.",
        )
    } else if l.contains(rigel_engine::auth::oauth2::NEEDS_LOGIN) {
        (
            Category::SignIn,
            "Sign-in needed",
            "This request uses an OAuth 2.0 grant that signs in through the browser, and there is no token for it yet.",
            "Click Get new token to sign in, then send again. Later sends refresh the token on their own.",
        )
    } else if l == "cancelled" {
        (
            Category::Cancelled,
            "Request cancelled",
            "The request was stopped before a response arrived.",
            "Press Send to run it again.",
        )
    } else if has(&["timed out", "timeout", "deadline has elapsed"]) {
        (
            Category::Timeout,
            "The server did not answer in time",
            "The request timed out before a response arrived.",
            "Check that the server is running and reachable, or raise the timeout in the request's Settings.",
        )
    } else if has(&[
        "dns error",
        "failed to lookup",
        "name or service not known",
        "nodename nor servname",
        "no such host",
        "could not resolve",
        "no address associated",
    ]) {
        (
            Category::Dns,
            "Host name not found",
            "The host name in the URL could not be resolved.",
            "Check the URL for typos, and that the environment's base URL variable is set.",
        )
    } else if has(&[
        "certificate",
        "tls",
        "ssl",
        "handshake",
        "invalid peer",
        "unknown issuer",
    ]) {
        (
            Category::Tls,
            "Secure connection failed",
            "The TLS handshake or certificate check failed.",
            "For a test server with a self-signed certificate, turn off certificate verification in the request's Settings or add its CA.",
        )
    } else if has(&[
        "connection refused",
        "connect error",
        "tcp connect",
        "connection reset",
        "network is unreachable",
        "no route to host",
        "error trying to connect",
        "broken pipe",
    ]) {
        (
            Category::Connect,
            "Could not connect to the server",
            "Nothing accepted the connection at that address and port.",
            "Check that the server is running, the port is right, and the environment points at it.",
        )
    } else if has(&[
        "invalid request",
        "invalid url",
        "relative url",
        "builder error",
        "url",
    ]) {
        (
            Category::Invalid,
            "The request is not valid",
            "Rigel could not build a request from the URL or settings.",
            "Check the URL (it needs a scheme such as https://) and any unresolved {{variables}}.",
        )
    } else if has(&["blocked", "refused by", "not allowed", "restricted"]) {
        (
            Category::Blocked,
            "The request was blocked",
            "A policy or the workspace's trust level stopped this request.",
            "Trust the collection, or review the guard settings for this workspace.",
        )
    } else {
        (
            Category::Other,
            "Request failed",
            "The request did not complete.",
            "Open the details below for the full error.",
        )
    };
    Info {
        category,
        title,
        message,
        hint,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_variable_is_its_own_category() {
        let i = classify("Variable token is not set. Select an environment or define it.");
        assert_eq!(i.category, Category::Unset);
        let i = classify("Variables a, b are not set. Select an environment or define them.");
        assert_eq!(i.category, Category::Unset);
    }

    fn cat(raw: &str) -> Category {
        classify(raw).category
    }

    #[test]
    fn refused_connection_is_connect() {
        assert_eq!(
            cat(
                "error sending request: client error (Connect): tcp connect error: Connection refused (os error 61)"
            ),
            Category::Connect
        );
    }

    #[test]
    fn dns_failures() {
        assert_eq!(
            cat(
                "error sending request: client error (Connect): dns error: failed to lookup address information: nodename nor servname provided"
            ),
            Category::Dns
        );
    }

    #[test]
    fn tls_and_timeout_and_cancel() {
        assert_eq!(
            cat("invalid peer certificate: UnknownIssuer"),
            Category::Tls
        );
        assert_eq!(cat("request timed out after 5000 ms"), Category::Timeout);
        assert_eq!(cat("Cancelled"), Category::Cancelled);
    }

    #[test]
    fn oauth_without_token_asks_for_sign_in() {
        let i = classify(
            "auth config: oauth2 authorization_code grant needs an interactive login; run with --interactive or set refresh_token",
        );
        assert_eq!(i.category, Category::SignIn);
        assert!(i.hint.contains("Get new token"));
    }

    #[test]
    fn unknown_errors_fall_back() {
        let i = classify("something odd");
        assert_eq!(i.category, Category::Other);
        assert!(!i.hint.is_empty());
    }

    #[test]
    fn every_category_has_text() {
        for raw in [
            "refused",
            "timed out",
            "dns error",
            "certificate",
            "invalid url",
        ] {
            let i = classify(raw);
            assert!(!i.title.is_empty() && !i.message.is_empty() && !i.hint.is_empty());
        }
    }
}
