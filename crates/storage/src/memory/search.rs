use mnemosyne_protocol::memory::{MemorySearchHit, MemorySearchPage, SearchMemory};

use super::*;

const MAX_QUERY_BYTES: usize = 128;
const MAX_TERMS: usize = 8;
const MAX_SEARCH_HITS: u16 = 128;

fn literal(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

fn short_pattern(term: &str) -> String {
    let mut pattern = String::with_capacity(term.len() + 2);
    pattern.push('%');
    for ch in term.chars() {
        if matches!(ch, '!' | '%' | '_') {
            pattern.push('!');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}

struct Query {
    stem: String,
    matcher: String,
    short: String,
    has_long: bool,
}

impl Query {
    fn new(project: &str, query: &str) -> Result<Self, StorageError> {
        if query.is_empty() || query.len() > MAX_QUERY_BYTES || query.chars().any(char::is_control)
        {
            return Err(invalid(
                "expected a nonempty search query of at most 128 bytes",
            ));
        }
        let terms = query.split_whitespace().collect::<Vec<_>>();
        if !(1..=MAX_TERMS).contains(&terms.len()) {
            return Err(invalid("expected one to eight search terms"));
        }
        let mut matcher = format!("project_token : {}", literal(project));
        let mut short = Vec::new();
        let mut has_long = false;
        for term in &terms {
            if term.chars().count() < 3 {
                short.push(short_pattern(term));
            } else {
                has_long = true;
                matcher.push_str(" AND {title body} : ");
                matcher.push_str(&literal(term));
            }
        }
        let mut digest = Sha256::new();
        digest.update(b"mnemosyne/search-cursor/v1\0");
        digest.update(terms.join(" ").as_bytes());
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut stem = format!("s1.{project}.");
        for byte in digest.finalize() {
            stem.push(char::from(HEX[(byte >> 4) as usize]));
            stem.push(char::from(HEX[(byte & 0x0f) as usize]));
        }
        stem.push('.');
        let short = serde_json::to_string(&short).map_err(|_| invalid("invalid search terms"))?;
        Ok(Self {
            stem,
            matcher,
            short,
            has_long,
        })
    }

    fn offset(&self, cursor: Option<&str>) -> Result<u16, StorageError> {
        if let Some(cursor) = cursor {
            return cursor
                .strip_prefix(&self.stem)
                .filter(|value| {
                    (1..=3).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit())
                })
                .and_then(|value| value.parse::<u16>().ok())
                .filter(|offset| (1..MAX_SEARCH_HITS).contains(offset))
                .ok_or_else(|| invalid("search cursor does not match this project and query"));
        }
        Ok(0)
    }
}

/// Update from the authoritative active pointer, in the caller's write transaction.
fn refresh(tx: &Transaction<'_>, project: &str, memory: &str) -> Result<(), StorageError> {
    let index: i64 = tx
        .query_row(
            "INSERT INTO memory_search_rows(project_id, memory_id, revision)
         SELECT project_id, memory_id, current_revision FROM memories
         WHERE project_id = ?1 AND memory_id = ?2 AND status = 'active'
         ON CONFLICT(project_id, memory_id) DO UPDATE SET revision = excluded.revision
         RETURNING index_id",
            params![project, memory],
            |r| r.get(0),
        )
        .map_err(db)?;
    tx.execute("DELETE FROM memory_fts WHERE rowid = ?1", [index])
        .map_err(db)?;
    let rows = tx
        .execute(
            "INSERT INTO memory_fts(rowid, project_token, title, body)
         SELECT s.index_id, s.project_id, r.title, r.body
         FROM memory_search_rows s JOIN memory_revisions r USING (project_id, memory_id, revision)
         WHERE s.index_id = ?1",
            [index],
        )
        .map_err(db)?;
    if rows != 1 {
        return Err(StorageError::IntegrityFailure(
            "search index current revision is missing".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn remove(
    tx: &Transaction<'_>,
    project: &str,
    memory: &str,
) -> Result<(), StorageError> {
    let index: Option<i64> = tx.query_row(
        "DELETE FROM memory_search_rows WHERE project_id = ?1 AND memory_id = ?2 RETURNING index_id",
        params![project, memory], |row| row.get(0),
    ).optional().map_err(db)?;
    if let Some(index) = index {
        tx.execute("DELETE FROM memory_fts WHERE rowid = ?1", [index])
            .map_err(db)?;
    }
    Ok(())
}

pub(super) fn maintain(
    tx: &Transaction<'_>,
    project: &str,
    memory: &str,
) -> Result<(), StorageError> {
    let status: String = tx
        .query_row(
            "SELECT status FROM memories WHERE project_id = ?1 AND memory_id = ?2",
            params![project, memory],
            |row| row.get(0),
        )
        .map_err(db)?;
    if status == "active" {
        refresh(tx, project, memory)
    } else {
        remove(tx, project, memory)
    }
}

fn page(conn: &Connection, request: SearchMemory) -> Result<MemorySearchPage, StorageError> {
    let project = request.project_id.0.to_string();
    let query = Query::new(&project, &request.query)?;
    let offset = query.offset(request.cursor.as_deref())?;
    let limit = page_limit(request.limit)?.min(MAX_SEARCH_HITS - offset);

    // Scope and status are query predicates, not result post-processing. The
    // long path also restricts MATCH itself by the indexed project token.
    let (join_fts, filter_fts, order) = if query.has_long {
        (
            "JOIN memory_fts ON memory_fts.rowid = s.index_id",
            "AND memory_fts MATCH ?2",
            "bm25(memory_fts, 0.0, 2.0, 1.0), m.memory_id",
        )
    } else {
        ("", "AND (?2 IS NULL)", "m.memory_id")
    };
    let sql = format!(
        "SELECT m.memory_id, m.kind, r.title, r.revision, r.principal_id, r.agent_id,
                r.session_id, r.source_kind, r.verification_status, r.committed_at_ms
         FROM memory_search_rows s {join_fts}
         JOIN memories m ON (m.project_id, m.memory_id, m.current_revision) = (s.project_id, s.memory_id, s.revision)
         JOIN memory_revision_views r ON (r.project_id, r.memory_id, r.revision) = (s.project_id, s.memory_id, s.revision)
         WHERE s.project_id = ?1 AND m.status = 'active' {filter_fts}
           AND NOT EXISTS (
                SELECT 1 FROM json_each(?3) pattern
                WHERE r.title NOT LIKE pattern.value ESCAPE '!' AND r.body NOT LIKE pattern.value ESCAPE '!'
           )
         ORDER BY {order} LIMIT ?4 OFFSET ?5"
    );
    let mut stmt = conn.prepare_cached(&sql).map_err(db)?;
    let mut items = stmt
        .query_map(
            params![
                project,
                query.has_long.then_some(query.matcher),
                query.short,
                limit + 1,
                offset
            ],
            |row| {
                Ok(MemorySearchHit {
                    memory_id: MemoryId(id(row, 0)?),
                    kind: kind(row, 1)?,
                    title: row.get(2)?,
                    source: revision_summary(row, 3)?,
                })
            },
        )
        .map_err(db)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db)?;
    let next = offset + limit;
    let next_cursor = (items.len() > usize::from(limit) && next < MAX_SEARCH_HITS)
        .then(|| format!("{}{next}", query.stem));
    items.truncate(usize::from(limit));
    Ok(MemorySearchPage { items, next_cursor })
}

impl StorageHandle {
    pub async fn search_memories(
        &self,
        agent: AuthenticatedAgent,
        request: SearchMemory,
    ) -> Result<MemorySearchPage, StorageError> {
        self.read_at_security_time(MEMORY_OPTIONS, move |conn, now| {
            authorize(conn, agent, request.project_id, Scope::Read, now)?;
            page(conn, request)
        })
        .await
    }
}
