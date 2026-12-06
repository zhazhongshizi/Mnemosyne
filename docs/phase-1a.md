# Phase 1A 存储架构可行性与全文检索技术验证报告

> 报告日期：2026-12-06  
> 前置门禁：[Phase 0 最终收尾报告](phase-0-final.md)（基线提交 `e76bc43` · CI Run `47618082934` 4/4 通过）  
> Phase 1A 代码实测基线提交：`f4393ca88955e742cdc788365b5055a3a5edcb31` · GitHub Actions Run `47620847208`（4/4 作业一次通过）  
> 关联架构记录：[ADR-003 SQLite 驱动、恢复和检索](adr/003-storage.md)（当前仍保持 `accepted · 有条件批准`，待项目负责人审阅本报告后正式锁定选型）

---

## 1. 验证目标与实验环境

### 1.1 本阶段目标与严格范围边界

Phase 1A 是 Phase 1 的初始技术验证子阶段，唯一目标是为后续生产级共享记忆引擎提供**可重复、可审计的三平台存储与多语种/代码全文检索实测依据**，验证 [ADR-003](adr/003-storage.md) 中有条件批准的两项候选选型：

1. **`rusqlite` + `bundled` SQLite** 在专用数据库工作线程、有界请求通道、背压、排队/执行超时、预提交取消原子回滚、`COMMIT` 后断连持久化与幂等重放、版本化迁移及失败回滚、进程强杀恢复、在线热备与恢复场景下的可靠性与性能表现，判断是否需要重新评估 `sqlx`。
2. **SQLite FTS5 `unicode61` 默认分词、FTS5 `trigram` 分词、参数化转义精确子串匹配及混合回退策略**在连续中文、二字中文关键词、英文自然语言、代码标识符、跨平台路径片段与中英代码混合文本六类语料上的精确率、召回率、短词限制、索引体积、构建耗时、查询延迟与三平台行为一致性。

**严格遵守的边界**：本轮仅新建独立验证模块 [`crates/storage`](../crates/storage/src/lib.rs)，**未提前实现**完整 Daemon、生产记忆 CRUD、Agent 任务调度、Embedding/向量检索、生命周期 Hooks 或 Tauri GUI；Phase 0 连接探针（[`crates/probe`](../crates/probe/src/main.rs) 与 [`tests/probe.mjs`](../tests/probe.mjs)）保持原样且回归通过；所有测试与基准数据库均运行于独立随机临时目录并在退出时自动销毁，零真实用户数据、零 AI 账号依赖。

### 1.2 实验环境矩阵

| 环境标识 | 操作系统 / 架构 | 工具链与 C 编译器 | Bundled SQLite 版本与关键编译项 |
|---|---|---|---|
| **Windows 11 本机** | Windows 11 25H2 build 26200 · `x86_64` | `rustc 1.96.0` (`x86_64-pc-windows-msvc`) · Node `v24.22.2` | SQLite `3.54.1` (`3054001`) · `COMPILER=msvc-1944`, `THREADSAFE=1`, `MUTEX_W32`, `ENABLE_FTS5`, `ENABLE_DBSTAT_VTAB`, `DEFAULT_FOREIGN_KEYS` |
| **GitHub `windows-2022`** | Windows Server 2022 · `x86_64` | `rustc 1.96.0` (`x86_64-pc-windows-msvc`) · Node `v24.x` | SQLite `3.54.1` (`3054001`) · `COMPILER=msvc-1944`, `ATOMIC_INTRINSICS=0`, `MUTEX_W32`, `THREADSAFE=1`, `ENABLE_FTS5`, `ENABLE_DBSTAT_VTAB` |
| **GitHub `ubuntu-24.04`** | Ubuntu 24.04 LTS · `x86_64` | `rustc 1.96.0` (`x86_64-unknown-linux-gnu`) · Node `v24.x` | SQLite `3.54.1` (`3054001`) · `COMPILER=gcc-13.3.0`, `ATOMIC_INTRINSICS=1`, `MUTEX_PTHREADS`, `THREADSAFE=1`, `ENABLE_FTS5`, `ENABLE_DBSTAT_VTAB` |
| **GitHub `macos-15`** | macOS 15 (Apple Silicon) · `aarch64` | `rustc 1.96.0` (`aarch64-apple-darwin`) · Node `v24.x` | SQLite `3.54.1` (`3054001`) · `COMPILER=clang-17.0.0`, `ATOMIC_INTRINSICS=1`, `MUTEX_PTHREADS`, `THREADSAFE=1`, `ENABLE_FTS5`, `ENABLE_DBSTAT_VTAB` |

---

## 2. 新增代码及依赖说明

### 2.1 新增模块说明

| 文件路径 | 职责说明 |
|---|---|
| [`crates/storage/Cargo.toml`](../crates/storage/Cargo.toml) | 定义 `mnemosyne-storage` 验证包，启用最小必需特性（`bundled`、`backup`、`hooks`、`cache`）。 |
| [`crates/storage/src/lib.rs`](../crates/storage/src/lib.rs) | 导出公共验证接口，并在非测试构建下强制启用 `deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)`。 |
| [`crates/storage/src/error.rs`](../crates/storage/src/error.rs) | 领域级类型化错误 `StorageError` 与统一协议错误码映射（`INVALID_ARGUMENT`、`CONFLICT`、`RATE_LIMITED`、`UNAVAILABLE`、`CANCELLED`、`UNSUPPORTED`、`INTERNAL`），在边界隔离 `rusqlite::Error`。 |
| [`crates/storage/src/pragma.rs`](../crates/storage/src/pragma.rs) | 文件路径校验（拒绝 `:memory:` / `file:` URI / 目录）、WAL 与 `foreign_keys = ON` 强制启用、编译项探测（`ENABLE_FTS5` / `ENABLE_DBSTAT_VTAB` / `THREADSAFE=1`）、`integrity_check` + `foreign_key_check` 健康检查及 `wal_checkpoint(TRUNCATE)`。 |
| [`crates/storage/src/worker.rs`](../crates/storage/src/worker.rs) | 进程内单数据库所有权注册表、命名专用数据库线程（`mnemosyne-sqlite-worker`）、有界请求通道、快速失败背压、`ExecutionGate` + `progress_handler` 超时/取消中断、显式 `BEGIN IMMEDIATE` 事务与 `COMMIT` 后断连不回滚语义。 |
| [`crates/storage/src/migration.rs`](../crates/storage/src/migration.rs) | 连续版本号校验、未来版本快速失败（`UnsupportedSchemaVersion`）、单版本显式事务迁移（DDL + DML + `foreign_key_check` + `schema_migrations` + `PRAGMA user_version`）及失败原子回滚。 |
| [`crates/storage/src/backup.rs`](../crates/storage/src/backup.rs) | 基于 SQLite Online Backup API（`sqlite3_backup_init/step/finish`）的分步在线热备（临时文件完整性校验后原子重命名）、只读连接并发热备与带前置校验的在线恢复（恢复后重申 WAL 与外键约束）。 |
| [`crates/storage/src/fts_eval.rs`](../crates/storage/src/fts_eval.rs) | 固定 36 篇六类基准语料、33 条预设真值查询、4 种检索策略实现、FTS5 字面量引号转义与 `LIKE ... ESCAPE '!'` 通配符防注入、短词边界探针及 1,224 篇扩展规模索引/延迟评测器。 |
| [`crates/storage/src/temp_dir.rs`](../crates/storage/src/temp_dir.rs) | 基于标准库与 `uuid` v4 的隔离临时目录守卫（Unix `0700` 权限，析构自动重试清理）。 |
| [`crates/storage/tests/sqlite_validation.rs`](../crates/storage/tests/sqlite_validation.rs) | 10 项 SQLite 核心机制、并发背压、排队/执行超时、预提交取消、提交后取消与幂等重放、迁移失败回滚及并发在线热备集成测试。 |
| [`crates/storage/tests/crash_recovery.rs`](../crates/storage/tests/crash_recovery.rs) | 真实子进程强杀（Windows `TerminateProcess` / Unix `SIGKILL`）下的未检查点已提交 WAL 帧恢复与未提交溢出脏页回滚验证。 |
| [`crates/storage/tests/fts_validation.rs`](../crates/storage/tests/fts_validation.rs) | 六类语料精确匹配断言、短词盲区断言以及 `_` / `%` / `"` / `::` / `\` 特殊字符与通配符注入负向测试。 |
| [`crates/storage/examples/phase1a_bench.rs`](../crates/storage/examples/phase1a_bench.rs) | 可复现 `--release` 性能与三平台一致性验证程序，输出结构化 JSON 指标并在三平台 CI 中实跑校验。 |

### 2.2 新增依赖、跨平台影响与许可证审计

在保持 Phase 0 原有锁版本不变的前提下，[`Cargo.lock`](../Cargo.lock) 仅新增 `rusqlite` 及其最小传递依赖共 12 个外部包（仓库总锁包数由 Phase 0 的 113 个增至 126 个）：

| 包名与锁定版本 | 类别 | 用途说明 | 平台影响 | SPDX 许可证 |
|---|---|---|---|---|
| `rusqlite 0.43.0` | 运行时 | SQLite 安全封装、事务、预编译缓存、`progress_handler` 与在线热备 | 纯跨平台封装 | `MIT` |
| `libsqlite3-sys 0.40.0` | 运行时 / FFI | 内置统一 SQLite `3.54.1` C 源码（`bundled`），消除系统动态库差异 | 三平台原生 C 静态编译链接 | `MIT` |
| `hashlink 0.12.2` | 运行时 | 支撑 `rusqlite` `prepare_cached` LRU 语句缓存 | 纯 Rust 无平台差异 | `MIT OR Apache-2.0` |
| `foldhash 0.2.0` | 运行时 | `hashbrown` / `hashlink` 哈希实现依赖 | 纯 Rust 无平台差异 | `Zlib` |
| `bitflags 2.13.2` | 运行时 | SQLite 打开标志位类型安全封装 | 纯 Rust 无平台差异 | `MIT OR Apache-2.0` |
| `fallible-iterator 0.3.0` | 运行时 | `rusqlite` 行迭代器抽象 | 纯 Rust 无平台差异 | `MIT/Apache-2.0` |
| `fallible-streaming-iterator 0.1.9` | 运行时 | `rusqlite` 流式行游标抽象 | 纯 Rust 无平台差异 | `MIT/Apache-2.0` |
| `cc 1.13.0` | 构建期 | 调用平台原生编译器（MSVC / GCC / Clang）编译内置 `sqlite3.c` | 构建期识别三平台原生工具链 | `MIT OR Apache-2.0` |
| `find-msvc-tools 0.1.17`、`shlex 2.0.1`、`pkg-config 0.3.34`、`vcpkg 0.2.15` | 构建期 | `cc` / `libsqlite3-sys` 构建脚本辅助包（启用 `bundled` 时始终静态编译内置源码） | 仅构建期，不进入最终二进制 | `MIT OR Apache-2.0` |

- **许可证与漏洞审计**：[`deny.toml`](../deny.toml) 已显式将宽松许可证 `Zlib`（兼容 `MIT OR Apache-2.0`）加入白名单。在 GitHub Actions Run `47620847208` 的 `audit` 作业（Job `145991347110`）中，`cargo deny check`（`advisories ok, bans ok, licenses ok, sources ok`）与 `cargo audit`（对照 1,617 条 RustSec 通告扫描全部 126 个锁包，**0 漏洞**）均一次通过。

---

## 3. SQLite 功能验证矩阵

| 验证项 | 实验与测试入口 | Windows x86_64 | Linux x86_64 | macOS ARM64 | 关键实测结果 |
|---|---|---|---|---|---|
| 三平台原生构建与运行 | CI `probe` 矩阵 + 本机实跑 | **PASS** | **PASS** | **PASS** | MSVC 19.44、GCC 13.3.0、Clang 17.0.0 静态编译内置 SQLite `3.54.1` 零警告通过 |
| 编译选项与 FTS5 可用性 | `capabilities_wal_and_foreign_keys_enforced` | **PASS** | **PASS** | **PASS** | 运行时确认 `ENABLE_FTS5`、`ENABLE_DBSTAT_VTAB`、`THREADSAFE=1`、`json_valid` 与 FTS5 读写正常 |
| WAL 模式与外键强制约束 | `capabilities_wal_and_foreign_keys_enforced` | **PASS** | **PASS** | **PASS** | 拒绝 `:memory:`/`file:`，强制校验 `journal_mode == "wal"` 与 `foreign_keys == 1`；孤儿插入与 `ON DELETE RESTRICT` 父表删除均被拦截并返回 `CONFLICT` |
| 进程内数据库单一所有权 | `single_database_ownership_enforced_within_process` | **PASS** | **PASS** | **PASS** | 规范化父目录路径注册表阻止同一进程并发开启两个 `StorageWorker`（即使通过 `nested/./owned.db` 别名访问亦返回 `DatabaseAlreadyOwned`）；`shutdown` 后正常释放 |
| 专用数据库工作线程隔离 | `dedicated_worker_thread_executes_all_requests` | **PASS** | **PASS** | **PASS** | 8 个并发 Tokio 任务提交的读写闭包全部在唯一命名线程 `mnemosyne-sqlite-worker` 上顺序执行，不阻塞异步调用线程 |
| 有界请求通道与背压拒绝 | `bounded_channel_enforces_immediate_backpressure` | **PASS** | **PASS** | **PASS** | 通道容量设为 `2` 且工作线程繁忙时，第 4 个并发请求立即快速失败返回 `StorageError::Backpressure`（`RATE_LIMITED`），无无界排队 |
| 请求排队超时跳过 | `queue_timeout_skips_expired_request_without_executing_sql` | **PASS** | **PASS** | **PASS** | 排队期间超出 `queue_timeout`（25 ms）的写请求在出队时直接丢弃并返回 `QueueTimeout`（`UNAVAILABLE`），闭包执行标志为 `false`、未开启 SQLite 事务 |
| 语句执行超时中断与回滚 | `execution_timeout_interrupts_long_query_and_rolls_back_atomically` | **PASS** | **PASS** | **PASS** | 写事务先插入记录再执行深度递归 CTE，超出 40 ms `execution_timeout` 后由 `progress_handler` 中断 VDBE，先解绑门控再完整 `ROLLBACK`（0 残留行、`is_autocommit == true`） |
| 调用方取消（排队中 / 提交前） | `caller_cancellation_rolls_back_pre_commit_and_skips_queued_work` | **PASS** | **PASS** | **PASS** | 调用方 `JoinHandle::abort()` 丢弃 Future 时，`CancelOnDrop` 原子置位取消标志，中断未提交语句并完整回滚事务，工作线程后续请求正常服务 |
| 事务原子性与 `COMMIT` 后取消语义 | `post_commit_cancellation_preserves_commit_and_supports_idempotent_replay` | **PASS** | **PASS** | **PASS** | `COMMIT` 落盘后、响应送达前中止调用方任务，已提交主记录、修订、FTS5 与幂等记录完整保留；同键同摘要重放原样返回首次结果（不重复写入），同键异摘要立即返回 `CONFLICT` |
| Schema 迁移、失败回滚与高版本拒绝 | `schema_migrations_rollback_on_failure_and_reject_future_versions` | **PASS** | **PASS** | **PASS** | v0→v1→v2 保数据升级与重复运行幂等；v3 含 `CREATE TABLE` + `UPDATE` 后触发错误时，DDL 与 DML 全量原子回滚至 v2；`user_version = 99` 时快速失败返回 `UnsupportedSchemaVersion` |
| 进程异常终止（强杀）恢复 | `database_recovers_cleanly_after_forcible_process_termination` | **PASS** | **PASS** | **PASS** | 独立子进程关闭自动检查点写入 20 条已提交记录，再以 `cache_size = 1` + `cache_flush()` 将 60 条未提交大记录刷入 `-wal` 后被父进程强杀；新进程恢复后 20 条已提交记录与 FTS5 100% 存活、60 条未提交溢出帧 0 残留 |
| 在线热备与恢复一致性 | `online_backup_and_restore_consistency_under_wal_and_concurrent_writes` | **PASS** | **PASS** | **PASS** | 实证直接复制 `.db` 主文件会丢失未检查点 WAL 数据，而 Online Backup 完整捕获；40 笔并发多表+FTS5 写事务期间以每次 2 页分步在线热备，快照 0 撕裂事务；损坏备份文件在覆盖前被拦截；在线恢复后自动保持 `wal` 模式与外键约束 |

---

## 4. 并发、超时、取消与故障恢复实验分析

1. **无跨请求竞态的 `ExecutionGate` + `progress_handler` 中断机制**：
   - 若直接从外部异步线程在 Future `Drop` 时调用跨线程 `sqlite3_interrupt()`，存在两类典型竞态：(a) 请求 A 刚结束、工作线程已切入请求 B 时误杀请求 B；(b) 事务已进入 `COMMIT` 或超时后正在执行 `ROLLBACK` 时再次触发中断，导致连接滞留在非自动提交状态（`!is_autocommit()`）。
   - `mnemosyne-storage` 采用工作线程独占的 `ExecutionGate` 配合每 `128`/`256` 条 SQLite VDBE 指令回调一次的 `progress_handler`：调用方取消仅原子置位该请求私有的 `Arc<AtomicBool>`；工作线程在 `COMMIT` 前原子切换 `in_commit = true`，并在执行 `ROLLBACK` 前先行解绑门控，从而保证**任何预提交超时或取消均 100% 安全回滚，`COMMIT` 与 `ROLLBACK` 本身绝不被半途打断**。
2. **`COMMIT` 后的取消持久性与幂等重放闭环**：
   - 通过确定性同步点 `write_tx_with_post_commit_observer`，实验精确复现了“事务已完成 `COMMIT` 落盘，但上游客户端在收到响应前断连/超时取消”的窗口。验证表明系统不会做危险的反向补偿删除，客户端凭相同 `(scope_id, operation, idempotency_key)` 与一致 `payload_hash` 重试即可无副作用取回原结果，若篡改负载则立即收到 `CONFLICT`。
3. **进程强杀恢复与并发在线热备对比**：
   - 崩溃恢复实验不依赖进程内 `Drop`（`Drop` 会走优雅关闭 `sqlite3_close`），而是通过 `std::env::current_exe()` 以纯 `argv` 拉起真实子进程并调用 OS 强杀原语（Windows `TerminateProcess`、Linux/macOS `SIGKILL`），且人为压低页缓存迫使未提交脏页提前刷入 `-wal` 文件。SQLite 在新连接打开时自动完成 WAL 校验链重放，完整保留全部已提交事务并丢弃尾部无提交标记的脏帧。
   - 备份实验直接复现了 [ADR-003](adr/003-storage.md) 严令禁止裸拷主库的原因：当 `wal_autocheckpoint = 0` 时，直接 `fs::copy` 主 `.db` 文件会遗漏尚在 `-wal` 中的表结构与已提交记录；而通过 Online Backup API（无论在工作线程直备，还是通过受管只读连接在活跃写入期间按小页块分步并发热备）生成的独立单文件快照均通过 `integrity_check`、`foreign_key_check` 与 FTS5 `'integrity-check'`。

---

## 5. 六类语料的检索对比结果

### 5.1 测试语料与评估方法

评测集定义于 [`crates/storage/src/fts_eval.rs`](../crates/storage/src/fts_eval.rs)，包含 **36 篇固定合成文档**（每类 6 篇，含无空格连续中文、混排标识符以及如 `expected revision` 英文散文对比 `expected_revision` 代码标识符的近义干扰项）和 **33 条预先定义精确预期命中集合（Ground Truth）的查询**，对比以下四种纯本地 SQLite 方案（未引入任何外部模型或第三方分词库）：

1. **`fts5_unicode61`**：SQLite FTS5 默认分词器（`tokenize = 'unicode61'`），按空白切词并以双引号包裹字面量防止语法注入，按 `bm25()` 排序。
2. **`fts5_trigram`**：SQLite FTS5 三元字符分词器（`tokenize = 'trigram'`，默认 ASCII 大小写不敏感），按 `bm25()` 排序。
3. **`exact_substring`**：基础表参数化转义子串匹配（`LOWER(col) LIKE ? ESCAPE '!'`，严格转义 `!`、`%`、`_` 杜绝通配符注入）。
4. **`hybrid_trigram_fallback`（组合候选）**：按空白切分查询词，对长度 `>= 3` 个 Unicode 标量值的词走 `fts5_trigram` 倒排索引与 `bm25()` 排序；对长度 `< 3` 个字符的短词（如二字中文词）自动降级为参数化转义 `LIKE ... ESCAPE '!'` 过滤（当查询同时含长词与短词时，先由 `trigram` 索引收敛候选集再过滤短词）。

### 5.2 总体与六类分项准确率、召回率、精确率对比

**总体表现（33 条预设查询）**：

| 检索策略 | 精确集合命中查询数 | 查询完全一致率 | 微平均召回率 (Recall) | 微平均精确率 (Precision) | 微平均 F1 |
|---|---:|---:|---:|---:|---:|
| `fts5_unicode61`（默认分词） | 14 / 33 | 42.42% | 44.12% | 93.75% | 0.6000 |
| `fts5_trigram`（纯 Trigram） | 27 / 33 | 81.82% | 82.35% | 100.00% | 0.9032 |
| `exact_substring`（单串转义 `LIKE`） | 29 / 33 | 87.88% | 88.24% | 100.00% | 0.9375 |
| **`hybrid_trigram_fallback`（推荐组合）** | **33 / 33** | **100.00%** | **100.00%** | **100.00%** | **1.0000** |

**六类语料分项精确命中矩阵（`完全一致查询数 / 该类总查询数`，括号内为微平均 Recall / Precision）**：

| 语料类别 | 查询数 | `fts5_unicode61` | `fts5_trigram` | `exact_substring` | `hybrid_trigram_fallback` |
|---|---:|---|---|---|---|
| **1. 连续中文文本** | 5 | `0 / 5` (0% / 0%) | `5 / 5` (100% / 100%) | `5 / 5` (100% / 100%) | **`5 / 5` (100% / 100%)** |
| **2. 二字中文关键词** | 6 | `0 / 6` (0% / 0%) | `0 / 6` (0% / 0%) | `6 / 6` (100% / 100%) | **`6 / 6` (100% / 100%)** |
| **3. 英文自然语言** | 5 | `5 / 5` (100% / 100%) | `5 / 5` (100% / 100%) | `2 / 5` (40% / 100%) | **`5 / 5` (100% / 100%)** |
| **4. 代码标识符及下划线** | 6 | `4 / 6` (71.4% / 83.3%) | `6 / 6` (100% / 100%) | `6 / 6` (100% / 100%) | **`6 / 6` (100% / 100%)** |
| **5. Windows/Linux/macOS 路径片段** | 5 | `5 / 5` (100% / 100%) | `5 / 5` (100% / 100%) | `5 / 5` (100% / 100%) | **`5 / 5` (100% / 100%)** |
| **6. 中英文及代码混合文本** | 6 | `0 / 6` (0% / 0%) | `6 / 6` (100% / 100%) | `5 / 6` (83.3% / 100%) | **`6 / 6` (100% / 100%)** |

### 5.3 典型失配根因与短关键词限制分析

1. **`fts5_unicode61` 的三类结构性缺陷（实测复现）**：
   - **无空格中文整句粘连（类别 1、类别 2 召回率均为 0%）**：汉字均属 Unicode `Lo` 字母类，`unicode61` 将两个标点之间的整段中文视为单一长词元，导致句中短语（如 `有界请求通道`）与二字关键词（如 `租约`、`幂等`、`热备`）全部漏检。
   - **中英无空格混排粘连（类别 6 召回率 0%）**：中文技术记录常直接书写 `调用memory_update接口`、`开启SQLite的WAL日志模式`、`FTS5倒排索引`（中英文间无空格）。由于拉丁字母与汉字同属 `L*` 类别，`unicode61` 将 `调用memory` 与 `update接口` 粘连成复合词元，导致连纯英文标识符 `memory_update` 和 `WAL` 也无法在混排文本中召回（`Q4-01` 漏检 `C6-01`，`Q6-01`～`Q6-06` 全军覆没）。
   - **下划线分隔符引发误报 + 驼峰子词漏检（类别 4）**：`unicode61` 默认将 `_` 视为分隔符，查询 `"expected_revision"` 会同时误命中正文含空格短语 `"expected revision"` 的干扰文档 `C4-06`（假阳性）；同时 `NeverSessionManager` 被索引为单一词元，搜索内部组件名 `SessionManager`（`Q4-03`）返回 0 条。
   - **重要推论**：不能采用“`unicode61` 命中数为 0 时才回退子串”的策略——一旦某项目中有 1 条带引号的 `「租约」` 被 `unicode61` 偶然命中，其余 99% 处于连续中文句子中的 `租约` 记录就会因不触发回退而静默漏检。
2. **`fts5_trigram` 的短关键词硬边界（`< 3` Unicode 字符限制）**：
   - 在长度 `>= 3` 字符的全部五类场景（连续中文短语、英文多词非相邻查询、`snake_case`/`PascalCase`/`::` 代码符号、含反斜杠或空格的 Windows/Linux/macOS 路径、无空格中英代码混排）中，`fts5_trigram` 取得了 **27 / 27（100% 召回、100% 精确）** 的表现。
   - 但对于长度 `< 3` 个 Unicode 字符的词项，由于无法构成 3-gram，`MATCH` 恒返回 **0 条命中**：

| 短词探针 | 字符长度 (`chars().count()`) | `fts5_unicode61` 命中数 | `fts5_trigram` 命中数 | `exact_substring` 命中数 | `hybrid_trigram_fallback` 命中数 |
|---|---:|---:|---:|---:|---:|
| `锁` | 1 | 0 | **0** | 2 | **2** |
| `租约` | 2 | 0 | **0** | 1 | **1** |
| `幂等` | 2 | 0 | **0** | 1 | **1** |
| `tx` | 2 | 1 | **0** | 1 | **1** |
| `有界请` | 3 | 0 | **1** | 1 | **1** |
| `wal` | 3 | 2（漏检无空格混排 `C6-02`） | **3** | 3 | **3** |

3. **单纯 `exact_substring` 的局限**：对非相邻多词组合查询（如 `Q3-03` `"optimistic concurrency diverges"`、`Q6-05` `"progress_handler ExecutionTimeout"`）无法匹配，缺乏 `bm25()` 相关性排序，且每次查询均需执行 `O(N)` 全表扫描。
4. **三平台行为一致性实证**：对比 GitHub Actions Run `47620847208` 中 `windows-2022`、`ubuntu-24.04`、`macos-15` 三个原生作业输出的完整 JSON 评测结果，全部 4 种策略 × 33 条查询的返回文档列表、BM25 排序顺序、短词探针计数及数据库字节大小**三端 100% 逐字节完全一致**。

---

## 6. 实际性能测量数据

全部性能数据均通过 `cargo run --release --locked -p mnemosyne-storage --example phase1a_bench` 实测采集（绝无估算或虚构；托管 CI 运行会受共享虚拟化存储抖动影响，故同时列出本机真机与三平台托管 runner 实测值）。

### 6.1 专用工作线程事务、并发读取与在线热备延迟（200 笔三表含 Trigram FTS5 写事务 + 400 次并发读）

| 运行环境 | 单事务顺序写 `mean` | 单事务顺序写 `p50` | 单事务顺序写 `p95` | 8 协程 × 50 次有界通道并发读总耗时 | 在线热备耗时（60 页 / `245,760 B`） | 在线恢复并校验耗时 |
|---|---:|---:|---:|---:|---:|---:|
| **Windows 11 x86_64 本机** | 487.9 µs | 171 µs | 444 µs | 2,234 µs（~5.6 µs/次） | 15,956 µs | 5,112 µs |
| **GitHub `windows-2022` (`x86_64`)** | 1,344.7 µs | 204 µs | 424 µs | 4,547 µs（~11.4 µs/次） | 28,315 µs | 5,739 µs |
| **GitHub `ubuntu-24.04` (`x86_64`)** | 370.7 µs | 81 µs | 199 µs | 2,444 µs（~6.1 µs/次） | 3,365 µs | 2,662 µs |
| **GitHub `macos-15` (`aarch64`)** | 107.8 µs | 86 µs | 208 µs | 1,782 µs（~4.5 µs/次） | 2,572 µs | 2,720 µs |

### 6.2 扩展语料（1,224 篇文档 / `260,353 B` UTF-8 净荷）索引体积与构建成本

经 `PRAGMA wal_checkpoint(TRUNCATE)` 截断后，通过内置 `dbstat` 虚拟表精确统计 FTS5 影子表字节数与总数据库文件大小（三平台页面布局与字节数完全一致）：

| 存储配置 | 文档数 / 原始 UTF-8 大小 | FTS5 影子表占用 (`dbstat`) | 数据库总大小 (`page_size=4096`) | 构建耗时：Win11 本机 / `windows-2022` / `ubuntu-24.04` / `macos-15` |
|---|---|---:|---:|---|
| `base_btree_only`（仅基础表） | 1,224 篇 / `260,353 B` (254.3 KiB) | `0 B` | `319,488 B` (312.0 KiB) | 9.98 ms / 8.81 ms / 1.81 ms / 1.19 ms |
| `fts5_unicode61` | 1,224 篇 / `260,353 B` (254.3 KiB) | `438,272 B` (428.0 KiB · 净荷 `1.68x`) | `757,760 B` (740.0 KiB) | 4.62 ms / 6.66 ms / 3.54 ms / 3.23 ms |
| `fts5_trigram` | 1,224 篇 / `260,353 B` (254.3 KiB) | `1,216,512 B` (1,188.0 KiB · 净荷 `4.67x`，为 `unicode61` 的 `2.78x`) | `1,536,000 B` (1,500.0 KiB) | 12.65 ms / 18.27 ms / 9.86 ms / 8.79 ms |

### 6.3 扩展语料（1,224 篇文档，33 条查询 × 15 轮 = 495 次采样）查询延迟对比

| 检索策略 | Win11 本机 (`mean` / `p50` / `p95`) | `windows-2022` (`mean` / `p95`) | `ubuntu-24.04` (`mean` / `p95`) | `macos-15` (`mean` / `p95`) |
|---|---|---|---|---|
| `fts5_unicode61` | 15.4 µs / 13 µs / 26 µs | 35.8 µs / 53 µs | 11.1 µs / 17 µs | 11.3 µs / 18 µs |
| `fts5_trigram` | 309.2 µs / 248 µs / 817 µs | 510.1 µs / 1,237 µs | 206.4 µs / 509 µs | 204.3 µs / 497 µs |
| `exact_substring` | 504.8 µs / 480 µs / 683 µs | 930.0 µs / 1,028 µs | 338.0 µs / 367 µs | 484.9 µs / 522 µs |
| **`hybrid_trigram_fallback`** | **377.6 µs / 357 µs / 768 µs** | **680.1 µs / 1,256 µs** | **270.1 µs / 506 µs** | **291.4 µs / 505 µs** |

---

## 7. `rusqlite` 与检索技术选型建议（供项目负责人审定）

### 7.1 SQLite 驱动建议：正式锁定 `rusqlite 0.43`（`bundled` + `backup` + `hooks` + `cache`），无需切换 `sqlx`

1. **三平台一致性与零外部库漂移**：内置 SQLite `3.54.1` 在 Windows MSVC、Linux GCC 与 macOS Clang 下均一次构建通过，内置 `FTS5`、`dbstat` 与 Online Backup API，彻底消除宿主系统自带 `libsqlite3` 版本差异。
2. **契合单写者架构且取消边界精确可控**：在单 Daemon 单写者模型下，`rusqlite` 配合专用工作线程与有界 `tokio::sync::mpsc` 通道，在三平台实现了 `81–204 µs` 的单事务写中位延迟与微秒级预编译缓存读取；相比异步连接池驱动（如 `sqlx` 在异步 `await` 取消点可能隐式中断复合逻辑），`ExecutionGate` + `progress_handler` 能精确区分“预提交原子回滚”与“`COMMIT` 落盘后断连保留”，未发现任何技术缺陷或性能瓶颈，**无需引入 `sqlx`**。

### 7.2 全文检索建议：采用 **`FTS5 trigram` 主索引 + `< 3` 字符参数化转义子串回退（限定于单项目活跃范围）**

1. **召回与精确度**：单靠 `unicode61` 在连续中文与中英代码无空格混排场景下完全不可用（召回率 0%）；单靠 `trigram` 存在 `< 3` 字符（尤其是高频二字中文词如“租约”“幂等”“死锁”“外键”）0% 召回盲区。采用 **`hybrid_trigram_fallback`** 按词项字符数确定性分流（`>= 3` 字符走 `FTS5 trigram` + `bm25()`，`< 3` 字符走严格转义的 `LIKE ... ESCAPE '!'`），在全部六类 33 条真值查询上达到 **100% 召回率与 100% 精确率**，且在三平台亚毫秒至 ~1.2 ms（`p95`）内完成。
2. **索引体积评估**：`trigram` 影子表体积约为原始 UTF-8 文本净荷的 `4.67x`（1 万条平均 500 B 的结构化工作记忆约占 ~23 MiB 索引空间），对本地桌面/服务器磁盘完全可接受；Phase 1B 仅需对当前活跃最新修订（`current_revision`）建立 FTS5 索引，历史旧修订保留在 `memory_revisions` 主表不重复入索引，以进一步控制索引膨胀。
3. **Phase 1B 短词扫描优化约束**：当执行 `< 3` 字符子串回退时，SQL 必须强制前置 `WHERE project_id = ?1 AND status = 'active'` 并命中 `(project_id, status, updated_at DESC)` 复合 B-tree 索引及分页上限，禁止跨项目全库扫描。

---

## 8. 三平台 CI Run ID 与被测 Commit SHA

1. **Phase 1A 存储与检索代码验证运行（GitHub Actions Run `47620847208`）**
   - **运行链接**：`https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47620847208`
   - **被测 Commit SHA**：`f4393ca88955e742cdc788365b5055a3a5edcb31`
   - **总体结论**：`completed` / **`success`**（**4/4 作业一次通过**，零重试）
   - **各作业明细**：
     - `probe (windows-2022, x86_64-pc-windows-msvc)`：Job ID `145991347373` · **PASS**（16 项 Rust 测试 + `tests/probe.mjs` + `--release` `phase1a_bench`）
     - `probe (ubuntu-24.04, x86_64-unknown-linux-gnu)`：Job ID `145991347383` · **PASS**（同上）
     - `probe (macos-15, aarch64-apple-darwin)`：Job ID `145991347262` · **PASS**（同上）
     - `audit`（`ubuntu-24.04`）：Job ID `145991347110` · **PASS**（`cargo deny check` 4 项全绿 + `cargo audit` 扫描 126 个锁包 0 漏洞）
2. **Phase 0 最终收尾前置基线运行（GitHub Actions Run `47618082934`）**
   - **运行链接**：`https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47618082934`
   - **被测 Commit SHA**：`e76bc43`（全量七份 ADR 定案基线，4/4 作业通过）

> 注：本报告落盘提交并推送远端后，将额外触发一次包含本文档的同工作流验证运行。

---

## 9. 状态汇总（PASS / FAIL / NOT RUN / DEFERRED）

- **PASS**：
  - Windows x86_64（本机 Windows 11 真机 + GitHub `windows-2022`）、Linux x86_64（GitHub `ubuntu-24.04`）、macOS ARM64（GitHub `macos-15`）三平台原生构建、`rustfmt`、`clippy -D warnings`（含生产代码禁 `unwrap`/`expect`/`panic`）、16 项单元与集成测试、`node tests/probe.mjs` 回归及 `--release` `phase1a_bench` 全通过。
  - SQLite `3.54.1` 编译项、WAL、外键约束、单进程数据库所有权、专用工作线程、有界通道背压、排队/执行超时、预提交取消回滚、`COMMIT` 后断连持久与幂等重放、Schema 迁移失败回滚、强杀子进程恢复、并发分步在线热备与恢复验证全部通过。
  - 六类语料 33 条真值查询对比与三平台输出逐字节一致性验证通过；`cargo-deny` 与 `cargo-audit` 供应链审计通过。
- **FAIL**：无。
- **NOT RUN（严格保持 `unknown`，不推断为已通过）**：
  - Linux x86_64 与 macOS ARM64 真机上的 Codex / Antigravity 官方客户端实测。
  - Codex Desktop App 与 Antigravity Desktop App UI 挂载实测。
  - 纯 WSL2 原生编译运行、跨进程/跨 OS 文件系统单例锁实测及 WSL2 Interop 薄桥端到端实测。
  - `sqlx` 备选驱动实测（因首选候选 `rusqlite` 已全部满足功能与性能门槛，按计划无需展开 `sqlx` 评估）。
- **DEFERRED（留待负责人批准进入 Phase 1B 及后续阶段后实施）**：
  - **Phase 1B（共享记忆 MVP 主体）**：`crates/platform` 跨进程 OS 排他文件锁（`LockFileEx` / `flock`）与受保护运行时目录权限校验、单 Daemon 与 `mnemosyne mcp` `stdio` 薄桥、OS 安全凭据存储、生产级项目/工作区/记忆/修订/检查点/审计表与 MCP 工具集、管理级 Purge 与双端基础接入。
  - **Phase 2–5**：自动工作记忆 Hooks、Embedding 与融合语义检索、多 Agent 任务调度与隔离 Git Worktree、可选 Tauri GUI 与签名发行包。

---

## 10. 已知局限、剩余风险及 Phase 1B 准入建议

1. **物理介质擦除与离线备份残留边界（安全必知约束）**：
   - 逻辑删除（软删除/归档）、FTS5 倒排索引词条删除，乃至 SQLite 层的空闲页清理（`freelist` 回收、`secure_delete`、`incremental_vacuum` 或 `VACUUM`），**仅作用于当前活跃 SQLite 数据库文件内部页面，绝不等同于所有底层物理存储介质及历史离线备份上的物理数据彻底消除**（例如 SSD 磨损均衡闪存块重映射、现代日志型/写时复制文件系统残留页、操作系统卷影副本以及清除前已导出的外部备份文件仍可能留有历史字节）。Phase 1B 实现管理级 Purge 命令及用户文档时，必须向用户显式披露该物理边界并提示按需轮换或销毁历史备份包。
2. **跨进程及 Windows/WSL2 并发写防护边界**：
   - Phase 1A 的所有权守卫仅拦截同一进程内的重复 `StorageWorker::open`。生产环境严禁多个进程或 Windows 与 WSL2 跨 OS（如经 `/mnt/c` 9P 挂载）并发直接打开同一 SQLite WAL 文件；Phase 1B 必须在启动 `StorageWorker` 前先由 `crates/platform` 获取同环境本地文件系统的 OS 内核级排他单例锁，跨 WSL2 访问统一经由 `mnemosyne.exe mcp` `stdio` 薄桥转发。
3. **`trigram` 索引体积与超短词查询边界**：
   - `trigram` 影子表体积约为原文 `4.67x`，Phase 1B 应仅索引活跃最新修订正文并限制单条记忆最大长度；`< 3` 字符查询无倒排索引加速，Phase 1B 必须通过强制 `project_id` 索引过滤、单请求执行超时（`progress_handler`）及分页条数上限防止大库慢查询。
4. **Phase 1B 准入建议**：
   - Phase 1A 全部验证指标已达标，建议项目负责人批准在 [ADR-003](adr/003-storage.md) 中正式锁定 **`rusqlite`（`bundled` SQLite）+ 专用工作线程 + `FTS5 trigram` 与 `< 3` 字符受控精确子串回退** 方案，并授权启动 **Phase 1B（共享记忆 MVP 核心实现）**。
   - **当前动作**：按任务指令完成 Phase 1A 交付后立即停止，等待项目负责人审阅批准。
