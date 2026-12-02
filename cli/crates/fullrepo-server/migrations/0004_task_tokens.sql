ALTER TABLE fullrepo_user_tokens
    ADD COLUMN repository_id bigint REFERENCES fullrepo_repositories(id) ON DELETE CASCADE,
    ADD COLUMN parent_token_id bigint REFERENCES fullrepo_user_tokens(id) ON DELETE CASCADE,
    ADD COLUMN revoked_at timestamp,
    ADD CHECK (repository_id IS NOT NULL OR parent_token_id IS NULL),
    ADD CHECK (repository_id IS NULL OR expires_at IS NOT NULL);

CREATE INDEX user_tokens_repository_idx ON fullrepo_user_tokens (repository_id)
    WHERE repository_id IS NOT NULL;
CREATE INDEX user_tokens_parent_idx ON fullrepo_user_tokens (parent_token_id)
    WHERE parent_token_id IS NOT NULL;

ALTER TABLE fullrepo_token_permissions
    DROP CONSTRAINT fullrepo_token_permissions_token_id_fkey,
    ADD FOREIGN KEY (token_id) REFERENCES fullrepo_user_tokens(id) ON DELETE CASCADE;

ALTER TABLE fullrepo_path_rules
    ADD COLUMN task_scope boolean NOT NULL DEFAULT false,
    ADD CHECK (NOT task_scope OR (token_id IS NOT NULL AND user_id IS NULL));

CREATE INDEX path_rules_token_idx ON fullrepo_path_rules (token_id)
    WHERE token_id IS NOT NULL;

CREATE FUNCTION fullrepo_token_lineage(token bigint)
RETURNS SETOF fullrepo_user_tokens
LANGUAGE sql STABLE STRICT
AS $$
    WITH RECURSIVE lineage AS (
        SELECT t.* FROM fullrepo_user_tokens t WHERE t.id = token
        UNION ALL
        SELECT t.* FROM fullrepo_user_tokens t JOIN lineage l ON t.id = l.parent_token_id
    )
    SELECT * FROM lineage
$$;
