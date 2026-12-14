-- Execution runners (docs/RUNNERS.md). Applied only when fullrepo.runners.enabled is on, and
-- idempotent: every start applies it again. Not a numbered migration on purpose: a server image
-- without these files would refuse a database that has a migration it does not know, which would
-- break the image-switch rollback (docs/AI-CODING-S2-REPORT.md). Times are UTC.
CREATE TABLE IF NOT EXISTS fullrepo_runner_enrollments (
    token_hash     bytea PRIMARY KEY,          -- SHA-256; the token itself is shown once
    user_id        bigint NOT NULL REFERENCES fullrepo_users(id),
    name           varchar(100) NOT NULL,
    repository_ids bigint[] NOT NULL,
    expires_at     timestamp NOT NULL,
    used_at        timestamp
);

CREATE TABLE IF NOT EXISTS fullrepo_runners (
    id           varchar(40) PRIMARY KEY,
    user_id      bigint NOT NULL REFERENCES fullrepo_users(id),   -- owner; runners are private
    name         varchar(100) NOT NULL,
    public_key   varchar(64) NOT NULL UNIQUE,
    kind         varchar(32) NOT NULL,
    version      varchar(50) NOT NULL,
    capabilities jsonb NOT NULL,
    host         jsonb NOT NULL,
    created_at   timestamp NOT NULL,
    last_seen_at timestamp,
    revoked_at   timestamp
);
CREATE INDEX IF NOT EXISTS runners_user_idx ON fullrepo_runners (user_id);

-- The repositories whose code the owner lets this runner execute.
CREATE TABLE IF NOT EXISTS fullrepo_runner_repositories (
    runner_id     varchar(40) NOT NULL REFERENCES fullrepo_runners(id) ON DELETE CASCADE,
    repository_id bigint NOT NULL REFERENCES fullrepo_repositories(id) ON DELETE CASCADE,
    PRIMARY KEY (runner_id, repository_id)
);

CREATE TABLE IF NOT EXISTS fullrepo_workspaces (
    id              varchar(40) PRIMARY KEY,
    repository_id   bigint NOT NULL REFERENCES fullrepo_repositories(id) ON DELETE CASCADE,
    user_id         bigint NOT NULL REFERENCES fullrepo_users(id),
    task_token_id   bigint,                     -- set when a task token created it; no FK, tokens are purged
    runner_id       varchar(40) NOT NULL REFERENCES fullrepo_runners(id),
    profile         varchar(50) NOT NULL,
    status          varchar(16) NOT NULL CHECK (status IN
                        ('creating','ready','failed','destroying','destroyed','expired')),
    limits          jsonb,
    error           varchar(600),
    idempotency_key varchar(100),
    created_at      timestamp NOT NULL,
    expires_at      timestamp NOT NULL,
    finished_at     timestamp
);
CREATE UNIQUE INDEX IF NOT EXISTS workspaces_idempotency_idx
    ON fullrepo_workspaces (user_id, idempotency_key) WHERE idempotency_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS workspaces_open_idx
    ON fullrepo_workspaces (runner_id) WHERE status IN ('creating','ready','destroying');

CREATE TABLE IF NOT EXISTS fullrepo_executions (
    id                  varchar(40) PRIMARY KEY,
    workspace_id        varchar(40) NOT NULL REFERENCES fullrepo_workspaces(id) ON DELETE CASCADE,
    runner_id           varchar(40) NOT NULL,
    command             text NOT NULL,
    timeout_seconds     integer NOT NULL,
    status              varchar(16) NOT NULL CHECK (status IN
                            ('running','completed','failed','timed_out','cancelled','lost')),
    exit_code           integer,
    error               varchar(600),
    duration_ms         bigint,
    log_bytes           bigint NOT NULL DEFAULT 0,
    log_truncated       boolean NOT NULL DEFAULT false,
    last_seq            bigint NOT NULL DEFAULT 0,
    idempotency_key     varchar(100),
    cancel_requested_at timestamp,
    lease_expires_at    timestamp NOT NULL,
    created_at          timestamp NOT NULL,
    finished_at         timestamp
);
-- One execution at a time per workspace.
CREATE UNIQUE INDEX IF NOT EXISTS executions_running_idx
    ON fullrepo_executions (workspace_id) WHERE status='running';
CREATE UNIQUE INDEX IF NOT EXISTS executions_idempotency_idx
    ON fullrepo_executions (workspace_id, idempotency_key) WHERE idempotency_key IS NOT NULL;

CREATE TABLE IF NOT EXISTS fullrepo_execution_logs (
    execution_id varchar(40) NOT NULL REFERENCES fullrepo_executions(id) ON DELETE CASCADE,
    seq          bigint NOT NULL,
    stream       varchar(6) NOT NULL CHECK (stream IN ('stdout','stderr')),
    text         text NOT NULL,
    PRIMARY KEY (execution_id, seq)
);

-- S2: key rotation, pause, acknowledgement, network policy.
ALTER TABLE fullrepo_runners ADD COLUMN IF NOT EXISTS next_public_key varchar(64);
ALTER TABLE fullrepo_runners ADD COLUMN IF NOT EXISTS key_rotated_at timestamp;
ALTER TABLE fullrepo_runners ADD COLUMN IF NOT EXISTS paused_at timestamp;
ALTER TABLE fullrepo_executions ADD COLUMN IF NOT EXISTS accepted_at timestamp;
ALTER TABLE fullrepo_workspaces ADD COLUMN IF NOT EXISTS network varchar(16) NOT NULL DEFAULT 'none';
CREATE INDEX IF NOT EXISTS executions_created_idx ON fullrepo_executions (created_at);
CREATE INDEX IF NOT EXISTS workspaces_finished_idx ON fullrepo_workspaces (finished_at) WHERE finished_at IS NOT NULL;

-- S3: workspaces from a repository commit, execution options. Additive: an older server ignores them.
ALTER TABLE fullrepo_workspaces ADD COLUMN IF NOT EXISTS source_ref text;
ALTER TABLE fullrepo_workspaces ADD COLUMN IF NOT EXISTS branch text;          -- where commits go by default
ALTER TABLE fullrepo_workspaces ADD COLUMN IF NOT EXISTS base_commit varchar(64); -- what changes are compared with
ALTER TABLE fullrepo_workspaces ADD COLUMN IF NOT EXISTS source jsonb;          -- files and bytes written at creation
ALTER TABLE fullrepo_executions ADD COLUMN IF NOT EXISTS working_directory text;
ALTER TABLE fullrepo_executions ADD COLUMN IF NOT EXISTS network varchar(16) NOT NULL DEFAULT 'none';
ALTER TABLE fullrepo_executions ADD COLUMN IF NOT EXISTS env_names text[];      -- names only, never values
ALTER TABLE fullrepo_executions ADD COLUMN IF NOT EXISTS network_usage jsonb;

-- S3.1: native runners (docs/NATIVE-AGENT.md). A native workspace is a session on a directory the
-- device's owner shared; executions may use a terminal, can be recovered after an agent restart
-- and keep their full output on the device. Additive except the status list, which gains
-- 'interrupted' (an older server reads it as an unknown status).
ALTER TABLE fullrepo_workspaces ADD COLUMN IF NOT EXISTS project varchar(64);
ALTER TABLE fullrepo_executions ADD COLUMN IF NOT EXISTS pty boolean NOT NULL DEFAULT false;
ALTER TABLE fullrepo_executions ADD COLUMN IF NOT EXISTS recovered_at timestamp;
ALTER TABLE fullrepo_executions ADD COLUMN IF NOT EXISTS output jsonb;
DO $$ BEGIN
    IF NOT EXISTS (SELECT FROM pg_constraint WHERE conname='fullrepo_executions_status_s31'
                   AND conrelid='fullrepo_executions'::regclass) THEN
        ALTER TABLE fullrepo_executions DROP CONSTRAINT IF EXISTS fullrepo_executions_status_check;
        ALTER TABLE fullrepo_executions ADD CONSTRAINT fullrepo_executions_status_s31 CHECK (status IN
            ('running','completed','failed','timed_out','cancelled','lost','interrupted'));
    END IF;
END $$;

-- O1: batches (docs/optimization/O1-IMPLEMENTATION-PLAN.md). A batch is an ordered list of commands
-- in one workspace that the server starts one after another; each started step is an ordinary
-- execution (batch_id, batch_step). Additive: an older server ignores them.
CREATE TABLE IF NOT EXISTS fullrepo_execution_batches (
    id                  varchar(40) PRIMARY KEY,
    workspace_id        varchar(40) NOT NULL REFERENCES fullrepo_workspaces(id) ON DELETE CASCADE,
    user_id             bigint NOT NULL REFERENCES fullrepo_users(id),
    token_id            bigint,                   -- the caller's token; checked again before each step
    auth_method         varchar(16) NOT NULL,     -- how the caller authenticated (pat, bearer, session)
    actor_kind          varchar(16) NOT NULL,
    agent               varchar(100),
    status              varchar(16) NOT NULL CHECK (status IN
                            ('running','completed','failed','cancelled','interrupted')),
    steps               jsonb NOT NULL,           -- step definitions; commands redacted, no env values
    env_names           text[],                   -- names only; values live in memory while it runs
    output_bytes        integer NOT NULL,
    current_step        integer NOT NULL DEFAULT 0,
    idempotency_key     varchar(100) NOT NULL,
    cancel_requested_at timestamp,
    error               varchar(600),
    created_at          timestamp NOT NULL,
    finished_at         timestamp
);
-- One running batch per workspace.
CREATE UNIQUE INDEX IF NOT EXISTS execution_batches_running_idx
    ON fullrepo_execution_batches (workspace_id) WHERE status='running';
CREATE UNIQUE INDEX IF NOT EXISTS execution_batches_idempotency_idx
    ON fullrepo_execution_batches (workspace_id, idempotency_key);
CREATE INDEX IF NOT EXISTS execution_batches_finished_idx
    ON fullrepo_execution_batches (finished_at) WHERE finished_at IS NOT NULL;
-- O1 follow-up: absolute lifetime and the caller's non-secret credential expiry. Never a token or cookie.
ALTER TABLE fullrepo_execution_batches ADD COLUMN IF NOT EXISTS deadline_at timestamp;
ALTER TABLE fullrepo_execution_batches ADD COLUMN IF NOT EXISTS auth_expires_at timestamp; -- bearer `exp`
ALTER TABLE fullrepo_execution_batches ADD COLUMN IF NOT EXISTS session_id bigint;         -- web session row id
ALTER TABLE fullrepo_executions ADD COLUMN IF NOT EXISTS batch_id varchar(40);
ALTER TABLE fullrepo_executions ADD COLUMN IF NOT EXISTS batch_step integer;
-- A step is started at most once, whatever restarts or repeats happen.
CREATE UNIQUE INDEX IF NOT EXISTS executions_batch_step_idx
    ON fullrepo_executions (batch_id, batch_step) WHERE batch_id IS NOT NULL;

-- O2/O3: the result of an apply_workspace_changes request with an idempotencyKey, so a repeat gets
-- the first answer instead of changing files again. Paths, hashes and statuses only, never content.
-- Additive: an older server ignores it.
CREATE TABLE IF NOT EXISTS fullrepo_workspace_changes (
    id              varchar(40) PRIMARY KEY,
    workspace_id    varchar(40) NOT NULL REFERENCES fullrepo_workspaces(id) ON DELETE CASCADE,
    idempotency_key varchar(100) NOT NULL,
    request_sha256  varchar(64) NOT NULL,     -- of the operations as sent: another request, another hash
    status          varchar(16) NOT NULL CHECK (status IN
                        ('applying','applied','partial','failed','unknown')),
    result          jsonb,
    created_at      timestamp NOT NULL,
    finished_at     timestamp
);
CREATE UNIQUE INDEX IF NOT EXISTS workspace_changes_idempotency_idx
    ON fullrepo_workspace_changes (workspace_id, idempotency_key);
CREATE INDEX IF NOT EXISTS workspace_changes_created_idx ON fullrepo_workspace_changes (created_at);
