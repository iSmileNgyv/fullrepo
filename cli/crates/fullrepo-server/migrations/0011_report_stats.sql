ALTER TABLE fullrepo_doc_pages    ADD COLUMN stats jsonb;   -- current numbers, reports only
ALTER TABLE fullrepo_doc_versions ADD COLUMN stats jsonb;   -- numbers of that version
