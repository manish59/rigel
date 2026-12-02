-- Wave 9 lane S7: typed audit events, retention anchors, SIEM sinks and outbox, secret-scan policy.

-- Typed event fields. Existing rows keep hash version 1 (legacy fields only).
ALTER TABLE audit_log
    ADD COLUMN v          smallint NOT NULL DEFAULT 1,
    ADD COLUMN event      text NOT NULL DEFAULT '',
    ADD COLUMN category   text NOT NULL DEFAULT '',
    ADD COLUMN outcome    text NOT NULL DEFAULT '',
    ADD COLUMN target     text NOT NULL DEFAULT '',
    ADD COLUMN user_agent text NOT NULL DEFAULT '',
    ADD COLUMN request_id text NOT NULL DEFAULT '';

CREATE INDEX audit_log_search ON audit_log (chain_id, category, seq DESC);
CREATE INDEX audit_log_time ON audit_log (chain_id, ts_micros);

-- The append-only trigger still forbids UPDATE and TRUNCATE. DELETE is allowed only inside the
-- retention purge, which sets rigel.audit_purge for its own transaction and records an anchor
-- (below) so the remaining chain keeps verifying.
CREATE OR REPLACE FUNCTION audit_log_immutable() RETURNS trigger AS $$
BEGIN
    IF TG_OP = 'DELETE' AND current_setting('rigel.audit_purge', true) = 'on' THEN
        RETURN OLD;
    END IF;
    RAISE EXCEPTION 'audit_log is append-only';
END;
$$ LANGUAGE plpgsql;

-- Last purged record of a chain: verification and appends continue from here.
CREATE TABLE audit_anchors (
    chain_id     uuid PRIMARY KEY,
    seq          bigint NOT NULL,
    hash         bytea NOT NULL,
    purged_count bigint NOT NULL DEFAULT 0,
    updated_at   timestamptz NOT NULL DEFAULT now()
);

-- Per-org retention. NULL days = keep forever. A legal hold blocks every deletion.
CREATE TABLE org_retention (
    org_id              uuid PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
    audit_days          integer CHECK (audit_days IS NULL OR audit_days >= 30),
    run_days            integer CHECK (run_days IS NULL OR run_days >= 1),
    artifact_days       integer CHECK (artifact_days IS NULL OR artifact_days >= 1),
    export_before_purge boolean NOT NULL DEFAULT false,
    legal_hold          boolean NOT NULL DEFAULT false,
    hold_reason         text NOT NULL DEFAULT '',
    hold_set_by         uuid,
    hold_set_at         timestamptz,
    updated_at          timestamptz NOT NULL DEFAULT now()
);

-- Per-org SIEM sinks. `config` holds non-secret settings; credentials are AES-GCM encrypted.
CREATE TABLE siem_sinks (
    id         uuid PRIMARY KEY,
    org_id     uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    kind       text NOT NULL CHECK (kind IN ('syslog','webhook','splunk','otlp','s3')),
    name       text NOT NULL,
    config     jsonb NOT NULL,
    secret_enc bytea,
    enabled    boolean NOT NULL DEFAULT true,
    created_by uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (org_id, name)
);

-- Transactional outbox: written in the same transaction as the audit record.
CREATE TABLE siem_outbox (
    id              bigserial PRIMARY KEY,
    sink_id         uuid NOT NULL REFERENCES siem_sinks(id) ON DELETE CASCADE,
    org_id          uuid NOT NULL,
    event_id        text NOT NULL,
    payload         jsonb NOT NULL,
    attempts        integer NOT NULL DEFAULT 0,
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    last_error      text NOT NULL DEFAULT '',
    created_at      timestamptz NOT NULL DEFAULT now(),
    UNIQUE (sink_id, event_id)
);
CREATE INDEX siem_outbox_due ON siem_outbox (next_attempt_at);

-- Events that exhausted their retries. Requeue through the API after fixing the sink.
CREATE TABLE siem_dead_letter (
    id         bigserial PRIMARY KEY,
    sink_id    uuid NOT NULL,
    org_id     uuid NOT NULL,
    event_id   text NOT NULL,
    payload    jsonb NOT NULL,
    attempts   integer NOT NULL,
    last_error text NOT NULL DEFAULT '',
    dead_at    timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX siem_dead_letter_org ON siem_dead_letter (org_id, id DESC);

-- What the server does when an upload or sync contains a detected secret.
CREATE TABLE org_scan_policy (
    org_id     uuid PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
    mode       text NOT NULL DEFAULT 'warn' CHECK (mode IN ('off','warn','block')),
    updated_at timestamptz NOT NULL DEFAULT now()
);
