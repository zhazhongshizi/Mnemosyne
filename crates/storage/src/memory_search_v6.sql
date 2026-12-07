-- Stable explicit rowids: VACUUM may renumber implicit rowids.
CREATE TABLE memory_search_rows (
    index_id INTEGER PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES identity_projects(project_id),
    memory_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision BETWEEN 1 AND 9007199254740991),
    UNIQUE (project_id, memory_id)
) STRICT;

-- Contentless-delete allows ordinary DELETE by the stable rowid without a
-- second stored copy of title/body. Persistent FTS secure-delete additionally
-- removes indexed terms from segments when an index row is deleted.
CREATE VIRTUAL TABLE memory_fts USING fts5(
    project_token,
    title,
    body,
    content='',
    contentless_delete=1,
    tokenize='trigram'
);
INSERT INTO memory_fts(memory_fts, rank) VALUES ('secure-delete', 1);

INSERT INTO memory_search_rows(project_id, memory_id, revision)
SELECT m.project_id, m.memory_id, m.current_revision FROM memories m
WHERE m.status = 'active';

INSERT INTO memory_fts(rowid, project_token, title, body)
SELECT s.index_id, s.project_id, r.title, r.body
FROM memory_search_rows s
JOIN memory_revisions r USING (project_id, memory_id, revision);
