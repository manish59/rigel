-- Operator-configured sign-in providers (GitHub, Google, Microsoft) and GitHub-mapped access.

-- Accounts are keyed by the provider's stable subject, never by email.
CREATE TABLE identities (
    id             uuid PRIMARY KEY,
    user_id        uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider       text NOT NULL,           -- github | google | microsoft | oidc:<issuer>
    subject        text NOT NULL,           -- GitHub numeric id / OIDC sub (never a login name)
    login          text,                    -- display only; may change
    email          text,                    -- display / invitations only
    email_verified boolean NOT NULL DEFAULT false,
    created_at     timestamptz NOT NULL DEFAULT now(),
    UNIQUE (provider, subject)
);
CREATE UNIQUE INDEX identities_user_provider ON identities(user_id, provider);

-- Per-org OIDC identities from the previous design move into the identity table.
INSERT INTO identities (id, user_id, provider, subject, email, email_verified)
SELECT gen_random_uuid(), id, 'oidc:' || oidc_issuer, oidc_sub, email, email_verified
FROM users WHERE oidc_issuer IS NOT NULL AND oidc_sub IS NOT NULL;

-- Sessions and tokens may now be minted by the platform providers.
ALTER TABLE sessions DROP CONSTRAINT IF EXISTS sessions_auth_method_check;
ALTER TABLE sessions ADD CONSTRAINT sessions_auth_method_check
    CHECK (auth_method IN ('password','oidc','github','google','microsoft'));
ALTER TABLE api_tokens DROP CONSTRAINT IF EXISTS api_tokens_auth_method_check;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_auth_method_check
    CHECK (auth_method IN ('password','oidc','github','google','microsoft'));

-- In-flight platform logins (single use, short lived).
CREATE TABLE login_flows (
    state_hash      bytea PRIMARY KEY,
    provider        text NOT NULL,
    nonce           text NOT NULL,
    pkce_verifier   text NOT NULL,
    binding_hash    bytea NOT NULL,
    connect_user_id uuid REFERENCES users(id) ON DELETE CASCADE,
    expires_at      timestamptz NOT NULL
);

-- GitHub access token, AES-GCM encrypted, kept for rule sync only.
CREATE TABLE github_tokens (
    user_id          uuid PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    access_token_enc bytea NOT NULL,
    updated_at       timestamptz NOT NULL DEFAULT now()
);

-- Memberships created by a GitHub rule are managed by sync; manual ones never are.
ALTER TABLE org_members ADD COLUMN source text NOT NULL DEFAULT 'manual'
    CHECK (source IN ('manual','github_rule'));

CREATE TABLE github_rules (
    id         uuid PRIMARY KEY,
    org_id     uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    github_org text NOT NULL CHECK (github_org = lower(github_org)),
    team       text CHECK (team IS NULL OR team = lower(team)),
    role       text NOT NULL CHECK (role IN ('admin','member','viewer')),
    created_by uuid REFERENCES users(id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX github_rules_unique ON github_rules(org_id, github_org, coalesce(team, ''));
