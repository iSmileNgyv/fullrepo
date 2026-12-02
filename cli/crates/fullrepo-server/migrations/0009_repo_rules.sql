CREATE TABLE fullrepo_repo_rules (
    repository_id bigint NOT NULL REFERENCES fullrepo_repositories(id) ON DELETE CASCADE,
    kind          varchar(40) NOT NULL,
    enabled       boolean NOT NULL DEFAULT false,
    config        jsonb NOT NULL DEFAULT '{}',
    updated_at    timestamp NOT NULL,
    updated_by    bigint REFERENCES fullrepo_users(id),
    PRIMARY KEY (repository_id, kind)
);

-- PR approvals (E2 review rules). One per user per PR; valid only for the source head it was given on.
CREATE TABLE fullrepo_pull_approvals (
    pull_id     bigint NOT NULL REFERENCES fullrepo_pull_requests(id) ON DELETE CASCADE,
    user_id     bigint NOT NULL REFERENCES fullrepo_users(id),
    commit_id   varchar(128) NOT NULL,          -- source head at approval time
    created_at  timestamp NOT NULL,
    PRIMARY KEY (pull_id, user_id)
);
