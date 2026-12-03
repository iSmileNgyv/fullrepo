CREATE EXTENSION IF NOT EXISTS pg_trgm;

-- One row per text blob. Filled by a background indexer; deleted together with the blob (gc).
CREATE TABLE fullrepo_search_blobs (
    blob_id       bigint PRIMARY KEY REFERENCES fullrepo_blobs(id) ON DELETE CASCADE,
    repository_id bigint NOT NULL,
    hash          varchar(128) NOT NULL,
    status        varchar(16) NOT NULL CHECK (status IN ('text','binary','too_large','error')),
    content       text,              -- only for status 'text'
    lines         integer,
    indexed_at    timestamp NOT NULL
);
CREATE INDEX search_blobs_repo_hash_idx ON fullrepo_search_blobs (repository_id, hash);
CREATE INDEX search_blobs_content_trgm ON fullrepo_search_blobs USING gin (content gin_trgm_ops);

CREATE TABLE fullrepo_search_symbols (
    blob_id bigint NOT NULL REFERENCES fullrepo_search_blobs(blob_id) ON DELETE CASCADE,
    name    varchar(255) NOT NULL,
    kind    varchar(16) NOT NULL,   -- function|method|class|struct|interface|trait|enum|type|const|module
    line    integer NOT NULL
);
CREATE INDEX search_symbols_blob_idx ON fullrepo_search_symbols (blob_id);
CREATE INDEX search_symbols_name_trgm ON fullrepo_search_symbols USING gin (lower(name) gin_trgm_ops);

CREATE INDEX docs_title_trgm   ON fullrepo_doc_pages USING gin (title gin_trgm_ops);
CREATE INDEX docs_content_trgm ON fullrepo_doc_pages USING gin (content gin_trgm_ops);
CREATE INDEX commits_msg_trgm  ON fullrepo_commits   USING gin (message gin_trgm_ops);
CREATE INDEX findings_title_trgm ON fullrepo_findings USING gin (title gin_trgm_ops);
