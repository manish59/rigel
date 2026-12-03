-- srv.jobs / srv.agents / srv.runner-security / srv.artifacts: control plane for private runners.

-- Org-wide job settings (concurrency, artifact retention, runner policy).
CREATE TABLE org_job_settings (
    org_id                  uuid PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
    max_concurrent          integer NOT NULL DEFAULT 10 CHECK (max_concurrent BETWEEN 0 AND 10000),
    artifact_retention_days integer NOT NULL DEFAULT 30 CHECK (artifact_retention_days BETWEEN 1 AND 3650),
    policy_toml             text NOT NULL DEFAULT '' CHECK (length(policy_toml) <= 65536),
    updated_at              timestamptz NOT NULL DEFAULT now()
);

-- Workspaces whose collections may run with scripts on runners (otherwise Restricted trust).
CREATE TABLE workspace_runner_settings (
    workspace_id uuid PRIMARY KEY REFERENCES workspaces(id) ON DELETE CASCADE,
    org_id       uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    trusted      boolean NOT NULL DEFAULT false
);

-- One-time, org-scoped registration tokens (stored hashed).
CREATE TABLE runner_registration_tokens (
    id         uuid PRIMARY KEY,
    org_id     uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    token_hash bytea NOT NULL UNIQUE,
    labels     text[] NOT NULL DEFAULT '{}',
    created_by uuid REFERENCES users(id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    used_at    timestamptz
);

-- Runner identities. The runner token is stored only as a SHA-256 hash.
CREATE TABLE runners (
    id                uuid PRIMARY KEY,
    org_id            uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    name              text NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    labels            text[] NOT NULL DEFAULT '{}',
    token_hash        bytea NOT NULL UNIQUE,
    status            text NOT NULL DEFAULT 'active'
                      CHECK (status IN ('active','draining','disabled','revoked')),
    version           text NOT NULL DEFAULT '',
    created_at        timestamptz NOT NULL DEFAULT now(),
    last_heartbeat_at timestamptz
);
CREATE INDEX runners_org_idx ON runners (org_id);

-- Content-addressed collection snapshots (a JSON bundle of collection files).
CREATE TABLE job_snapshots (
    org_id       uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    hash         text NOT NULL CHECK (hash ~ '^[0-9a-f]{64}$'),
    workspace_id uuid NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    size         integer NOT NULL,
    data         bytea NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, workspace_id, hash)
);

CREATE TABLE job_schedules (
    id           uuid PRIMARY KEY,
    org_id       uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    workspace_id uuid NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name         text NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    cron         text NOT NULL,
    template     jsonb NOT NULL,
    enabled      boolean NOT NULL DEFAULT true,
    next_run_at  timestamptz NOT NULL,
    last_run_at  timestamptz,
    created_by   uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at   timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX job_schedules_due_idx ON job_schedules (next_run_at) WHERE enabled;

CREATE TABLE jobs (
    id               uuid PRIMARY KEY,
    org_id           uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    workspace_id     uuid NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    snapshot_hash    text NOT NULL,
    environment      text,
    options          jsonb NOT NULL DEFAULT '{}',
    secret_refs      text[] NOT NULL DEFAULT '{}',
    labels           text[] NOT NULL DEFAULT '{}',
    state            text NOT NULL DEFAULT 'queued'
                     CHECK (state IN ('queued','claimed','running','succeeded','failed','cancelled','timed_out')),
    attempt          integer NOT NULL DEFAULT 0,
    max_attempts     integer NOT NULL DEFAULT 1 CHECK (max_attempts BETWEEN 1 AND 10),
    backoff_secs     integer NOT NULL DEFAULT 5 CHECK (backoff_secs BETWEEN 0 AND 3600),
    run_after        timestamptz NOT NULL DEFAULT now(),
    deadline_secs    integer NOT NULL DEFAULT 900 CHECK (deadline_secs BETWEEN 1 AND 86400),
    deadline_at      timestamptz,
    idempotency_key  text CHECK (length(idempotency_key) <= 200),
    runner_id        uuid REFERENCES runners(id) ON DELETE SET NULL,
    lease_expires_at timestamptz,
    cancel_requested boolean NOT NULL DEFAULT false,
    error            text,
    error_kind       text,
    summary          jsonb,
    schedule_id      uuid REFERENCES job_schedules(id) ON DELETE SET NULL,
    created_by       uuid REFERENCES users(id) ON DELETE SET NULL,
    created_at       timestamptz NOT NULL DEFAULT now(),
    claimed_at       timestamptz,
    started_at       timestamptz,
    finished_at      timestamptz,
    FOREIGN KEY (org_id, workspace_id, snapshot_hash)
        REFERENCES job_snapshots (org_id, workspace_id, hash)
);
CREATE UNIQUE INDEX jobs_idem_idx ON jobs (org_id, idempotency_key) WHERE idempotency_key IS NOT NULL;
CREATE INDEX jobs_queue_idx ON jobs (org_id, run_after) WHERE state = 'queued';
CREATE INDEX jobs_active_idx ON jobs (org_id) WHERE state IN ('claimed','running');
CREATE INDEX jobs_ws_idx ON jobs (workspace_id, created_at DESC);

CREATE TABLE job_logs (
    id      bigserial PRIMARY KEY,
    job_id  uuid NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    attempt integer NOT NULL,
    ts      timestamptz NOT NULL DEFAULT now(),
    line    text NOT NULL
);
CREATE INDEX job_logs_job_idx ON job_logs (job_id, id);

CREATE TABLE job_artifacts (
    id           uuid PRIMARY KEY,
    org_id       uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    workspace_id uuid NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    job_id       uuid NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    name         text NOT NULL,
    kind         text NOT NULL,
    content_type text NOT NULL,
    size         bigint NOT NULL,
    sha256       text NOT NULL,
    data         bytea,
    created_at   timestamptz NOT NULL DEFAULT now(),
    expires_at   timestamptz NOT NULL
);
CREATE INDEX job_artifacts_job_idx ON job_artifacts (job_id);
CREATE INDEX job_artifacts_expiry_idx ON job_artifacts (expires_at);

-- Workspace secrets delivered to runners at claim time (AES-GCM, AAD = org|workspace|name).
CREATE TABLE runner_secrets (
    org_id       uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    workspace_id uuid NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    name         text NOT NULL CHECK (name ~ '^[A-Za-z0-9_.-]{1,100}$'),
    ciphertext   bytea NOT NULL,
    updated_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (workspace_id, name)
);
