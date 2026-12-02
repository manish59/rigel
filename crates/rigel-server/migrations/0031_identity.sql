-- Lane S2 (identity): SAML 2.0 SP, SCIM 2.0, org groups, service accounts, OIDC presets.

ALTER TABLE sessions DROP CONSTRAINT IF EXISTS sessions_auth_method_check;
ALTER TABLE sessions ADD CONSTRAINT sessions_auth_method_check
    CHECK (auth_method IN ('password','oidc','github','google','microsoft','saml'));
ALTER TABLE api_tokens DROP CONSTRAINT IF EXISTS api_tokens_auth_method_check;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_auth_method_check
    CHECK (auth_method IN ('password','oidc','github','google','microsoft','saml'));

-- Memberships created by SCIM or by a group's role grant are managed by that source.
ALTER TABLE org_members DROP CONSTRAINT IF EXISTS org_members_source_check;
ALTER TABLE org_members ADD CONSTRAINT org_members_source_check
    CHECK (source IN ('manual','github_rule','scim','group','saml'));

-- ------------------------------------------------------------------ SAML
CREATE TABLE org_saml (
    org_id              uuid PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
    idp_entity_id       text NOT NULL,
    sso_url             text NOT NULL,
    idp_certs           text[] NOT NULL,          -- base64 DER signing certificates (public)
    allow_idp_initiated boolean NOT NULL DEFAULT false,
    jit_enabled         boolean NOT NULL DEFAULT true,
    jit_role            text NOT NULL DEFAULT 'viewer' CHECK (jit_role IN ('admin','member','viewer')),
    email_attribute     text NOT NULL DEFAULT 'email',
    name_attribute      text NOT NULL DEFAULT 'name',
    groups_attribute    text NOT NULL DEFAULT 'groups',
    updated_at          timestamptz NOT NULL DEFAULT now()
);

-- Outstanding SP-initiated AuthnRequests (single use, short lived).
CREATE TABLE saml_requests (
    request_id   text PRIMARY KEY,
    org_id       uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    binding_hash bytea NOT NULL,
    expires_at   timestamptz NOT NULL
);

-- Replay cache: assertion ids already consumed.
CREATE TABLE saml_seen_assertions (
    org_id         uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    assertion_hash bytea NOT NULL,
    expires_at     timestamptz NOT NULL,
    PRIMARY KEY (org_id, assertion_hash)
);

-- ------------------------------------------------------------------ groups
CREATE TABLE org_groups (
    id          uuid PRIMARY KEY,
    org_id      uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    name        text NOT NULL CHECK (length(name) BETWEEN 1 AND 200),
    source      text NOT NULL DEFAULT 'manual'
                CHECK (source IN ('manual','scim','saml','oidc','github')),
    external_id text,
    role        text CHECK (role IS NULL OR role IN ('admin','member','viewer')),
    created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX org_groups_name ON org_groups(org_id, lower(name));

CREATE TABLE org_group_members (
    group_id uuid NOT NULL REFERENCES org_groups(id) ON DELETE CASCADE,
    user_id  uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    org_id   uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    source   text NOT NULL DEFAULT 'manual'
             CHECK (source IN ('manual','scim','saml','oidc','github')),
    PRIMARY KEY (group_id, user_id)
);
CREATE INDEX org_group_members_user ON org_group_members(org_id, user_id);

-- IdP group name -> org group (SAML attribute values, OIDC claim values, GitHub org/team).
CREATE TABLE org_group_mappings (
    id             uuid PRIMARY KEY,
    org_id         uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    provider       text NOT NULL CHECK (provider IN ('saml','oidc','github')),
    external_group text NOT NULL CHECK (length(external_group) BETWEEN 1 AND 500),
    group_id       uuid NOT NULL REFERENCES org_groups(id) ON DELETE CASCADE,
    UNIQUE (org_id, provider, external_group, group_id)
);

-- ------------------------------------------------------------------ OIDC presets
CREATE TABLE org_oidc_groups (
    org_id       uuid PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
    preset       text NOT NULL,
    groups_claim text NOT NULL
);

-- ------------------------------------------------------------------ SCIM
CREATE TABLE org_scim (
    org_id       uuid PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
    enabled      boolean NOT NULL DEFAULT true,
    default_role text NOT NULL DEFAULT 'viewer' CHECK (default_role IN ('admin','member','viewer'))
);

CREATE TABLE scim_tokens (
    id           uuid PRIMARY KEY,
    org_id       uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    name         text NOT NULL,
    prefix       text NOT NULL,
    token_hash   bytea NOT NULL UNIQUE,           -- SHA-256 of the secret
    created_by   uuid REFERENCES users(id) ON DELETE SET NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    expires_at   timestamptz,
    last_used_at timestamptz
);
CREATE INDEX scim_tokens_org ON scim_tokens(org_id);

CREATE TABLE scim_users (
    id           uuid PRIMARY KEY,
    org_id       uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    user_id      uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    user_name    text NOT NULL,
    external_id  text,
    active       boolean NOT NULL DEFAULT true,
    created_user boolean NOT NULL,                -- the account was created by SCIM for this org
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    UNIQUE (org_id, user_id)
);
CREATE UNIQUE INDEX scim_users_name ON scim_users(org_id, lower(user_name));

-- ------------------------------------------------------------------ service accounts
CREATE TABLE service_accounts (
    id          uuid PRIMARY KEY,
    org_id      uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    user_id     uuid NOT NULL UNIQUE REFERENCES users(id) ON DELETE CASCADE,
    name        text NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    description text NOT NULL DEFAULT '',
    role        text NOT NULL CHECK (role IN ('admin','member','viewer')),
    created_by  uuid REFERENCES users(id) ON DELETE SET NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    disabled_at timestamptz
);
CREATE UNIQUE INDEX service_accounts_name ON service_accounts(org_id, lower(name));
ALTER TABLE api_tokens ADD COLUMN service_account_id uuid REFERENCES service_accounts(id) ON DELETE CASCADE;
CREATE INDEX api_tokens_sa ON api_tokens(service_account_id) WHERE service_account_id IS NOT NULL;
