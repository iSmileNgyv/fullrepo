CREATE TABLE IF NOT EXISTS fullrepo_tags (
    repository_id bigint NOT NULL,
    name varchar(255) NOT NULL,
    commit_id varchar(128) NOT NULL,
    message text,
    PRIMARY KEY (repository_id, name),
    FOREIGN KEY (repository_id, commit_id)
        REFERENCES fullrepo_commits (repository_id, commit_id) ON DELETE CASCADE
);
