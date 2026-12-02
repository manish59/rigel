-- Security hardening of GitHub rules, identities and SSO (review S1, findings F1-F14).

-- F2: a rule membership that is (or became) an owner is a manual one; sync never touches it.
UPDATE org_members SET source = 'manual' WHERE source = 'github_rule' AND role = 'owner';

-- F3 + F11: rules match GitHub's numeric ids on one specific GitHub host. Names stay for display.
-- Legacy rows have NULL ids/host: they match nothing until a sync re-resolves them through
-- the creating owner's own GitHub token (fail closed).
ALTER TABLE github_rules ADD COLUMN github_org_id bigint;
ALTER TABLE github_rules ADD COLUMN team_id bigint;
ALTER TABLE github_rules ADD COLUMN github_host text;

-- F11: an identity's subject is only unique per provider *and* host (GHES vs github.com).
-- Legacy GitHub rows keep host '' and are adopted by the configured host on the next login.
ALTER TABLE identities ADD COLUMN host text NOT NULL DEFAULT '';
ALTER TABLE identities DROP CONSTRAINT identities_provider_subject_key;
ALTER TABLE identities ADD CONSTRAINT identities_provider_host_subject_key UNIQUE (provider, host, subject);

-- F1/F5: which rules justify a rule-sourced membership (so deleting a rule can revoke
-- without a live GitHub token) and which GitHub orgs each user was last seen in (so a sync
-- only evaluates users that can match the org's rules).
CREATE TABLE github_rule_grants (
    rule_id uuid NOT NULL REFERENCES github_rules(id) ON DELETE CASCADE,
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    PRIMARY KEY (rule_id, user_id)
);
CREATE INDEX github_rule_grants_user ON github_rule_grants(user_id);
CREATE TABLE github_user_orgs (
    user_id       uuid   NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    github_org_id bigint NOT NULL,
    PRIMARY KEY (user_id, github_org_id)
);
CREATE INDEX github_user_orgs_org ON github_user_orgs(github_org_id);
ALTER TABLE github_tokens ADD COLUMN last_sync_at timestamptz;
-- Throttle for the owner-triggered sync.
ALTER TABLE orgs ADD COLUMN github_sync_at timestamptz;

-- F6: sessions and tokens remember which org's SSO configuration minted them.
ALTER TABLE sessions ADD COLUMN oidc_org_id uuid;
ALTER TABLE api_tokens ADD COLUMN oidc_org_id uuid;

-- F7: `identities` is the single source of truth for per-org SSO identities. Copy anything
-- written to the old columns after migration 0003, then stop using the columns (they stay,
-- NULL, so the migration is non-destructive and can be rolled back by the previous binary).
INSERT INTO identities (id, user_id, provider, subject, email, email_verified)
SELECT gen_random_uuid(), id, 'oidc:' || oidc_issuer, oidc_sub, email, email_verified
FROM users WHERE oidc_issuer IS NOT NULL AND oidc_sub IS NOT NULL
ON CONFLICT DO NOTHING;
UPDATE users SET oidc_issuer = NULL, oidc_sub = NULL
WHERE oidc_issuer IS NOT NULL OR oidc_sub IS NOT NULL;
