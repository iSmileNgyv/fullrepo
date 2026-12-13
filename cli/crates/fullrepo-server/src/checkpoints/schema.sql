-- S5 development checkpoints (docs/AI-CODING-S5-REPORT.md). Idempotent and applied on every start,
-- like releases/schema.sql; not a numbered migration so that the image-switch rollback keeps
-- working (an older server ignores this table). Times are UTC.
--
-- One row = one immutable version of the handoff state of one task of one user. `verified` is
-- written by the server only (branch, workspace, changed files with hashes, executions);
-- `summary` is written by the AI client, bounded and checked for secrets. No conversation, no
-- free-form notes, no client choice: see docs/AI-CODING-PLAN.md#checkpoint-and-handoff.
CREATE TABLE IF NOT EXISTS fullrepo_checkpoints (
    id            varchar(40) PRIMARY KEY,
    repository_id bigint NOT NULL REFERENCES fullrepo_repositories(id) ON DELETE CASCADE,
    user_id       bigint NOT NULL REFERENCES fullrepo_users(id),     -- owner; checkpoints are private
    task_ref      varchar(100) NOT NULL,
    version       integer NOT NULL CHECK (version >= 1),
    branch        varchar(255),
    head_commit   varchar(64),
    workspace_id  varchar(40),                  -- no FK: workspaces exist only with runners enabled
    verified      jsonb NOT NULL,
    summary       jsonb NOT NULL,
    token_id      bigint,                       -- author credential; no FK, tokens are purged
    actor_kind    varchar(10) NOT NULL,
    agent         varchar(100),
    created_at    timestamp NOT NULL,
    expires_at    timestamp NOT NULL,
    UNIQUE (repository_id, user_id, task_ref, version)
);
CREATE INDEX IF NOT EXISTS checkpoints_latest_idx
    ON fullrepo_checkpoints (repository_id, user_id, created_at DESC);
CREATE INDEX IF NOT EXISTS checkpoints_expires_idx ON fullrepo_checkpoints (expires_at);
