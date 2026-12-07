# Phase 1C.2 · 记忆事务

负责人批准在可信本机目录、隔离数据库和测试凭据上开展此阶段。当前交付等待独立事务与授权复核。真实记忆数据及线上恢复为 **NO-GO**。

## 1C.1 最终基线

Phase 1C.1 主线合并为 `37ff77c06fc0062a0b6147c6aedb15889239f4fd`。第一父提交为 `c1fd551`，第二父提交为已审查的 `b1d73e16`。与第二父提交相比只新增审查原文、验收状态和证据文件属性。原文 SHA-256 为 `cc5b174d40446681d70ac88546cd2e42520ef0489c52d873fcedf4a50a4b9c97`。阶段分支 `codex/phase-1c2-memory-transactions` 从该主线合并建立。[Astra 独立复核原文](phase-1c1-review.md)

主线 [Run 47754068234](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47754068234) 4/4 **PASS**，覆盖 Windows Job `146413313000`、Linux Job `146413312633`、macOS Job `146413313042` 和依赖审计 Job `146413312906`。

## 数据模型与入口

Daemon schema v4 沿用 SQLite `STRICT`、WAL、外键、应用身份 `0x4d4e454d`、连续迁移账本和唯一 StorageWorker。

| 表 | 约束与内容 |
|---|---|
| `memories` | 项目、服务端 UUID、类型、当前状态和修订指针。延迟外键保证当前指针指向同项目同记忆有效修订 |
| `memory_revisions` | 从 1 开始的独立快照，包含标题、正文、标签、证据引用、编辑原因及 UTC 毫秒时间。用于归属校验的外键包含项目和记忆。主体与 Agent 配对受外键约束。项目会话 ID 作为历史来源保留 |
| `memory_write_receipts` | 存规范化请求的 SHA-256、已提交的记忆 ID、修订、事务时间和到期时间。引用同项目同记忆的实际修订 |
| `memory_audit_events` | 每次有效写入的一条脱敏事件，保存项目、记忆、修订、操作、主体和时间。审计不记录记忆内容、原因、标签、凭据、证据或幂等键 |

Agent 的主体、Agent ID、会话、来源类型和验证状态均在服务端生成。Agent 写入固定为 `agent_report` / `unverified`。正文、标题、标签、原因和证据引用一律视为不可信数据。Daemon 不打开证据引用，也不把证据字段作为授权事实。当前状态只允许 `active`。

两个传输使用同一个 MCP 处理器。实例管理员仅管理身份和凭据。普通 Agent 的操作由项目 scope 决定。控制协议版本为 `1.2`，状态响应通过 `memory_transactions` 声明该能力。

| MCP 工具 | 输入和结果 |
|---|---|
| `memory_write` | `project_id`、`kind`、`idempotency_key`、`content`。内容包含 `title`、`body`、可选 `tags` 和 `evidence_ref`。返回新 UUID、修订 1 和事务时间 |
| `memory_update` | `project_id`、`memory_id`、`expected_revision`、`idempotency_key`、`patch`、`reason`。patch 可替换正文、标题、标签、证据引用。缺省保留，证据显式 null 清除。无内容变化返回参数错误 |
| `memory_get` | `project_id`、`memory_id`、可选 `revision`。读取一个当前或历史快照及对应来源 |
| `memory_list` | `project_id`、可选 `after_memory_id`、`limit`。按 UUID 顺序返回摘要及下一游标 |
| `memory_history` | `project_id`、`memory_id`、可选 `before_revision`、`limit`。按 revision 降序返回修订来源摘要。正文通过指定 revision 读取 |

## 事务内授权、CAS 与幂等

中间件的认证结果仅标识凭据和所属主体。写入进入 StorageWorker 的 `BEGIN IMMEDIATE` 后，再用该身份查询凭据有效期、撤销状态、归属、目标项目 grant 和 `write` scope。撤销、降级或移除授权先提交时，记忆写入或回执读取被拒绝。项目未知和未授权返回相同的 403，失效凭据返回 401。已获项目权限但记忆归属其他项目时，按本项目内记录不存在处理。读取当前状态、列表和历史同样校验当次凭据及项目 scope。

通过授权后先处理幂等，再执行 CAS。作用域为 `(project_id, principal_id, operation, idempotency_key)`。有效输入按类型反序列化、统一 UUID 形式并排序标签，摘要覆盖操作、目标、预期 revision、patch/内容、编辑原因等规范化参数。JSON 空白和对象字段顺序不参与摘要，文本字节保留。相同键和摘要返回首次提交的同一回执，即使最新 revision 已前进。相同作用域内不同摘要返回 `CONFLICT`。无回执时，CAS 失败返回当前 revision，后续提交可显式以新 revision 和新键重试。

授权查询、CAS、快照、当前指针、审计、到期清理与新回执同事务。revision 递增采用不超过 JavaScript 精确整数上限的正整数。时间戳是事务生成的 UTC 毫秒。回执窗口为 24 小时。当前实现使用本机 UTC 墙钟判断 Agent 凭据及幂等回执是否到期。时间正常推进时，过期回执不再返回；新的成功写入会清理本次作用域与键的过期项，并另行清理最多 32 条到期记录。逻辑到期不等于物理删除。墙钟回拨可能使尚未清理的过期记录再次符合时间条件；墙钟前跳则可能使窗口提前结束。数据库已显式撤销的凭据不会仅因回拨而恢复。已提交事务不因响应超时、断连或取消而回滚，薄桥不自动重放。调用者只应在时间及窗口仍可信时通过同键同参恢复回执；时间异常或无法判定结果时，先对账，不能把查不到回执当作未提交。此处仅纠正现状描述，M-2 尚未修复。

生产检索索引为 **DEFERRED**。本阶段没有全文检索或索引维护入口。Phase 1C.3 须通过迁移从已提交的有效当前修订构建 FTS5 trigram 索引，并验证写入、索引和生命周期变更在同一事务生效。Phase 1A 的 trigram 加短词精确子串回退选型继续有效。

## 数据及资源预算

- UTF-8 字节上限为标题 128、正文 4,096、证据 256、编辑原因 256。标签最多 8 个，每个 32 字节，排序后存储，禁止重复。拒绝 NUL 和其他控制字符，正文允许换行、回车及制表符。
- 幂等键为 1～128 个 ASCII 字符，允许字母、数字、句点、下划线、冒号和连字符。每页默认 8、最多 16 项。列表和历史摘要分页时不返回正文。单个工具结果的 JSON 上限 12 KiB，在二次 JSON 转义后仍为默认 32 KiB 帧留出余量。
- HTTP 请求正文和 stdio 输入默认 32 KiB，维持现有限额。默认连接上限 64、已认证请求并发 32、StorageWorker 队列容量 32。记忆操作无空队位等待，排队截止和执行预算各 2 秒，沿用 SQLite 进度处理器及 HTTP 处理器默认 5 秒超时。SQLite 或 OS 调用若阻塞，调用方最终按对应超时和结果未知契约处理。
- 锁文件外部版本保持原样。协议复用已锁定的 `schemars` 生成参数 schema，Storage 复用 `sha2` 计算摘要。

## 1C.1 剩余风险

- **旧备份与线上恢复 / DEFERRED**。v4 拒绝把 v3 直接恢复到现库，但同版旧快照仍可能恢复旧凭据验证值与 grant。结构预检无法防止权限回退。这是线上恢复准入阻塞项。候选方案包括分离记忆与认证状态恢复，或恢复后统一停用 Agent 凭据、审查 grant 并重新签发。完整恢复架构待负责人另行批准。
- **签发回执对账**。实例管理员可使用 `identity list-agent-credentials <principal-id> [--after-credential-id ID]`，按主体分页读取最多 32 条，仅含选择器、后端、生命周期时间和数据库授权状态。查询不返回秘密或验证值。凭据操作键、孤立与过期安全存储槽清理仍待后续治理。
- **工作区移动 / DEFERRED**。登记路径是历史记录，目录对象移动后可能匹配旧登记。后续客户端和文件访问前须验收受控重绑与当次打开对象校验。新 cwd 或目录映射不会授予项目权限。

## 验证

| 项目 | 结果 |
|---|---|
| 本机 Windows 全量回归、Phase 0 探针及 Phase 1A 基准 | **PASS**。Rust 1.96.0，首次 workspace 全量 59 项通过。后续修改的记忆测试定向 7 项通过。Wire 探针通过，混合检索真值 33/33 |
| HTTP 与 stdio 的记忆授权、资源边界和错误语义 | **PASS**。实际 HTTP 在 100 Continue 后撤销凭据、移除 grant 或降级 scope 均拒绝分派后的写入或回执读取。客户端丢弃已提交的响应后用同键取回回执。真实 stdio 子进程验证读写 scope、CAS 数据和跨重启重放。原 Phase 1B.1 PostSend 不重放与本机 Arch WSL2 诊断均通过 |
| v3 → v4、CAS、回滚、授权竞态和结果恢复 | **PASS**。稳定队列屏障下同修订双写仅一方提交。注入修订、审计和回执三处插入失败，原指针、正文和记录数均保持一致。COMMIT 后通过已提交屏障再取消超时的等待，重启后同键取回原结果。验证旧 schema 的失败迁移回滚和成功升级 |
| 本机构建与静态检查 | **PASS**。workspace check、Storage 独立 check、fmt、Clippy。完整命令沿用工作流及开发文档的锁版本和平台设置 |
| 三平台原生 CI、Storage 独立构建、cargo-deny 和 cargo-audit | **PASS**。阶段分支四个作业均通过，见下表 |
| 完整路径 TOCTOU、真实客户端取消、断电、Agent OS 钥匙串、真实数据 | DEFERRED |

### GitHub 原生 CI

被测提交为 `e645d0edc9ffc832ba737f496b05238debed38c4`，由私有分支 `codex/phase-1c2-memory-transactions` 推送触发 [Run 47756105438](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47756105438)。三个原生作业分别执行 fmt、workspace check、Storage 单包 check、Clippy、workspace tests、Wire 探针和 Phase 1A 基准。三个日志均确认记忆 HTTP 授权与资源边界、确定性 CAS 和 COMMIT 后回执恢复通过。Windows 作业报告 60 项通过，本机 WSL2 实跑单列在上表。

| 平台或审计 | Job ID | 结果 |
|---|---|---|
| Windows x86_64 · `windows-2022` | [146419726878](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47756105438/job/146419726878) | **PASS** |
| Linux x86_64 · `ubuntu-24.04` | [146419726479](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47756105438/job/146419726479) | **PASS** |
| macOS ARM64 · `macos-15` | [146419726730](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47756105438/job/146419726730) | **PASS** |
| 依赖审计 · `ubuntu-24.04` | [146419726247](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47756105438/job/146419726247) | **PASS**。cargo-deny 与 cargo-audit 执行成功，审计扫描 227 个锁定依赖 |

本机依赖审计工具未安装，单独运行记为 **NOT RUN**。独立事务与权限复核仍待负责人安排。

Phase 1C.3 准入须经独立复核与负责人批准。复核重点包括事务中的授权顺序、未知结果复核、快照/审计/回执共同提交，以及后续索引构建的生命周期一致性。

## 独立审查归档状态

负责人根据 Claude Opus 5.5 对 `e645d0edc9ffc832ba737f496b05238debed38c4` 的独立审查摘要，批准 Phase 1C.2 在隔离目录和合成数据范围内合并，并允许审查原件后补。`docs/phase-1c2-review.md` 原件、SHA-256 和第 6 节八项条件均待归档核对；本文件不是独立审查报告。M-2 文档勘误不代表已修复。

只有在 1C.2 合并提交的三平台原生 CI 与依赖审计均通过后，才可在独立分支开始 M-1/M-2 有限批次。生产检索、正式归档/软删除/Purge 接口、完整 1C.3 验收或合并、1D 均未批准。真实数据与线上恢复继续 NO-GO。
