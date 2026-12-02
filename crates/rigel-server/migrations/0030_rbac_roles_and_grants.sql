-- ent.rbac / ent.resource-perms: the full role set and per-resource grants.
--
-- Roles: owner, admin, team_admin, member (the developer role; `developer` is accepted as
-- an API alias and normalised to `member`, so no data needs rewriting), viewer, auditor,
-- service_account.

ALTER TABLE org_members DROP CONSTRAINT IF EXISTS org_members_role_check;
ALTER TABLE org_members ADD CONSTRAINT org_members_role_check
    CHECK (role IN ('owner','admin','team_admin','member','viewer','auditor','service_account'));

ALTER TABLE org_invitations DROP CONSTRAINT IF EXISTS org_invitations_role_check;
ALTER TABLE org_invitations ADD CONSTRAINT org_invitations_role_check
    CHECK (role IN ('owner','admin','team_admin','member','viewer','auditor','service_account'));

-- JIT-provisioned members may take any role except owner.
ALTER TABLE org_oidc DROP CONSTRAINT IF EXISTS org_oidc_jit_role_check;
ALTER TABLE org_oidc ADD CONSTRAINT org_oidc_jit_role_check
    CHECK (jit_role IN ('admin','team_admin','member','viewer','auditor'));

ALTER TABLE github_rules DROP CONSTRAINT IF EXISTS github_rules_role_check;
ALTER TABLE github_rules ADD CONSTRAINT github_rules_role_check
    CHECK (role IN ('admin','team_admin','member','viewer','auditor'));

-- A team may be granted workspace `admin`; it only takes effect for team_admin members
-- of that team. Users are never granted `admin` directly.
ALTER TABLE workspace_teams DROP CONSTRAINT IF EXISTS workspace_teams_role_check;
ALTER TABLE workspace_teams ADD CONSTRAINT workspace_teams_role_check
    CHECK (role IN ('admin','editor','viewer'));

-- Per-resource grants for collections, environments, secrets and runners. The resource
-- tables themselves belong to later lanes, so there is no foreign key on resource_id;
-- lanes that delete a resource call `rbac::grants::purge`.
CREATE TABLE resource_grants (
    org_id       uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    workspace_id uuid REFERENCES workspaces(id) ON DELETE CASCADE,
    kind         text NOT NULL CHECK (kind IN ('collection','environment','secret','runner')),
    resource_id  uuid NOT NULL,
    grantee_kind text NOT NULL CHECK (grantee_kind IN ('user','team')),
    grantee_id   uuid NOT NULL,
    role         text NOT NULL CHECK (role IN ('viewer','editor')),
    created_by   uuid REFERENCES users(id) ON DELETE SET NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, kind, resource_id, grantee_kind, grantee_id),
    CHECK ((kind = 'runner') = (workspace_id IS NULL))
);
CREATE INDEX resource_grants_grantee ON resource_grants(grantee_kind, grantee_id);

-- Grants die with their grantee: a removed member or deleted team leaves nothing behind
-- that could resurface if the id is ever re-added.
CREATE FUNCTION resource_grants_drop_team() RETURNS trigger AS $$
BEGIN
    DELETE FROM resource_grants WHERE grantee_kind = 'team' AND grantee_id = OLD.id;
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER teams_drop_grants AFTER DELETE ON teams
    FOR EACH ROW EXECUTE FUNCTION resource_grants_drop_team();

CREATE FUNCTION resource_grants_drop_member() RETURNS trigger AS $$
BEGIN
    DELETE FROM resource_grants
     WHERE org_id = OLD.org_id AND grantee_kind = 'user' AND grantee_id = OLD.user_id;
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;
CREATE TRIGGER org_members_drop_grants AFTER DELETE ON org_members
    FOR EACH ROW EXECUTE FUNCTION resource_grants_drop_member();

-- The runtime role (see 0002) gets the new table too.
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'rigel_app') THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON resource_grants TO rigel_app;
    END IF;
END
$$;
