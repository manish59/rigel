-- ent.domain: invite controls and verified-domain capture.
ALTER TABLE orgs ADD COLUMN invite_by text NOT NULL DEFAULT 'admin'
    CHECK (invite_by IN ('admin','owner'));
ALTER TABLE orgs ADD COLUMN domain_capture boolean NOT NULL DEFAULT false;
