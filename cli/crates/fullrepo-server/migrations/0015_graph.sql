-- Per-blob facts (symbols, imports, references) extracted by the code analyzers. Keyed by the
-- repository's own blob id, so nothing is shared between repositories. Deleted together with the blob (gc).
CREATE TABLE fullrepo_graph_facts (
    blob_id    bigint NOT NULL REFERENCES fullrepo_blobs(id) ON DELETE CASCADE,
    lang       varchar(16) NOT NULL,
    version    integer NOT NULL,
    data       bytea NOT NULL,          -- zstd(serde_json(BlobFacts))
    created_at timestamp NOT NULL,
    PRIMARY KEY (blob_id, lang)
);

-- One linked dependency graph per (repository, commit).
CREATE TABLE fullrepo_graph_snapshots (
    repository_id bigint NOT NULL REFERENCES fullrepo_repositories(id) ON DELETE CASCADE,
    commit_id     varchar(128) NOT NULL,
    version       integer NOT NULL,
    built_from    varchar(128),         -- ancestor graph used for the incremental build, NULL = full build
    data          bytea NOT NULL,       -- zstd(serde_json(StoredGraph))
    stats         jsonb NOT NULL,       -- {files, analyzed, pending, edges, bytes, millis, relinked}
    built_at      timestamp NOT NULL,
    last_used_at  timestamp NOT NULL,
    PRIMARY KEY (repository_id, commit_id)
);
