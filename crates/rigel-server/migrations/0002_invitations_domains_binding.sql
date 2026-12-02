-- Security hardening: consented membership (invitations), verified domains and
-- identity binding of sessions / API tokens to the authenticating OIDC issuer.

-- Accounts created by password signup are not email-verified; SSO-provisioned ones are.
ALTER TABLE users ADD COLUMN email_verified boolean NOT NULL DEFAULT false;
UPDATE users SET email_verified = true WHERE oidc_sub IS NOT NULL;

-- Sessions and tokens remember which IdP authenticated them.
ALTER TABLE sessions ADD COLUMN oidc_issuer text;
UPDATE sessions s SET oidc_issuer = u.oidc_issuer
    FROM users u WHERE u.id = s.user_id AND s.auth_method = 'oidc';

ALTER TABLE api_tokens ADD COLUMN auth_method text NOT NULL DEFAULT 'password'
    CHECK (auth_method IN ('password','oidc'));
ALTER TABLE api_tokens ADD COLUMN oidc_issuer text;

-- Tokens that existed when an org enabled SSO enforcement are unusable for that org.
CREATE TABLE token_sso_blocks (
    token_id uuid NOT NULL REFERENCES api_tokens(id) ON DELETE CASCADE,
    org_id   uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    PRIMARY KEY (token_id, org_id)
);

-- Invitations: membership exists only after the invitee accepts while logged in.
CREATE TABLE org_invitations (
    id         uuid PRIMARY KEY,
    org_id     uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    email      text NOT NULL CHECK (email = lower(email)),
    role       text NOT NULL CHECK (role IN ('owner','admin','member','viewer')),
    token_hash bytea NOT NULL UNIQUE,         -- SHA-256 of the single-use secret
    invited_by uuid REFERENCES users(id) ON DELETE SET NULL,
    status     text NOT NULL DEFAULT 'pending'
               CHECK (status IN ('pending','accepted','declined','revoked')),
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL
);
CREATE UNIQUE INDEX org_invitations_pending ON org_invitations(org_id, email) WHERE status = 'pending';
CREATE INDEX org_invitations_email ON org_invitations(email) WHERE status = 'pending';

-- Per-org domains with a DNS TXT ownership challenge (`_rigel-challenge.<domain>`).
CREATE TABLE org_domains (
    org_id      uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    domain      text NOT NULL CHECK (domain = lower(domain)),
    challenge   text NOT NULL,
    verified_at timestamptz,
    created_at  timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, domain)
);
CREATE INDEX org_domains_verified ON org_domains(domain) WHERE verified_at IS NOT NULL;

-- An SSO flow started by a logged-in user to link an IdP identity to their account.
ALTER TABLE oidc_flows ADD COLUMN connect_user_id uuid REFERENCES users(id) ON DELETE CASCADE;

-- Least privilege: when the runtime role `rigel_app` exists (see deploy/postgres-init),
-- it may read and write everything except rewrite the audit log.
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'rigel_app') THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO rigel_app;
        REVOKE UPDATE, DELETE, TRUNCATE ON audit_log FROM rigel_app;
        GRANT USAGE ON SCHEMA public TO rigel_app;
    END IF;
END
$$;
