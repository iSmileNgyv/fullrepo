ALTER TABLE fullrepo_user_tokens
    ADD COLUMN task_ref    varchar(100),
    ADD COLUMN task_branch varchar(255),
    ADD COLUMN finished_at timestamp,
    ADD COLUMN finish_status varchar(10) CHECK (finish_status IN ('done','failed','cancelled')),
    ADD CHECK (task_branch IS NULL OR task_ref IS NOT NULL);
CREATE INDEX user_tokens_task_ref_idx ON fullrepo_user_tokens (repository_id, task_ref) WHERE task_ref IS NOT NULL;
