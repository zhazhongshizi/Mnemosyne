# ADR-003 · SQLite 驱动、恢复和检索

- **状态**：`accepted`（2026-12-06 经 [Phase 1A 实测验收](../phase-1a.md) 后由项目负责人正式批准锁定全部选型；三平台 CI 证据见 Run `47620847208` / `47621683830`）

## 背景与约束

Mnemosyne 采用单 Daemon 单写者模型，适合利用本地 SQLite 事务保证修订更新、幂等记录与审计事件的原子性；同时，异步网络/MCP 请求处理线程不应被同步 SQLite 磁盘 I/O 或长写事务阻塞。此外，不同操作系统自带的 SQLite 动态库版本与编译选项（如 FTS5、备份扩展）差异较大，且默认分词器对无空格中文、二字中文关键词、代码标识符和文件路径片段的召回行为已在 Phase 1A 通过固定基准语料完成定量实测对比。

## 候选方案

1. 使用异步连接池驱动（如 `sqlx`）并依赖单一默认 FTS5 `unicode61` 分词器（在单写者 SQLite 模型下仍需串行化写连接，异步取消点难以精确区分预提交与提交后边界，且 Phase 1A 实测表明 `unicode61` 在连续中文、二字中文词与无空格中英代码混排场景下召回率均为 0%）。
2. 锁定 `rusqlite 0.43` + `bundled` SQLite `3.54.1`，采用“专用数据库工作线程 + 有界请求通道 + `ExecutionGate`/`progress_handler` + WAL/一致性在线热备”架构，并采用“FTS5 `trigram` 主索引 + 参数化转义的 `< 3` 字符短关键词精确子串回退”，强制实施项目级隔离、查询时间限制与结果数量限制（已采纳）。

## 决定

1. **SQLite 驱动与编译基线锁定**：
   - 正式锁定 **`rusqlite 0.43` + `bundled` SQLite `3.54.1`**（启用 `bundled`、`backup`、`hooks`、`cache`）作为当前依赖基线，内置统一版本的 SQLite、FTS5、`dbstat` 与 Online Backup API，消除三平台系统动态库差异。
   - **暂不切换至 `sqlx`**。领域层与守护进程通过 [`crates/storage`](../../crates/storage/src/lib.rs) 的内部统一接口与 `StorageError` 交互，不向核心业务层泄漏底层驱动私有结构。
2. **专用数据库线程、有界请求通道、背压与 `ExecutionGate`**：
   - Daemon 内部采用**单一专用数据库工作线程（`mnemosyne-sqlite-worker`）+ 固定容量有界请求通道（bounded channel）**承载所有 SQLite 读写与事务，严格隔离同步磁盘 I/O 与 Tokio 异步网络运行时；Daemon 保持数据库唯一所有权。
   - **队列背压（Backpressure）**：有界通道满载或入队等待超过阈值时，立即拒绝新请求并返回标准 `RATE_LIMITED` / `UNAVAILABLE` 错误，禁止无界排队耗尽进程内存。
   - **排队超时、执行超时与 `ExecutionGate` + `progress_handler`**：每个请求携带排队截止时间与语句执行时限。出队时若已超时或调用方已取消，直接丢弃且不开启事务；执行期间由工作线程独占的 `ExecutionGate` 配合 SQLite `progress_handler` 中断超时或预提交取消的未提交语句，并在解绑门控后执行完整 `ROLLBACK`。
   - **事务原子性与 `COMMIT` 后取消语义（Post-Commit Semantics）**：事务到达 `COMMIT` 前发生任何错误、超时或取消均保证原子回滚；**一旦事务完成 `COMMIT` 落盘，即使上游调用方恰在此时取消或断开连接，已提交数据仍保持有效持久状态**，绝不执行反向回滚或补偿删除，客户端重试通过 [ADR-004](004-identity.md) 定义的幂等键安全重放。
3. **WAL、外键约束、事务迁移、在线备份与故障恢复**：
   - 显式启用 `PRAGMA journal_mode = WAL`、`PRAGMA foreign_keys = ON`、受控 `busy_timeout` 与优雅退出检查点（`wal_checkpoint(TRUNCATE)`）。禁止 Windows 与 WSL2 跨操作系统直接共用同一 SQLite WAL 文件。
   - 数据库 schema 迁移按连续版本号在显式 `BEGIN IMMEDIATE` 事务中执行（同步校验 `PRAGMA foreign_key_check`、更新 `schema_migrations` 与 `PRAGMA user_version`），迁移失败完整回滚且不损毁历史数据；遇到高于当前程序支持版本的 `user_version` 时快速失败返回 `UNSUPPORTED`。
   - 备份必须使用 SQLite Online Backup API（写入临时文件并通过完整性校验后原子重命名），**严禁直接复制活跃 `.db` 主文件**；在线恢复前必须先校验备份文件完整性，恢复后重申 WAL 与外键约束。
   - 明确物理边界：逻辑删除、FTS5 索引删除或 SQLite 空闲页清理不等同于 SSD 磨损均衡介质、文件系统日志或既有离线备份上的物理数据彻底消除。
4. **全文检索分词与强制安全限制**：
   - 正式采用 **`FTS5 trigram` 主索引 + 参数化转义的短关键词精确子串回退**：
     - 对长度 `>= 3` 个 Unicode 标量值的查询词项，使用双引号字面量转义后的 `FTS5 trigram` 倒排索引查询并按 `bm25()` 排序。
     - 对长度 `< 3` 个 Unicode 标量值的短关键词（如二字中文词），自动分流至严格转义通配符（`!`、`%`、`_`）的参数化 `LIKE ... ESCAPE '!'` 精确子串匹配，防止通配符与语法注入。
   - **三项强制检索安全边界**：所有生产检索接口**必须同时具备**：
     1. **项目级隔离（Project-Level Isolation）**：在 SQL 查询条件中强制限定服务端已授权的 `project_id`（及活跃状态过滤），禁止未授权跨项目扫描或召回。
     2. **查询时间限制（Query Execution Timeout）**：每次检索请求均受 `ExecutionGate` + `progress_handler` 语句执行超时约束，超时立即中断。
     3. **结果数量限制（Result Count Limit）**：强制执行受控分页与硬性单次返回条数上限（`LIMIT` 上界校验），防止大结果集耗尽内存或上下文窗口。

## 验证证据与后果

- [Phase 1C.1](../phase-1c1.md) 将 Daemon schema v2 迁移到 v3，保留既有应用标识、启动账本和备份预检。身份表与审计更新通过同一个 StorageWorker 写事务落盘。
- [Phase 1C.2](../phase-1c2.md) 将 Daemon schema 迁移到 v4。记忆当前指针、历史修订、审计和回执同事务提交。生产检索索引在 1C.3 按已选方案构建与验收。
Phase 1A 准入门槛已在 Windows x86_64、Linux x86_64、macOS ARM64 三个 Tier 1 原生环境全部通过实测验证（详见 [Phase 1A 验证报告](../phase-1a.md)，代码提交 `f4393ca` · Run `47620847208`，报告提交 `e500836` · Run `47621683830`）：

- [x] `bundled` SQLite `3.54.1` 在三平台原生编译、WAL 读写与 `PRAGMA foreign_keys = ON` 约束拒绝测试通过。
- [x] 正向版本迁移事务、迁移失败 DDL+DML 原子回滚、高版本拒绝以及真实子进程强杀（`TerminateProcess` / `SIGKILL`）后的 WAL 恢复一致性核验通过。
- [x] 未检查点 WAL 与活跃并发写入期间的分步在线热备及恢复一致性测试通过。
- [x] 有界通道满载背压拒绝、排队超时跳过、`progress_handler` 长查询中断回滚，以及 `COMMIT` 完成后调用方断开时的持久化与幂等重放验证通过。
- [x] 六类语料 33 条真值查询对比实证：`hybrid_trigram_fallback` 取得 `33 / 33`（100% 召回率、100% 精确率），三平台输出逐字节一致，1,224 篇扩展语料下 `p95` 延迟为 `505–1,256 µs`。
