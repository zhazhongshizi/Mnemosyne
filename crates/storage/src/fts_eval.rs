use std::{
    collections::BTreeSet,
    fs,
    path::Path,
    time::{Duration, Instant},
};

use rusqlite::{Connection, TransactionBehavior, types::Value};
use serde::Serialize;

use crate::{
    error::StorageError,
    pragma::{configure_connection, wal_checkpoint_truncate},
};

/// Six required retrieval evaluation categories defined by ADR-003 and Phase 1A §4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum CorpusCategory {
    ContinuousChinese,
    TwoCharChinese,
    EnglishProse,
    CodeIdentifiers,
    PathFragments,
    MixedCjkCode,
}

impl CorpusCategory {
    pub const ALL: [Self; 6] = [
        Self::ContinuousChinese,
        Self::TwoCharChinese,
        Self::EnglishProse,
        Self::CodeIdentifiers,
        Self::PathFragments,
        Self::MixedCjkCode,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::ContinuousChinese => "1_continuous_chinese",
            Self::TwoCharChinese => "2_two_char_chinese",
            Self::EnglishProse => "3_english_prose",
            Self::CodeIdentifiers => "4_code_identifiers",
            Self::PathFragments => "5_path_fragments",
            Self::MixedCjkCode => "6_mixed_cjk_code",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::ContinuousChinese => "连续中文文本",
            Self::TwoCharChinese => "二字中文关键词",
            Self::EnglishProse => "英文自然语言",
            Self::CodeIdentifiers => "代码标识符及下划线",
            Self::PathFragments => "Windows/Linux/macOS 路径片段",
            Self::MixedCjkCode => "中英文及代码混合文本",
        }
    }
}

/// Candidate full-text and substring retrieval strategies evaluated in Phase 1A.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum RetrievalStrategy {
    Fts5Unicode61,
    Fts5Trigram,
    ExactSubstring,
    HybridTrigramFallback,
}

impl RetrievalStrategy {
    pub const ALL: [Self; 4] = [
        Self::Fts5Unicode61,
        Self::Fts5Trigram,
        Self::ExactSubstring,
        Self::HybridTrigramFallback,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Fts5Unicode61 => "fts5_unicode61",
            Self::Fts5Trigram => "fts5_trigram",
            Self::ExactSubstring => "exact_substring",
            Self::HybridTrigramFallback => "hybrid_trigram_fallback",
        }
    }
}

/// Fixed synthetic document in the ground-truth retrieval corpus.
#[derive(Debug, Clone, Copy)]
pub struct CorpusDocument {
    pub id: &'static str,
    pub category: CorpusCategory,
    pub title: &'static str,
    pub body: &'static str,
}

/// Pre-defined query with deterministic expected document hits.
#[derive(Debug, Clone, Copy)]
pub struct GroundTruthQuery {
    pub id: &'static str,
    pub category: CorpusCategory,
    pub query: &'static str,
    pub expected_doc_ids: &'static [&'static str],
    pub rationale: &'static str,
}

/// Fixed 36-document curated ground-truth corpus (6 per category, including near-miss distractors).
pub const CURATED_CORPUS: &[CorpusDocument] = &[
    // 1. Continuous Chinese (unspaced natural sentences)
    CorpusDocument {
        id: "C1-01",
        category: CorpusCategory::ContinuousChinese,
        title: "数据库线程隔离模型",
        body: "专用数据库工作线程通过固定容量的有界请求通道隔离异步网络运行时阻塞并保证单写者顺序执行。",
    },
    CorpusDocument {
        id: "C1-02",
        category: CorpusCategory::ContinuousChinese,
        title: "版本迁移原子保障",
        body: "架构升级脚本必须在显式数据库事务内执行以便遇到语法或约束错误时完整回滚历史数据。",
    },
    CorpusDocument {
        id: "C1-03",
        category: CorpusCategory::ContinuousChinese,
        title: "一致性快照生成规范",
        body: "活跃写入期间必须采用官方在线备份接口生成一致性快照而严禁直接复制活跃主文件。",
    },
    CorpusDocument {
        id: "C1-04",
        category: CorpusCategory::ContinuousChinese,
        title: "提交点后断连持久语义",
        body: "当写事务已经越过提交完成点后即使上游调用方恰在此时断开连接也必须保留已持久化记录。",
    },
    CorpusDocument {
        id: "C1-05",
        category: CorpusCategory::ContinuousChinese,
        title: "数据目录单例控制",
        body: "守护进程启动时依赖操作系统内核级排他文件锁确保每个数据目录同一时刻只有一个写入实例。",
    },
    CorpusDocument {
        id: "C1-06",
        category: CorpusCategory::ContinuousChinese,
        title: "多项目授权边界",
        body: "工作记忆默认按照所属项目边界严格隔离且由服务端独立拦截未经授权的跨项目查询请求。",
    },
    // 2. Two-character Chinese keywords embedded inside continuous sentences
    CorpusDocument {
        id: "C2-01",
        category: CorpusCategory::TwoCharChinese,
        title: "工作节点领取控制",
        body: "分布式与本地协作任务领取采用租约机制配合定期展期防止异常退出的节点永久霸占队列。",
    },
    CorpusDocument {
        id: "C2-02",
        category: CorpusCategory::TwoCharChinese,
        title: "重复请求防护契约",
        body: "状态变更接口统一校验复合幂等标识并在同一写事务内比对请求参数摘要是否一致。",
    },
    CorpusDocument {
        id: "C2-03",
        category: CorpusCategory::TwoCharChinese,
        title: "关系完整性校验",
        body: "每次建立连接时强制启用外键检查从而阻止孤立的子表修订记录写入持久化存储。",
    },
    CorpusDocument {
        id: "C2-04",
        category: CorpusCategory::TwoCharChinese,
        title: "夜间维护快照流程",
        body: "后台维护任务支持在不中断前台读取的前提下完成数据库热备并校验恢复副本页结构。",
    },
    CorpusDocument {
        id: "C2-05",
        category: CorpusCategory::TwoCharChinese,
        title: "并发等待保护阈值",
        body: "排他锁等待时间超过预设上限后立即返回繁忙状态码从而避免跨线程循环等待引发死锁。",
    },
    CorpusDocument {
        id: "C2-06",
        category: CorpusCategory::TwoCharChinese,
        title: "流量削峰过载保护",
        body: "当待处理队列达到容量上限时入口层立即触发背压拒绝策略以防止进程内存无界增长。",
    },
    // 3. English natural language
    CorpusDocument {
        id: "C3-01",
        category: CorpusCategory::EnglishProse,
        title: "Bounded Channel Flow Control",
        body: "Bounded request channels enforce immediate backpressure before memory exhaustion can destabilize the service.",
    },
    CorpusDocument {
        id: "C3-02",
        category: CorpusCategory::EnglishProse,
        title: "Deadline Driven Statement Abort",
        body: "Write transactions guarantee atomic rollback whenever statement execution exceeds the configured deadline.",
    },
    CorpusDocument {
        id: "C3-03",
        category: CorpusCategory::EnglishProse,
        title: "Revision Cas Protection",
        body: "Optimistic concurrency control rejects stale updates whenever the stored revision counter diverges.",
    },
    CorpusDocument {
        id: "C3-04",
        category: CorpusCategory::EnglishProse,
        title: "Stateless Bridge Architecture",
        body: "Stateless bridge processes forward authenticated frames over loopback without opening local database files.",
    },
    CorpusDocument {
        id: "C3-05",
        category: CorpusCategory::EnglishProse,
        title: "Sequential Schema Evolution",
        body: "Versioned schema migrations execute sequentially inside explicit transactions to preserve historical records.",
    },
    CorpusDocument {
        id: "C3-06",
        category: CorpusCategory::EnglishProse,
        title: "Idle Log Compaction",
        body: "Controlled maintenance checkpoints truncate write ahead logs during quiet intervals without dropping data.",
    },
    // 4. Code identifiers and underscores (including snake_case, PascalCase, ::, and near-miss distractor)
    CorpusDocument {
        id: "C4-01",
        category: CorpusCategory::CodeIdentifiers,
        title: "Compare And Swap Revision Check",
        body: "Verify expected_revision inside execute_write_tx before incrementing current_revision on the target row.",
    },
    CorpusDocument {
        id: "C4-02",
        category: CorpusCategory::CodeIdentifiers,
        title: "Http Transport Configuration",
        body: "Configure StreamableHttpServerConfig with NeverSessionManager to keep transport handlers stateless.",
    },
    CorpusDocument {
        id: "C4-03",
        category: CorpusCategory::CodeIdentifiers,
        title: "Native Sqlite Hooks",
        body: "Register sqlite3_progress_handler and invoke sqlite3_backup_step on the dedicated worker connection.",
    },
    CorpusDocument {
        id: "C4-04",
        category: CorpusCategory::CodeIdentifiers,
        title: "Timeout Error Variants",
        body: "Map StorageError::QueueTimeout and StorageError::ExecutionTimeout to canonical unavailable error codes.",
    },
    CorpusDocument {
        id: "C4-05",
        category: CorpusCategory::CodeIdentifiers,
        title: "Connection Pragma Tuning",
        body: "Configure wal_autocheckpoint and busy_timeout_ms before serving storage requests.",
    },
    CorpusDocument {
        id: "C4-06",
        category: CorpusCategory::CodeIdentifiers,
        title: "Editorial Prose Distractor",
        body: "Review the expected revision timeline in plain English prose without any underscore identifier.",
    },
    // 5. Cross-platform path fragments (Windows, Linux, macOS + distractor)
    CorpusDocument {
        id: "C5-01",
        category: CorpusCategory::PathFragments,
        title: "Windows Runtime Metadata Path",
        body: r"Endpoint discovery metadata written to D:\workspace\mnemosyne_app\runtime\daemon-endpoint.json with user ACL.",
    },
    CorpusDocument {
        id: "C5-02",
        category: CorpusCategory::PathFragments,
        title: "Windows Crate Source Path",
        body: r"Dedicated SQLite thread logic lives under crates\storage\src\worker.rs inside the repository root.",
    },
    CorpusDocument {
        id: "C5-03",
        category: CorpusCategory::PathFragments,
        title: "Linux Xdg Runtime Path",
        body: "Headless Linux runtime discovery file placed at /run/user/1000/mnemosyne/endpoint.json with mode 0600.",
    },
    CorpusDocument {
        id: "C5-04",
        category: CorpusCategory::PathFragments,
        title: "Linux Write Ahead Log Path",
        body: "Active write-ahead journal frames reside at /var/lib/mnemosyne/data/memories.db-wal on local ext4 storage.",
    },
    CorpusDocument {
        id: "C5-05",
        category: CorpusCategory::PathFragments,
        title: "Macos Application Support Path",
        body: "macOS state directory resolved to /Users/developer/Library/Application Support/mnemosyne/runtime/state.json on APFS.",
    },
    CorpusDocument {
        id: "C5-06",
        category: CorpusCategory::PathFragments,
        title: "Archive Backup Path Distractor",
        body: "Cold archive bundle exported to /srv/backups/mnemosyne_cold/2026/snapshot.tar.zst for offline retention.",
    },
    // 6. Mixed CJK, English, and code identifiers (including unspaced CJK+ASCII boundaries)
    CorpusDocument {
        id: "C6-01",
        category: CorpusCategory::MixedCjkCode,
        title: "并发修订更新冲突语义",
        body: "当调用memory_update接口且传入旧版expected_revision参数时单事务立即中止并返回CONFLICT冲突码。",
    },
    CorpusDocument {
        id: "C6-02",
        category: CorpusCategory::MixedCjkCode,
        title: "日志模式与约束初始化",
        body: "启动阶段开启SQLite的WAL日志模式配合PRAGMA_foreign_keys检查防止异常掉电破坏表间引用。",
    },
    CorpusDocument {
        id: "C6-03",
        category: CorpusCategory::MixedCjkCode,
        title: "跨子系统互操作桥接",
        body: "在WSL2默认NAT网络拓扑下优先调用宿主mnemosyne.exe提供的stdio薄桥访问环回127.0.0.1端点。",
    },
    CorpusDocument {
        id: "C6-04",
        category: CorpusCategory::MixedCjkCode,
        title: "虚拟机指令级超时中止",
        body: "当慢查询超过deadline预算时由progress_handler回调中断VDBE指令流并映射为ExecutionTimeout结果。",
    },
    CorpusDocument {
        id: "C6-05",
        category: CorpusCategory::MixedCjkCode,
        title: "管理级彻底清除联动范围",
        body: "执行Purge管理命令时需在单事务内擦除memory_revisions修订链与FTS5倒排索引词条并仅留审计tombstone。",
    },
    CorpusDocument {
        id: "C6-06",
        category: CorpusCategory::MixedCjkCode,
        title: "常规归档状态流转",
        body: "普通Archive归档操作仅把status字段置为archived而不删除底层历史版本记录。",
    },
];

/// Pre-defined 33 ground-truth queries covering all six required categories.
pub const GROUND_TRUTH_QUERIES: &[GroundTruthQuery] = &[
    // Category 1: Continuous Chinese (5 queries)
    GroundTruthQuery {
        id: "Q1-01",
        category: CorpusCategory::ContinuousChinese,
        query: "有界请求通道",
        expected_doc_ids: &["C1-01"],
        rationale: "4-char phrase inside unspaced Chinese sentence",
    },
    GroundTruthQuery {
        id: "Q1-02",
        category: CorpusCategory::ContinuousChinese,
        query: "异步网络运行时",
        expected_doc_ids: &["C1-01"],
        rationale: "7-char phrase mid-sentence without spaces",
    },
    GroundTruthQuery {
        id: "Q1-03",
        category: CorpusCategory::ContinuousChinese,
        query: "完整回滚历史数据",
        expected_doc_ids: &["C1-02"],
        rationale: "8-char rollback guarantee phrase inside continuous Chinese",
    },
    GroundTruthQuery {
        id: "Q1-04",
        category: CorpusCategory::ContinuousChinese,
        query: "在线备份接口",
        expected_doc_ids: &["C1-03"],
        rationale: "6-char online backup phrase mid-sentence",
    },
    GroundTruthQuery {
        id: "Q1-05",
        category: CorpusCategory::ContinuousChinese,
        query: "排他文件锁",
        expected_doc_ids: &["C1-05"],
        rationale: "5-char OS lock phrase mid-sentence",
    },
    // Category 2: Two-character Chinese keywords (6 queries)
    GroundTruthQuery {
        id: "Q2-01",
        category: CorpusCategory::TwoCharChinese,
        query: "租约",
        expected_doc_ids: &["C2-01"],
        rationale: "2-char Chinese keyword (<3 codepoints blind spot for pure trigram)",
    },
    GroundTruthQuery {
        id: "Q2-02",
        category: CorpusCategory::TwoCharChinese,
        query: "幂等",
        expected_doc_ids: &["C2-02"],
        rationale: "2-char Chinese keyword embedded in '复合幂等标识'",
    },
    GroundTruthQuery {
        id: "Q2-03",
        category: CorpusCategory::TwoCharChinese,
        query: "外键",
        expected_doc_ids: &["C2-03"],
        rationale: "2-char Chinese keyword embedded in '启用外键检查'",
    },
    GroundTruthQuery {
        id: "Q2-04",
        category: CorpusCategory::TwoCharChinese,
        query: "热备",
        expected_doc_ids: &["C2-04"],
        rationale: "2-char Chinese keyword embedded in '数据库热备'",
    },
    GroundTruthQuery {
        id: "Q2-05",
        category: CorpusCategory::TwoCharChinese,
        query: "死锁",
        expected_doc_ids: &["C2-05"],
        rationale: "2-char Chinese keyword at clause end",
    },
    GroundTruthQuery {
        id: "Q2-06",
        category: CorpusCategory::TwoCharChinese,
        query: "背压",
        expected_doc_ids: &["C2-06"],
        rationale: "2-char Chinese keyword embedded in '触发背压拒绝策略'",
    },
    // Category 3: English natural language (5 queries)
    GroundTruthQuery {
        id: "Q3-01",
        category: CorpusCategory::EnglishProse,
        query: "Backpressure",
        expected_doc_ids: &["C3-01"],
        rationale: "Case-insensitive single English word",
    },
    GroundTruthQuery {
        id: "Q3-02",
        category: CorpusCategory::EnglishProse,
        query: "atomic rollback",
        expected_doc_ids: &["C3-02"],
        rationale: "Adjacent two-word English phrase",
    },
    GroundTruthQuery {
        id: "Q3-03",
        category: CorpusCategory::EnglishProse,
        query: "optimistic concurrency diverges",
        expected_doc_ids: &["C3-03"],
        rationale: "Non-adjacent multi-word English query",
    },
    GroundTruthQuery {
        id: "Q3-04",
        category: CorpusCategory::EnglishProse,
        query: "stateless bridge loopback",
        expected_doc_ids: &["C3-04"],
        rationale: "Non-adjacent multi-word English query",
    },
    GroundTruthQuery {
        id: "Q3-05",
        category: CorpusCategory::EnglishProse,
        query: "versioned migrations historical",
        expected_doc_ids: &["C3-05"],
        rationale: "Non-adjacent multi-word English query",
    },
    // Category 4: Code identifiers & underscores (6 queries)
    GroundTruthQuery {
        id: "Q4-01",
        category: CorpusCategory::CodeIdentifiers,
        query: "expected_revision",
        expected_doc_ids: &["C4-01", "C6-01"],
        rationale: "Exact snake_case identifier; must NOT match prose 'expected revision' in C4-06",
    },
    GroundTruthQuery {
        id: "Q4-02",
        category: CorpusCategory::CodeIdentifiers,
        query: "NeverSessionManager",
        expected_doc_ids: &["C4-02"],
        rationale: "Exact PascalCase type identifier",
    },
    GroundTruthQuery {
        id: "Q4-03",
        category: CorpusCategory::CodeIdentifiers,
        query: "SessionManager",
        expected_doc_ids: &["C4-02"],
        rationale: "Suffix component inside PascalCase identifier NeverSessionManager",
    },
    GroundTruthQuery {
        id: "Q4-04",
        category: CorpusCategory::CodeIdentifiers,
        query: "sqlite3_backup_step",
        expected_doc_ids: &["C4-03"],
        rationale: "Multi-underscore C API symbol",
    },
    GroundTruthQuery {
        id: "Q4-05",
        category: CorpusCategory::CodeIdentifiers,
        query: "StorageError::QueueTimeout",
        expected_doc_ids: &["C4-04"],
        rationale: "Rust path-qualified enum variant containing '::'",
    },
    GroundTruthQuery {
        id: "Q4-06",
        category: CorpusCategory::CodeIdentifiers,
        query: "wal_autocheckpoint",
        expected_doc_ids: &["C4-05"],
        rationale: "SQLite pragma identifier with underscore",
    },
    // Category 5: Windows, Linux, macOS path fragments (5 queries)
    GroundTruthQuery {
        id: "Q5-01",
        category: CorpusCategory::PathFragments,
        query: r"D:\workspace\mnemosyne_app\runtime",
        expected_doc_ids: &["C5-01"],
        rationale: "Windows drive + backslash path prefix",
    },
    GroundTruthQuery {
        id: "Q5-02",
        category: CorpusCategory::PathFragments,
        query: r"crates\storage\src\worker.rs",
        expected_doc_ids: &["C5-02"],
        rationale: "Windows relative path with backslashes and .rs extension",
    },
    GroundTruthQuery {
        id: "Q5-03",
        category: CorpusCategory::PathFragments,
        query: "/run/user/1000/mnemosyne/endpoint.json",
        expected_doc_ids: &["C5-03"],
        rationale: "Linux POSIX XDG runtime path",
    },
    GroundTruthQuery {
        id: "Q5-04",
        category: CorpusCategory::PathFragments,
        query: "memories.db-wal",
        expected_doc_ids: &["C5-04"],
        rationale: "SQLite WAL filename with dot and hyphen",
    },
    GroundTruthQuery {
        id: "Q5-05",
        category: CorpusCategory::PathFragments,
        query: "Library/Application Support/mnemosyne",
        expected_doc_ids: &["C5-05"],
        rationale: "macOS path fragment containing an internal space",
    },
    // Category 6: Mixed CJK, English, and code identifiers (6 queries)
    GroundTruthQuery {
        id: "Q6-01",
        category: CorpusCategory::MixedCjkCode,
        query: "memory_update",
        expected_doc_ids: &["C6-01"],
        rationale: "Identifier glued directly between CJK chars ('调用memory_update接口') without spaces",
    },
    GroundTruthQuery {
        id: "Q6-02",
        category: CorpusCategory::MixedCjkCode,
        query: "WAL日志模式",
        expected_doc_ids: &["C6-02"],
        rationale: "Unspaced acronym + CJK compound phrase",
    },
    GroundTruthQuery {
        id: "Q6-03",
        category: CorpusCategory::MixedCjkCode,
        query: "PRAGMA_foreign_keys检查",
        expected_doc_ids: &["C6-02"],
        rationale: "Mixed snake_case identifier + 2-char CJK suffix",
    },
    GroundTruthQuery {
        id: "Q6-04",
        category: CorpusCategory::MixedCjkCode,
        query: "stdio薄桥",
        expected_doc_ids: &["C6-03"],
        rationale: "Mixed ASCII protocol name + 2-char CJK noun",
    },
    GroundTruthQuery {
        id: "Q6-05",
        category: CorpusCategory::MixedCjkCode,
        query: "progress_handler ExecutionTimeout",
        expected_doc_ids: &["C6-04"],
        rationale: "Two non-adjacent identifiers embedded in unspaced CJK prose",
    },
    GroundTruthQuery {
        id: "Q6-06",
        category: CorpusCategory::MixedCjkCode,
        query: "FTS5倒排索引",
        expected_doc_ids: &["C6-05"],
        rationale: "Alphanumeric token + CJK technical term without spaces",
    },
];

/// Escapes an arbitrary literal string into an FTS5 double-quoted phrase token (`"..."`).
pub fn fts5_quote_literal(term: &str) -> String {
    let mut out = String::with_capacity(term.len() + 2);
    out.push('"');
    for ch in term.chars() {
        if ch == '"' {
            out.push('"');
            out.push('"');
        } else {
            out.push(ch);
        }
    }
    out.push('"');
    out
}

/// Builds an FTS5 `MATCH` expression by quoting whitespace-delimited terms (unless raw query has internal space in single path, handled below).
///
/// If `preserve_spaces_as_single_phrase` is false, splits on ASCII whitespace into implicit-AND quoted literals.
pub fn build_fts5_match_expr(query: &str) -> Option<String> {
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() {
        return None;
    }
    Some(
        terms
            .into_iter()
            .map(fts5_quote_literal)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// Escapes `!`, `%`, and `_` for parameterized `LIKE ? ESCAPE '!'` so user input never acts as a wildcard.
pub fn escape_like_literal(term: &str) -> String {
    let mut escaped = String::with_capacity(term.len() + 4);
    escaped.push('%');
    for ch in term.chars() {
        match ch {
            '!' | '%' | '_' => {
                escaped.push('!');
                escaped.push(ch);
            }
            other => escaped.push(other.to_ascii_lowercase()),
        }
    }
    escaped.push('%');
    escaped
}

/// Executes a retrieval query against an already-populated evaluation database.
pub fn execute_strategy_query(
    conn: &Connection,
    strategy: RetrievalStrategy,
    query: &str,
    limit: usize,
) -> Result<Vec<String>, StorageError> {
    let trimmed = query.trim();
    if trimmed.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let limit_i64 = i64::try_from(limit).unwrap_or(100);

    match strategy {
        RetrievalStrategy::Fts5Unicode61 => {
            let Some(match_expr) = build_fts5_match_expr(trimmed) else {
                return Ok(Vec::new());
            };
            let mut stmt = conn
                .prepare_cached(
                    "SELECT doc_id FROM eval_fts_unicode61
                     WHERE eval_fts_unicode61 MATCH ?1
                     ORDER BY bm25(eval_fts_unicode61), doc_id ASC
                     LIMIT ?2;",
                )
                .map_err(StorageError::from_rusqlite)?;
            let rows = stmt
                .query_map(rusqlite::params![match_expr, limit_i64], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(StorageError::from_rusqlite)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(StorageError::from_rusqlite)
        }
        RetrievalStrategy::Fts5Trigram => {
            let Some(match_expr) = build_fts5_match_expr(trimmed) else {
                return Ok(Vec::new());
            };
            let mut stmt = conn
                .prepare_cached(
                    "SELECT doc_id FROM eval_fts_trigram
                     WHERE eval_fts_trigram MATCH ?1
                     ORDER BY bm25(eval_fts_trigram), doc_id ASC
                     LIMIT ?2;",
                )
                .map_err(StorageError::from_rusqlite)?;
            let rows = stmt
                .query_map(rusqlite::params![match_expr, limit_i64], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(StorageError::from_rusqlite)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(StorageError::from_rusqlite)
        }
        RetrievalStrategy::ExactSubstring => {
            let pattern = escape_like_literal(trimmed);
            let mut stmt = conn
                .prepare_cached(
                    "SELECT doc_id FROM eval_docs
                     WHERE LOWER(title) LIKE ?1 ESCAPE '!'
                        OR LOWER(body) LIKE ?1 ESCAPE '!'
                     ORDER BY doc_id ASC
                     LIMIT ?2;",
                )
                .map_err(StorageError::from_rusqlite)?;
            let rows = stmt
                .query_map(rusqlite::params![pattern, limit_i64], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(StorageError::from_rusqlite)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(StorageError::from_rusqlite)
        }
        RetrievalStrategy::HybridTrigramFallback => {
            let terms: Vec<&str> = trimmed.split_whitespace().collect();
            let mut long_terms = Vec::new();
            let mut short_terms = Vec::new();
            for term in terms {
                if term.chars().count() >= 3 {
                    long_terms.push(term);
                } else {
                    short_terms.push(term);
                }
            }

            if !long_terms.is_empty() && short_terms.is_empty() {
                let match_expr = long_terms
                    .into_iter()
                    .map(fts5_quote_literal)
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut stmt = conn
                    .prepare_cached(
                        "SELECT doc_id FROM eval_fts_trigram
                         WHERE eval_fts_trigram MATCH ?1
                         ORDER BY bm25(eval_fts_trigram), doc_id ASC
                         LIMIT ?2;",
                    )
                    .map_err(StorageError::from_rusqlite)?;
                let rows = stmt
                    .query_map(rusqlite::params![match_expr, limit_i64], |r| {
                        r.get::<_, String>(0)
                    })
                    .map_err(StorageError::from_rusqlite)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(StorageError::from_rusqlite)
            } else if !long_terms.is_empty() {
                let match_expr = long_terms
                    .into_iter()
                    .map(fts5_quote_literal)
                    .collect::<Vec<_>>()
                    .join(" ");
                let mut sql = String::from(
                    "SELECT d.doc_id
                     FROM eval_fts_trigram f
                     JOIN eval_docs d ON d.doc_id = f.doc_id
                     WHERE eval_fts_trigram MATCH ?1",
                );
                let mut params: Vec<Value> = vec![Value::Text(match_expr)];
                for (i, short) in short_terms.into_iter().enumerate() {
                    let p_idx = i + 2;
                    sql.push_str(&format!(
                        " AND (LOWER(d.title) LIKE ?{p_idx} ESCAPE '!' OR LOWER(d.body) LIKE ?{p_idx} ESCAPE '!')"
                    ));
                    params.push(Value::Text(escape_like_literal(short)));
                }
                let limit_idx = params.len() + 1;
                sql.push_str(&format!(
                    " ORDER BY bm25(eval_fts_trigram), d.doc_id ASC LIMIT ?{limit_idx};"
                ));
                params.push(Value::Integer(limit_i64));

                let mut stmt = conn
                    .prepare_cached(&sql)
                    .map_err(StorageError::from_rusqlite)?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(params), |r| {
                        r.get::<_, String>(0)
                    })
                    .map_err(StorageError::from_rusqlite)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(StorageError::from_rusqlite)
            } else {
                let mut sql = String::from("SELECT doc_id FROM eval_docs WHERE 1 = 1");
                let mut params: Vec<Value> = Vec::with_capacity(short_terms.len() + 1);
                for (i, short) in short_terms.into_iter().enumerate() {
                    let p_idx = i + 1;
                    sql.push_str(&format!(
                        " AND (LOWER(title) LIKE ?{p_idx} ESCAPE '!' OR LOWER(body) LIKE ?{p_idx} ESCAPE '!')"
                    ));
                    params.push(Value::Text(escape_like_literal(short)));
                }
                let limit_idx = params.len() + 1;
                sql.push_str(&format!(" ORDER BY doc_id ASC LIMIT ?{limit_idx};"));
                params.push(Value::Integer(limit_i64));

                let mut stmt = conn
                    .prepare_cached(&sql)
                    .map_err(StorageError::from_rusqlite)?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(params), |r| {
                        r.get::<_, String>(0)
                    })
                    .map_err(StorageError::from_rusqlite)?;
                rows.collect::<Result<Vec<_>, _>>()
                    .map_err(StorageError::from_rusqlite)
            }
        }
    }
}

/// Per-query correctness record against ground truth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueryOutcome {
    pub query_id: &'static str,
    pub category: CorpusCategory,
    pub query: &'static str,
    pub expected: Vec<&'static str>,
    pub actual: Vec<String>,
    pub true_positives: usize,
    pub false_positives: usize,
    pub false_negatives: usize,
    pub exact_match: bool,
}

/// Aggregated precision/recall metrics for one strategy (overall or per category).
#[derive(Debug, Clone, Serialize)]
pub struct RetrievalMetrics {
    pub strategy: RetrievalStrategy,
    pub category: Option<CorpusCategory>,
    pub query_count: usize,
    pub exact_match_queries: usize,
    pub exact_match_rate: f64,
    pub micro_recall: f64,
    pub micro_precision: f64,
    pub micro_f1: f64,
}

/// Short-keyword length boundary probe result (`1..=3` Unicode scalar values).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShortKeywordProbe {
    pub query: &'static str,
    pub char_len: usize,
    pub unicode61_hits: usize,
    pub trigram_hits: usize,
    pub exact_substring_hits: usize,
    pub hybrid_hits: usize,
}

/// Latency distribution in microseconds.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct LatencySummaryUs {
    pub samples: usize,
    pub mean_us: f64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub max_us: u64,
}

/// Index build cost and storage footprint on the deterministic 1,200-document scaled dataset.
#[derive(Debug, Clone, Serialize)]
pub struct IndexFootprint {
    pub label: &'static str,
    pub document_count: usize,
    pub raw_utf8_bytes: usize,
    pub build_elapsed_us: u64,
    pub fts_shadow_bytes: u64,
    pub total_db_bytes: u64,
}

/// Scaled query latency measurement for one retrieval strategy.
#[derive(Debug, Clone, Serialize)]
pub struct StrategyLatencyReport {
    pub strategy: RetrievalStrategy,
    pub overall: LatencySummaryUs,
    pub by_category: Vec<(CorpusCategory, LatencySummaryUs)>,
}

/// Complete Phase 1A full-text retrieval evaluation report.
#[derive(Debug, Clone, Serialize)]
pub struct FullTextValidationReport {
    pub curated_doc_count: usize,
    pub ground_truth_query_count: usize,
    pub overall_metrics: Vec<RetrievalMetrics>,
    pub category_metrics: Vec<RetrievalMetrics>,
    pub query_outcomes: Vec<(RetrievalStrategy, Vec<QueryOutcome>)>,
    pub short_keyword_probes: Vec<ShortKeywordProbe>,
    pub scaled_footprints: Vec<IndexFootprint>,
    pub scaled_latencies: Vec<StrategyLatencyReport>,
}

fn summarize_latencies(mut samples_us: Vec<u64>) -> LatencySummaryUs {
    if samples_us.is_empty() {
        return LatencySummaryUs {
            samples: 0,
            mean_us: 0.0,
            p50_us: 0,
            p95_us: 0,
            max_us: 0,
        };
    }
    samples_us.sort_unstable();
    let n = samples_us.len();
    let sum: u128 = samples_us.iter().copied().map(u128::from).sum();
    let mean_us = (sum as f64) / (n as f64);
    let p50_us = samples_us[(n - 1) / 2];
    let p95_idx = ((n * 95).saturating_sub(1)) / 100;
    let p95_us = samples_us[p95_idx.min(n - 1)];
    let max_us = samples_us[n - 1];
    LatencySummaryUs {
        samples: n,
        mean_us,
        p50_us,
        p95_us,
        max_us,
    }
}

fn compute_metrics(
    strategy: RetrievalStrategy,
    category: Option<CorpusCategory>,
    outcomes: &[QueryOutcome],
) -> RetrievalMetrics {
    let filtered: Vec<&QueryOutcome> = outcomes
        .iter()
        .filter(|o| category.is_none_or(|c| o.category == c))
        .collect();
    let query_count = filtered.len();
    let exact_match_queries = filtered.iter().filter(|o| o.exact_match).count();
    let tp: usize = filtered.iter().map(|o| o.true_positives).sum();
    let fp: usize = filtered.iter().map(|o| o.false_positives).sum();
    let fn_count: usize = filtered.iter().map(|o| o.false_negatives).sum();

    let micro_recall = if tp + fn_count == 0 {
        1.0
    } else {
        (tp as f64) / ((tp + fn_count) as f64)
    };
    let micro_precision = if tp + fp == 0 {
        0.0
    } else {
        (tp as f64) / ((tp + fp) as f64)
    };
    let micro_f1 = if micro_precision + micro_recall == 0.0 {
        0.0
    } else {
        2.0 * micro_precision * micro_recall / (micro_precision + micro_recall)
    };
    let exact_match_rate = if query_count == 0 {
        0.0
    } else {
        (exact_match_queries as f64) / (query_count as f64)
    };

    RetrievalMetrics {
        strategy,
        category,
        query_count,
        exact_match_queries,
        exact_match_rate,
        micro_recall,
        micro_precision,
        micro_f1,
    }
}

/// Initializes a curated evaluation SQLite database with base table + both `unicode61` and `trigram` FTS5 tables.
pub fn setup_curated_eval_db(db_path: &Path) -> Result<Connection, StorageError> {
    let mut conn = Connection::open(db_path).map_err(StorageError::from_rusqlite)?;
    configure_connection(&conn, Duration::from_secs(5), 1_000)?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(StorageError::from_rusqlite)?;
    tx.execute_batch(
        "CREATE TABLE eval_docs (
            doc_id TEXT PRIMARY KEY,
            category TEXT NOT NULL,
            title TEXT NOT NULL,
            body TEXT NOT NULL
        ) STRICT;

        CREATE VIRTUAL TABLE eval_fts_unicode61 USING fts5(
            doc_id UNINDEXED,
            title,
            body,
            tokenize = 'unicode61'
        );

        CREATE VIRTUAL TABLE eval_fts_trigram USING fts5(
            doc_id UNINDEXED,
            title,
            body,
            tokenize = 'trigram'
        );",
    )
    .map_err(StorageError::from_rusqlite)?;

    for doc in CURATED_CORPUS {
        tx.execute(
            "INSERT INTO eval_docs (doc_id, category, title, body) VALUES (?1, ?2, ?3, ?4);",
            rusqlite::params![doc.id, doc.category.slug(), doc.title, doc.body],
        )
        .map_err(StorageError::from_rusqlite)?;
        tx.execute(
            "INSERT INTO eval_fts_unicode61 (doc_id, title, body) VALUES (?1, ?2, ?3);",
            rusqlite::params![doc.id, doc.title, doc.body],
        )
        .map_err(StorageError::from_rusqlite)?;
        tx.execute(
            "INSERT INTO eval_fts_trigram (doc_id, title, body) VALUES (?1, ?2, ?3);",
            rusqlite::params![doc.id, doc.title, doc.body],
        )
        .map_err(StorageError::from_rusqlite)?;
    }

    tx.commit().map_err(StorageError::from_rusqlite)?;
    Ok(conn)
}

fn generate_scaled_documents(repeats_per_curated: usize) -> Vec<(String, String, String, String)> {
    let mut out = Vec::with_capacity(CURATED_CORPUS.len() * (repeats_per_curated + 1));
    for doc in CURATED_CORPUS {
        out.push((
            doc.id.to_owned(),
            doc.category.slug().to_owned(),
            doc.title.to_owned(),
            doc.body.to_owned(),
        ));
    }
    // Add deterministic background engineering notes across all 6 categories without colliding
    // with the exact ground-truth target terms, so query latency & index size reflect realistic scale.
    let background_templates: [(CorpusCategory, &str, &str); 6] = [
        (
            CorpusCategory::ContinuousChinese,
            "周期性存储巡检摘要",
            "后台诊断模块按照预设时间窗口统计页面缓存命中率与空闲链表页数并输出脱敏运行指标。",
        ),
        (
            CorpusCategory::TwoCharChinese,
            "会话摘要检查记录",
            "阶段验收报告汇总本轮已完成模块与待办验证清单以便下一工作时段平滑衔接。",
        ),
        (
            CorpusCategory::EnglishProse,
            "Diagnostic Telemetry Summary",
            "Local diagnostic counters aggregate latency histograms and page cache statistics without network transmission.",
        ),
        (
            CorpusCategory::CodeIdentifiers,
            "Internal Diagnostic Structs",
            "Populate HealthReportSnapshot and PageCacheTelemetry inside collect_runtime_diagnostics.",
        ),
        (
            CorpusCategory::PathFragments,
            "Synthetic Workspace Layout",
            "Build artifacts emitted into target/release/build/storage-out/out_manifest.json during local verification.",
        ),
        (
            CorpusCategory::MixedCjkCode,
            "结构化指标采集说明",
            "通过doctor诊断子命令读取HealthReport结构并校验page_size与freelist_count统计字段。",
        ),
    ];

    let mut seq = 1_usize;
    for round in 0..repeats_per_curated {
        for (cat, title_base, body_base) in background_templates {
            for variant in 0..6_usize {
                let id = format!("BG-{seq:04}");
                let title = format!("{title_base} #{round}-{variant}");
                let body = format!(
                    "{body_base} [batch={round:03} slot={variant:02} rev={seq:04} checksum_tag=blk_{round:03}_{variant:02}]"
                );
                out.push((id, cat.slug().to_owned(), title, body));
                seq += 1;
            }
        }
    }
    out
}

fn fts_shadow_bytes(conn: &Connection, table_prefix: &str) -> Result<u64, StorageError> {
    let pattern = format!("{table_prefix}%");
    let bytes: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat WHERE name LIKE ?1;",
            [pattern],
            |row| row.get(0),
        )
        .map_err(StorageError::from_rusqlite)?;
    Ok(u64::try_from(bytes).unwrap_or(0))
}

/// Executes the full six-category correctness evaluation AND the scaled index/latency benchmark
/// inside an isolated directory (`work_dir`).
pub fn run_full_text_validation(
    work_dir: &Path,
    scaled_repeats: usize,
    latency_iterations: usize,
) -> Result<FullTextValidationReport, StorageError> {
    let curated_db_path = work_dir.join("fts_curated.db");
    let curated_conn = setup_curated_eval_db(&curated_db_path)?;

    let mut overall_metrics = Vec::new();
    let mut category_metrics = Vec::new();
    let mut query_outcomes = Vec::new();

    for strategy in RetrievalStrategy::ALL {
        let mut outcomes = Vec::with_capacity(GROUND_TRUTH_QUERIES.len());
        for gt in GROUND_TRUTH_QUERIES {
            let actual = execute_strategy_query(&curated_conn, strategy, gt.query, 20)?;
            let expected_set: BTreeSet<&str> = gt.expected_doc_ids.iter().copied().collect();
            let actual_set: BTreeSet<&str> = actual.iter().map(String::as_str).collect();

            let true_positives = expected_set.intersection(&actual_set).count();
            let false_positives = actual_set.difference(&expected_set).count();
            let false_negatives = expected_set.difference(&actual_set).count();
            let exact_match = false_positives == 0 && false_negatives == 0;

            outcomes.push(QueryOutcome {
                query_id: gt.id,
                category: gt.category,
                query: gt.query,
                expected: gt.expected_doc_ids.to_vec(),
                actual,
                true_positives,
                false_positives,
                false_negatives,
                exact_match,
            });
        }

        overall_metrics.push(compute_metrics(strategy, None, &outcomes));
        for cat in CorpusCategory::ALL {
            category_metrics.push(compute_metrics(strategy, Some(cat), &outcomes));
        }
        query_outcomes.push((strategy, outcomes));
    }

    // Short-keyword length boundary probes (1-char, 2-char, 3-char)
    let short_queries = ["锁", "租约", "幂等", "tx", "有界请", "wal"];
    let mut short_keyword_probes = Vec::with_capacity(short_queries.len());
    for sq in short_queries {
        let u_hits =
            execute_strategy_query(&curated_conn, RetrievalStrategy::Fts5Unicode61, sq, 50)?.len();
        let t_hits =
            execute_strategy_query(&curated_conn, RetrievalStrategy::Fts5Trigram, sq, 50)?.len();
        let e_hits =
            execute_strategy_query(&curated_conn, RetrievalStrategy::ExactSubstring, sq, 50)?.len();
        let h_hits = execute_strategy_query(
            &curated_conn,
            RetrievalStrategy::HybridTrigramFallback,
            sq,
            50,
        )?
        .len();
        short_keyword_probes.push(ShortKeywordProbe {
            query: sq,
            char_len: sq.chars().count(),
            unicode61_hits: u_hits,
            trigram_hits: t_hits,
            exact_substring_hits: e_hits,
            hybrid_hits: h_hits,
        });
    }
    drop(curated_conn);

    // Scaled corpus index build cost, storage footprint, and query latency
    let scaled_docs = generate_scaled_documents(scaled_repeats);
    let raw_utf8_bytes: usize = scaled_docs
        .iter()
        .map(|(id, cat, title, body)| id.len() + cat.len() + title.len() + body.len())
        .sum();
    let doc_count = scaled_docs.len();

    // 1) Base table only
    let base_db_path = work_dir.join("scaled_base.db");
    let base_footprint = {
        let mut conn = Connection::open(&base_db_path).map_err(StorageError::from_rusqlite)?;
        configure_connection(&conn, Duration::from_secs(5), 1_000)?;
        let started = Instant::now();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(StorageError::from_rusqlite)?;
        tx.execute_batch(
            "CREATE TABLE eval_docs (
                doc_id TEXT PRIMARY KEY,
                category TEXT NOT NULL,
                title TEXT NOT NULL,
                body TEXT NOT NULL
            ) STRICT;",
        )
        .map_err(StorageError::from_rusqlite)?;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO eval_docs (doc_id, category, title, body) VALUES (?1, ?2, ?3, ?4);",
                )
                .map_err(StorageError::from_rusqlite)?;
            for (id, cat, title, body) in &scaled_docs {
                stmt.execute(rusqlite::params![id, cat, title, body])
                    .map_err(StorageError::from_rusqlite)?;
            }
        }
        tx.commit().map_err(StorageError::from_rusqlite)?;
        let build_elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        wal_checkpoint_truncate(&conn)?;
        drop(conn);
        let total_db_bytes = fs::metadata(&base_db_path)
            .map_err(|e| StorageError::Io(e.to_string()))?
            .len();
        IndexFootprint {
            label: "base_btree_only",
            document_count: doc_count,
            raw_utf8_bytes,
            build_elapsed_us,
            fts_shadow_bytes: 0,
            total_db_bytes,
        }
    };

    // 2) Base + unicode61 FTS5
    let u61_db_path = work_dir.join("scaled_unicode61.db");
    let u61_footprint = {
        let mut conn = Connection::open(&u61_db_path).map_err(StorageError::from_rusqlite)?;
        configure_connection(&conn, Duration::from_secs(5), 1_000)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(StorageError::from_rusqlite)?;
        tx.execute_batch(
            "CREATE TABLE eval_docs (
                doc_id TEXT PRIMARY KEY,
                category TEXT NOT NULL,
                title TEXT NOT NULL,
                body TEXT NOT NULL
            ) STRICT;",
        )
        .map_err(StorageError::from_rusqlite)?;
        for (id, cat, title, body) in &scaled_docs {
            tx.execute(
                "INSERT INTO eval_docs (doc_id, category, title, body) VALUES (?1, ?2, ?3, ?4);",
                rusqlite::params![id, cat, title, body],
            )
            .map_err(StorageError::from_rusqlite)?;
        }
        tx.commit().map_err(StorageError::from_rusqlite)?;

        let started = Instant::now();
        let fts_tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(StorageError::from_rusqlite)?;
        fts_tx
            .execute_batch(
                "CREATE VIRTUAL TABLE eval_fts_unicode61 USING fts5(
                    doc_id UNINDEXED,
                    title,
                    body,
                    tokenize = 'unicode61'
                );
                INSERT INTO eval_fts_unicode61 (doc_id, title, body)
                    SELECT doc_id, title, body FROM eval_docs;",
            )
            .map_err(StorageError::from_rusqlite)?;
        fts_tx.commit().map_err(StorageError::from_rusqlite)?;
        let build_elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        wal_checkpoint_truncate(&conn)?;
        let shadow = fts_shadow_bytes(&conn, "eval_fts_unicode61")?;
        drop(conn);
        let total_db_bytes = fs::metadata(&u61_db_path)
            .map_err(|e| StorageError::Io(e.to_string()))?
            .len();
        IndexFootprint {
            label: "fts5_unicode61",
            document_count: doc_count,
            raw_utf8_bytes,
            build_elapsed_us,
            fts_shadow_bytes: shadow,
            total_db_bytes,
        }
    };

    // 3) Base + trigram FTS5 (and combined latency evaluation DB)
    let trigram_db_path = work_dir.join("scaled_trigram.db");
    let trigram_footprint = {
        let mut conn = Connection::open(&trigram_db_path).map_err(StorageError::from_rusqlite)?;
        configure_connection(&conn, Duration::from_secs(5), 1_000)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(StorageError::from_rusqlite)?;
        tx.execute_batch(
            "CREATE TABLE eval_docs (
                doc_id TEXT PRIMARY KEY,
                category TEXT NOT NULL,
                title TEXT NOT NULL,
                body TEXT NOT NULL
            ) STRICT;",
        )
        .map_err(StorageError::from_rusqlite)?;
        for (id, cat, title, body) in &scaled_docs {
            tx.execute(
                "INSERT INTO eval_docs (doc_id, category, title, body) VALUES (?1, ?2, ?3, ?4);",
                rusqlite::params![id, cat, title, body],
            )
            .map_err(StorageError::from_rusqlite)?;
        }
        tx.commit().map_err(StorageError::from_rusqlite)?;

        let started = Instant::now();
        let fts_tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(StorageError::from_rusqlite)?;
        fts_tx
            .execute_batch(
                "CREATE VIRTUAL TABLE eval_fts_trigram USING fts5(
                    doc_id UNINDEXED,
                    title,
                    body,
                    tokenize = 'trigram'
                );
                INSERT INTO eval_fts_trigram (doc_id, title, body)
                    SELECT doc_id, title, body FROM eval_docs;",
            )
            .map_err(StorageError::from_rusqlite)?;
        fts_tx.commit().map_err(StorageError::from_rusqlite)?;
        let build_elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        wal_checkpoint_truncate(&conn)?;
        let shadow = fts_shadow_bytes(&conn, "eval_fts_trigram")?;
        drop(conn);
        let total_db_bytes = fs::metadata(&trigram_db_path)
            .map_err(|e| StorageError::Io(e.to_string()))?
            .len();
        IndexFootprint {
            label: "fts5_trigram",
            document_count: doc_count,
            raw_utf8_bytes,
            build_elapsed_us,
            fts_shadow_bytes: shadow,
            total_db_bytes,
        }
    };

    // Latency benchmark across the scaled dataset
    let u61_conn = Connection::open(&u61_db_path).map_err(StorageError::from_rusqlite)?;
    let trigram_conn = Connection::open(&trigram_db_path).map_err(StorageError::from_rusqlite)?;

    let mut scaled_latencies = Vec::with_capacity(RetrievalStrategy::ALL.len());
    let iters = latency_iterations.max(1);

    for strategy in RetrievalStrategy::ALL {
        let active_conn = match strategy {
            RetrievalStrategy::Fts5Unicode61 => &u61_conn,
            RetrievalStrategy::Fts5Trigram
            | RetrievalStrategy::ExactSubstring
            | RetrievalStrategy::HybridTrigramFallback => &trigram_conn,
        };

        // Warmup pass
        for gt in GROUND_TRUTH_QUERIES {
            let _ = execute_strategy_query(active_conn, strategy, gt.query, 20)?;
        }

        let mut all_samples = Vec::with_capacity(GROUND_TRUTH_QUERIES.len() * iters);
        let mut cat_buckets: Vec<(CorpusCategory, Vec<u64>)> = CorpusCategory::ALL
            .into_iter()
            .map(|c| (c, Vec::new()))
            .collect();

        for _ in 0..iters {
            for gt in GROUND_TRUTH_QUERIES {
                let t0 = Instant::now();
                let hits = execute_strategy_query(active_conn, strategy, gt.query, 20)?;
                let elapsed = u64::try_from(t0.elapsed().as_micros()).unwrap_or(u64::MAX);
                std::hint::black_box(hits);
                all_samples.push(elapsed);
                if let Some((_, bucket)) = cat_buckets.iter_mut().find(|(c, _)| *c == gt.category) {
                    bucket.push(elapsed);
                }
            }
        }

        let overall = summarize_latencies(all_samples);
        let by_category = cat_buckets
            .into_iter()
            .map(|(cat, samples)| (cat, summarize_latencies(samples)))
            .collect();

        scaled_latencies.push(StrategyLatencyReport {
            strategy,
            overall,
            by_category,
        });
    }

    Ok(FullTextValidationReport {
        curated_doc_count: CURATED_CORPUS.len(),
        ground_truth_query_count: GROUND_TRUTH_QUERIES.len(),
        overall_metrics,
        category_metrics,
        query_outcomes,
        short_keyword_probes,
        scaled_footprints: vec![base_footprint, u61_footprint, trigram_footprint],
        scaled_latencies,
    })
}
