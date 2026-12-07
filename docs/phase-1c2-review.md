# Phase 1C.2 · 独立事务一致性与安全复核

> 复核者：Antigravity（Claude Opus 5.5），独立于实现方 GPT-6.2 Sol。本轮只读审查，未修改生产代码，未提交、推送、合并，未启动 Phase 1C.3。
> 动态复现只用了临时合成夹具，运行结束后已从工作树删除。工作树与 `102ecd7` 一致，唯一未跟踪文件是审查前就存在的 `mnemosyne-planning.zip`。

## 结论

**没有阻塞合并的 Critical / High 问题。建议负责人合并 Phase 1C.2，但范围仍限可信本机、隔离数据库和合成凭据。**

- **Phase 1C.3 合成数据开发：CONDITIONAL GO。** 须满足第 6 节的检索、归档、删除与 Purge 准入契约。其中 M-1 的外键与回执拓扑必须在 1C.3 迁移中解决。
- **真实记忆数据与线上恢复：NO-GO。**

## 1. 审查基线与范围

| 项 | 值 | 核实方式 |
|---|---|---|
| 仓库 / 分支 | `zhazhongshizi/Mnemosyne` / `codex/phase-1c2-memory-transactions` | 本机 HEAD 与 `origin` 一致，`git status` 显示 up to date |
| main | `37ff77c06fc0062a0b6147c6aedb15889239f4fd` | `git log` |
| 被测实现 | `e645d0edc9ffc832ba737f496b05238debed38c4` | CI `headSha` |
| 最新 HEAD | `102ecd7a77aab9c0ada47ff91500faf08877b739` | `git diff --stat e645d0e 102ecd7`：只改了 `docs/phase-1c2.md`，没有代码差异 |
| 主要范围 | `git diff 37ff77c..102ecd7`，共 28 个文件，+2175/−21 | 重点：`crates/storage/src/memory.rs`、`memory_v4.sql`、`worker.rs` 事务路径、`crates/daemon/src/mcp_server.rs`、`crates/protocol/src/memory.rs`、`identity.rs::project_access` 与对应测试 |
| 已读文档 | PLAN.md、AGENTS.md、ADR-003/004/006 的增量、docs/security.md、phase-1c1.md、phase-1c1-review.md、phase-1c2.md | — |

1C.1 已经审过的基础设施和身份结论直接沿用，本轮不重复取证：认证中间件、100-continue 后的分派、凭据存储、Host/Origin 和单例。

## 2. 已验证的正确实现

### 2.1 事务内授权硬门禁

- **生产写入口唯一。** `git grep` 显示，`create_memory` / `update_memory` / `get_memory` / `list_memories` / `list_revisions` 在生产代码中只被 `mcp_server.rs` 的 5 个工具调用。HTTP 和 stdio 共用这一处理器，stdio 只是转发到 HTTP 的薄桥。管理员身份走 `memory_agent()`（[mcp_server.rs#L179](../crates/daemon/src/mcp_server.rs)），`agent == None` 时一律返回 403。
- **不复用 `authorized_project()` 的旧读取结果。** [memory.rs#L388-L398](../crates/storage/src/memory.rs) 中，`mutate_memory` 在事务外只做纯输入校验和摘要计算。之后进入 `write_tx_with_options`，即 `worker.rs#L676` 的 `TransactionBehavior::Immediate`。`apply_mutation` 的第一条 SQL 就是 `authorize(tx, …, Scope::Write)`（[memory.rs#L258](../crates/storage/src/memory.rs)），它在同一事务里重新检查以下各项：
  - 凭据未撤销：`revoked_at_ms IS NULL`。
  - 凭据未过期：`expires_at_ms > now`。
  - 凭据归属：`c.principal_id = ?2`。
  - 项目 grant 与 write scope：通过 `LEFT JOIN identity_project_grants … AND g.scope='write'`（[identity.rs#L458-L487](../crates/storage/src/identity.rs)）。
- **授权先于一切资源和回执读取。** 回执查询（L262）、`read_memory` / CAS（L294）都在授权之后。所以撤权或降级后，即使用同键同参重放，也会得到 403/401，读不到历史回执。存储层测试已覆盖这一点：`authorization_precedes_receipts_and_resource_lookup` 中降级后重放 `"shared","A"`、移除 grant 后重放 `"shared","B"`、撤销后重放，计数都保持 `(3,3,3,3)`。HTTP 层也已覆盖：`memory_http_rechecks_accepted_writes_and_bounds_results` 在 100-continue 后降级或移除 grant，再提交已有回执的 `write1` 请求，得到 403；撤销凭据后得到 401。
- **原子性。** 授权查询、回执查询、CAS、`memories` 插入或指针更新、`memory_revisions`、`memory_audit_events`、到期清理和新回执，全部在同一个 `Transaction` 闭包里执行（L249-L369）。任何 `Err` 都会走到 `tx.rollback()`（worker.rs#L743-L746）。执行超时或取消在提交前由 `try_enter_commit` 拦截并回滚（L697、L727-L729）。提交失败时，rusqlite 的 Drop 加上显式 `ROLLBACK` 兜底（L715-L718）。
- **已提交的结果不会被误称为回滚。** `COMMIT` 成功后进入 `in_commit`，`progress_handler` 不再中断。即使接收端已经丢弃，也直接发送 `Ok`（L702-L713）。后续撤权只影响之后的事务，不改写已提交的修订，文档措辞正确。
- **读取隔离。** get、list、history 都在同一个 worker 闭包里先执行 `authorize(…, Read)`，再执行查询。所有 SQL 都带 `m.project_id = ?1`。分页游标只是 UUID 或 revision 位置，查询时不能脱离 `project_id` 条件，所以跨项目游标不会泄露数据（`expired_keys_can_be_reused_and_pages_have_project_scoped_cursors` 已断言 `!ids.contains(other)`）。未知项目与未授权项目都返回 Forbidden，因为 `LEFT JOIN` 的结果都是 `name IS NULL`。授权项目里引用其他项目的 memory_id，返回的 NotFound 与真正不存在的记录一样。

**线性化点与保证范围**

| 操作 | 线性化点 | 保证 | 不保证 |
|---|---|---|---|
| 记忆写入 / 更新 | 该事务的 `COMMIT`。授权在 `BEGIN IMMEDIATE` 之后求值。唯一 StorageWorker 连接持有 RESERVED 写锁，管理端的撤销、grant 和 scope 变更也必须经同一 worker 的写事务，所以不能插入到授权与提交之间 | 管理变更与记忆写入全序：先提交的撤权一定使后续写入和回执读取失败；先提交的写入保持有效 | ① 基于墙钟的过期只在授权查询那一刻判定，提交前最多还有约 2 s 执行预算。② 只限当前 Daemon 进程独占的数据库，外部篡改或旧备份恢复不在范围内（见 6.3）。③ 已提交但响应丢失时，调用方看到的结果是未知 |
| 读取 / 列表 / 历史 | worker 串行执行该闭包的时刻 | 授权与读取之间没有写入插入，因为只有单连接、单线程 | 读路径没有显式 `BEGIN`，完全依赖单连接串行。将来如果引入只读连接池，授权和查询必须放进同一个读事务快照（列入 1C.3 准入） |

### 2.2 CAS 与数据一致性

- `memory_id` 由服务端用 `Uuid::new_v4()` 生成（L282）。工具输入启用了 `deny_unknown_fields`，HTTP 测试已验证伪造 `memory_id`、`revision`、`principal_id`、`agent_id`、`session_id`、`source_kind`、`verification_status` 都会被拒绝。
- revision 用 `NonZeroU64` 表示，从 1 开始，`checked_add(1)` 并限制在 `≤ 2^53−1`；入参、出参和 SQL CHECK 三处都有校验（L141-L160、L307-L311，以及 SQL `BETWEEN 1 AND 9007199254740991`）。溢出时返回 Conflict，不会回绕。
- CAS 有两层：先在事务内比较 `current_revision != expected_revision`，返回 `RevisionConflict`；再执行条件 `UPDATE … AND current_revision = ?4` 并校验 `changed == 1`。`BEGIN IMMEDIATE` 下第二层是防御性冗余。`cas_competition…` 用队列屏障让两个更新同时排队，确认只有一个成功，另一个返回 `current_revision = 2`。
- 指针与快照：`memories (project_id, memory_id, current_revision)` 通过 `DEFERRABLE INITIALLY DEFERRED` 复合外键指向 `memory_revisions` 主键。修订通过 `(project_id, memory_id)` 复合外键回指 `memories`。回执和审计也用 `(project_id, memory_id, revision)` 复合外键，所以项目归属不能跨越。`(principal_id, agent_id)` 配对受外键约束，v4 为此新增了唯一索引。`foreign_keys` 已开启，状态端点和测试都确认过。
- 来源字段：`source_kind = 'agent_report'`、`verification_status = 'unverified'` 硬编码在 SQL 里（L241），并有 CHECK 禁止 `agent_report` 与 `verified` 组合。
- 无内容变化的更新返回 `INVALID_ARGUMENT`，不写入任何东西（复核探针 P1 已确认计数不变）。
- 尺寸约束在应用层与 SQL CHECK 中完全对应：title 128 B、body 4096 B、`tags_json ≤ 537 B`（8×32 B 全转义后的上界）、evidence 256 B、reason 256 B，`reason` 与 revision 的关系也有 CHECK。

### 2.3 幂等

- 作用域：`PRIMARY KEY (project_id, principal_id, operation, idempotency_key)`，查询也使用同样的 4 个字段。一个主体只对应一个 Agent（`identity_agents.principal_id` 是 PK），所以主体作用域实际等同于 Agent 作用域。
- 摘要：`SHA-256("mnemosyne memory request v1\0" ‖ serde_json(Mutation))`，覆盖变体（Create/Update）、project_id、memory_id、expected_revision、idempotency_key、kind、完整内容或 patch、reason。复核探针 P2 动态确认了以下规范化行为：
  - 字段顺序、JSON 空白、大写 UUID、标签顺序、create 中 `evidence_ref` 显式 null 与缺省，都得到同一回执。
  - patch 中 `evidence_ref` 缺省与显式 `null` 是不同语义，同键时返回 Conflict。
- 摘要用常量时间比较；同键异参返回 `CONFLICT`。幂等判断在 CAS 之前，所以已提交请求在 revision 前进后重试，仍会拿到原回执（`cas_competition…` 第 214-229 行）。
- 到期：查询条件是 `expires_at_ms > now`。到期后同键可以复用，旧行先删除。每次成功写入额外清理至多 32 条到期回执，清理有界。
- COMMIT 后断连、取消与重启：`committed_receipt_survives_response_timeout_cancellation_and_restart` 用已提交屏障和 `drop(request)` 模拟，重启后用新认证对象和同键同参恢复，`committed_at_ms` 一致。HTTP 层通过丢弃 100-continue 后已发送的连接再重试来验证。PostSend 不自动重放的契约沿用 1B.1 测试。

### 2.4 输入、预算与信息泄露

- UTF-8 字节限制、控制字符（Cc）拒绝、多行字段只允许 `\n\r\t`、幂等键只接受 ASCII 白名单，均已实现。HTTP 测试覆盖了超长、NUL 和 limit=17 的情况。
- **结果预算（复核探针 P3 动态测量）**：最坏情况是 title、body、evidence、reason 全部由需要转义的 `"` 组成，再加上 8 个 32 B 的 `\` 标签。此时 `memory_get` 首次 JSON 为 **10,510 B**，低于 12,288 B；二次转义后为 **20,558 B**，加上 JSON-RPC 封套仍远低于 32,768 B。stdio 帧和 bridge 的 256 KiB 响应上限都能容纳。12 KiB 后置校验在正常数据下不会被触发，所以不存在“已写入但永远读不出”的记录。
- 队列容量 32、记忆操作 `enqueue_wait = 0`、排队和执行各 2 s、列表最多 16 项，均有界。
- 错误信息是静态文本，不回显正文、凭据、幂等键或证据。审计表没有内容列。daemon 没有安装 tracing subscriber，所以 rmcp 不会输出请求参数日志。证据引用只作为存储和返回的字符串，没有文件读取、执行或外发路径。

### 2.5 迁移与对账

- v4 是追加式迁移，沿用应用身份 `0x4d4e454d` 和迁移账本。`v3_application_and_existing_identity_survive_failed_then_successful_v4_migration` 在 v4 SQL 末尾注入失败后，确认 `user_version = 3` 且没有残留 `memories` 表；重新打开后再次升级成功，admin、项目和启动账本都保留。
- 4 张新表都是 `STRICT`，`memories.status` 当前只允许 `'active'`。
- `list-agent-credentials` 只返回 credential_id、backend、签发/到期/撤销时间和派生状态，不返回 verifier 或秘密，并且仅限管理员通道调用（`daemon/identity.rs::execute_admin`）。
- 同版本旧备份仍可能带回旧凭据验证值和 grant，这一已知风险在 `phase-1c2.md` 的“1C.1 剩余风险”和 `security.md` 中都如实保留为 DEFERRED / 恢复阻塞项。

## 3. 发现

严重度定义：Critical 指可直接绕过授权或破坏已提交数据；High 指在当前合成范围内可触发的实质性完整性或安全问题；Medium 指契约错误、准入阻塞或显著测试缺口；Low 指加固或文档类问题。

### Critical / High

未发现。

### Medium

#### M-1 生命周期外键拓扑使 Purge 与“脱敏 tombstone 保留”互斥；删除回执会让旧请求复活已清除的数据（1C.3 准入阻塞，不阻塞本次合并）

- **位置**：[memory_v4.sql#L39-L63](../crates/storage/src/memory_v4.sql)（回执和审计都以 `FOREIGN KEY (project_id, memory_id, revision) REFERENCES memory_revisions`；审计 `PRIMARY KEY (project_id, memory_id, revision)`；`operation CHECK IN ('memory_write','memory_update')`），以及 [memory.rs#L262-L277](../crates/storage/src/memory.rs)（未命中回执就重新执行）。
- **触发条件**：1C.3 或之后实现 Purge 时。
- **动态复现（复核探针 P4，合成数据）**：
  1. 只删 `memories` 和 `memory_revisions`、保留审计和回执，结果是 `FOREIGN KEY constraint failed`，tombstone 保留方案无法实现。
  2. 先级联删除回执和审计再 Purge 后，用原 `(key, 相同请求)` 重放 `memory_write`，**生成了带原正文的新 memory_id**，计数回到 `(1,1,1,1)`。也就是说，24 小时内的客户端重试或恶意重放可以复活已清除的数据。
- **其他影响**：
  - 审计主键按 revision 设计，归档、删除、Purge 事件无法写入。
  - 回执里的 `request_digest` 是可离线验证的内容 SHA-256。对低熵正文，Purge 后保留摘要等于保留可被字典攻击的内容指纹。
- **准入要求**：见第 6 节第 4、5 项。

#### M-2 回执有效期和事务时间完全依赖可调墙钟；文档“过期回执不会重新进入窗口”在时钟回拨时不成立

- **位置**：[memory.rs#L261-L264](../crates/storage/src/memory.rs)、L351-L366；[migration.rs#L146-L152](../crates/storage/src/migration.rs)（`SystemTime`，早于纪元时 `unwrap_or(0)`）；[phase-1c2.md#L40](phase-1c2.md)。
- **静态分析（无可注入时钟，未动态复现）**：
  - **向后调整**：逻辑上已过期但尚未物理清理的回执会重新满足 `expires_at_ms > now`。之后复用该键的新请求会被误判为 Conflict；参数相同的请求会拿到旧回执。此外 `committed_at_ms` 在相邻 revision 之间可能出现非单调。
  - **向前跳变**：回执提前失效。`memory_write` 在结果未知时用同键重试，会**重复创建**记忆，因为没有内容级去重。`memory_update` 有 CAS 兜底，会返回 Conflict，但调用方无法从历史中确认胜出的修订是不是自己写的，因为历史不暴露幂等键或回执关联。
  - **早于纪元**：`now = 0` 会让 `project_access` 的 `expires_at_ms > 0` 恒为真，任何未撤销凭据都不会过期（1C.1 已有代码路径，本阶段沿用）。
- **影响等级**：在“可信本机墙钟”假设下不阻塞合并，但现有文档把回拨情况描述成不会发生，这是契约错误。
- **建议**：修正文档措辞，明确“24 h 窗口依赖可信墙钟，时钟步进会缩短、延长或复活窗口”。可选加固：持久化一个单调高水位时间，取 `max(now, last_committed_at)`；同时让 `now_unix_ms()` 在读不到时钟时拒绝服务，而不是返回 0。

### Low

| 编号 | 发现 | 位置 | 证据 |
|---|---|---|---|
| L-1 | 仓库内故障注入只覆盖 **update** 路径的三处 INSERT。create 路径、指针 `UPDATE` 失败、COMMIT 时延迟外键或 I/O 失败（worker.rs#L715-L724）都没有测试；`changed != 1` 分支在串行 worker 下不可达，也未测。复核探针 P1 动态补测：create 路径在修订、审计、回执三处失败后计数都为 `(0,0,0,0)`；指针 `BEFORE UPDATE` 失败后，新修订、审计、回执全部回滚，计数仍为 `(1,1,1,1)`。COMMIT 期失败仍未验证 | `memory/tests.rs#L303-L373` | 动态 |
| L-2 | `check_text` 只拒绝 Cc，不拒绝 Unicode 格式字符（Cf），如 U+202E、U+200B、U+2066。标题、标签、证据可用于显示欺骗（例如 `safe\u202Etxt.exe`），对将来的 GUI 或 Agent 摘要有风险 | `memory.rs#L106-L118` | 复核探针 P3 动态确认会被接受 |
| L-3 | patch 中 `title`、`body`、`tags` 的显式 `null` 被当作缺省（保留原值），只有 `evidence_ref: null` 表示清除。语义不对称，schema 描述只说明了 evidence。Agent 可能误以为 `"tags": null` 会清空标签 | `protocol/src/memory.rs` `MemoryPatch` | 复核探针 P2 确认 `title:null` 可以解析 |
| L-4 | 错误分类没有区分“确定未提交”和“结果未知”：提交前的执行超时、排队超时或取消统一返回 `UNAVAILABLE`，COMMIT 期 I/O 错误返回 `INTERNAL`。现有契约让调用方一律同键重试，所以是安全的，但客户端无法得知是否需要恢复 | `mcp_server.rs#L200-L240` | 静态 |
| L-5 | 记忆、修订和回执没有按主体或项目设配额。持有 write scope 的 Agent 可以让数据库无限增长；回执量受 24 h 写入速率约束 | — | 静态。归入真实数据门禁 |
| Info | `StorageHandle::write_tx`、`read`、`write_tx_with_post_commit_observer` 是 `pub`，属于进程内的授权逃逸口，但 HTTP 和 stdio 都无法触达（1C.1 已存在）。只读路径依赖单连接串行，见 2.1 | `worker.rs` | 静态 |

### 已排除的风险

- 通过旧授权结果写入、伪造来源或主体字段、撤权后读取回执、跨项目游标或 memory_id 探测、同修订并发双写成功、部分步骤失败后残留、revision 溢出回绕、二次转义超出帧预算、错误或审计泄露内容：上述风险均已经过测试或复核探针的动态验证排除，或通过静态分析确认不可达。

## 4. 测试证据核实

### 4.1 GitHub Actions Run [47756105438](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47756105438)

通过 `gh run view` 核实：`headSha = e645d0ed…`，`headBranch = codex/phase-1c2-memory-transactions`，`event = push`，`conclusion = success`。

| 作业 | Job ID | fmt / workspace check / **Storage 单包 check** / Clippy `-D warnings` / test | 6 个指定测试 | HTTP / stdio 记忆测试 |
|---|---|---|---|---|
| Windows x86_64 `windows-2022` | 146419726878 | 全部执行且成功 | 6/6 ok | `memory_http_rechecks_accepted_writes_and_bounds_results` ok；`agent_stdio_pins_credential_across_reconnect_revocation_and_slot_replacement` ok |
| Linux x86_64 `ubuntu-24.04` | 146419726479 | 同上 | 6/6 ok | 同上 |
| macOS ARM64 `macos-15` | 146419726730 | 同上 | 6/6 ok | 同上 |
| 依赖审计 | 146419726247 | `advisories ok, bans ok, licenses ok, sources ok`；cargo-audit 扫描了 227 个依赖 | — | — |

main Run 47754068234 已核实对应 `37ff77c`，`conclusion = success`。`102ecd7` 只修改文档，并带 `[skip ci]`，所以 CI 证据能对应到被测代码。

### 4.2 本机复跑（Windows x86_64，rustc 1.96.0）

| 命令 | 结果 |
|---|---|
| `cargo test --locked -p mnemosyne-storage --lib memory` | **PASS** 6/6 |
| `cargo test --locked -p mnemosyne-daemon --test daemon_security_and_lifecycle memory_http` | **PASS** 1/1 |
| 复核探针 `zz_review_probe_1c2`（4 项，合成夹具，运行后已删除；副本在审查会话的 scratch 目录，未纳入仓库） | **PASS** 4/4：P1 create/指针回滚与无变化更新，P2 线上 JSON 规范化，P3 最坏预算与 Cf 字符，P4 Purge 拓扑与复活 |
| 全量 workspace 测试、Clippy、cargo-deny/audit | 本机 **NOT RUN**（以 CI 为准） |

### 4.3 指定测试评估

| 测试 | 是否触及声明的失败点 | 备注 |
|---|---|---|
| `cas_competition_and_idempotent_replay_use_the_same_atomic_write` | 是 | 队列屏障确定性并发；revision 前进后重放仍返回原回执；同键异参 Conflict |
| `data_audit_pointer_and_receipt_rollback_after_partial_failures` | 部分 | TEMP TRIGGER 真实触发 `RAISE(ABORT)`，确实覆盖 update 的三处 INSERT，其中审计和回执两处位于指针更新之后，所以也验证了指针回滚。create 路径和 COMMIT 期失败未覆盖（L-1） |
| `authorization_precedes_receipts_and_resource_lookup` | 是 | 降级、移除、撤销后用**同键同参**重放，确实覆盖回执读取；也覆盖跨项目 NotFound 与 Forbidden |
| `expired_keys_can_be_reused_and_pages_have_project_scoped_cursors` | 是 | 用 SQL 把时间改到过去来模拟过期，不涉及时钟回拨（M-2） |
| `committed_receipt_survives_response_timeout_cancellation_and_restart` | 是 | 测试钩子 `write_tx_with_post_commit_observer` 位于 COMMIT 之后；重启后用新认证恢复 |
| `v3_application_and_existing_identity_survive_failed_then_successful_v4_migration` | 是 | — |

stdio 子进程验证了读写 scope、CAS 冲突数据和跨 Daemon 重启的回执重放，但**没有** stdio 并发测试，并发只在 Storage 层验证。这对薄桥可以接受。

## 5. 是否阻塞合并 / 合并建议

- 没有阻塞问题。**建议合并 Phase 1C.2**。M-2 的文档修正可以放在合并提交或 1C.3 首个提交中完成；L-1 的 create 路径故障注入建议在 1C.3 补进仓库。
- 合并后能力范围不变：仅限合成数据和隔离数据库。

## 6. Phase 1C.3（合成数据）准入契约 —— CONDITIONAL GO

只列必要条件，不提前设计实现。

1. **索引与写入同事务**：FTS5 trigram 索引行必须在设置当前指针的同一个写事务里，从当前修订写入或替换，可以用应用代码或触发器。v5 迁移在迁移事务内从 `memories.current_revision` 回填。需要加入一致性测试：活动记忆数等于索引行数，索引内容与当前修订一致；并对索引写入做故障注入，确认指针、修订、审计、回执一起回滚。
2. **检索隔离在候选阶段生效**：项目条件必须进入 FTS `MATCH` 候选查询和短词子串回退查询本身，在排序和 LIMIT **之前**生效，禁止“全局 top-k 后再过滤”。测试要包含高相关度的跨项目诱饵、未授权项目与不存在项目返回相同错误、分页游标绑定项目。授权与检索放在同一 worker 闭包或读快照中。
3. **状态迁移**：通过重建表扩展 `memories.status` 的 CHECK，保留延迟复合外键和 STRICT，并带迁移失败回滚测试。归档和删除必须带 `expected_revision`，作为 CAS 写入同一事务，并处理审计、回执、索引移除或标记。明确 get/list/history/update 对非 active 记忆的语义，update 必须拒绝。
4. **审计与外键拓扑（M-1）**：审计改为独立事件主键，`operation` 支持 archive、delete、purge。Purge 之后保留的脱敏 tombstone 不能再依赖 `memory_revisions` 外键：可以只关联 `(project_id, memory_id)` tombstone 表，或不设外键但校验项目归属。tombstone 中不得留下正文、标签、证据、原因或可逆摘要。
5. **防复活**：Purge 必须留下防重放标记，至少保留回执 TTL 时长。旧请求重放命中已清除记忆时，返回明确的 GONE 或 Conflict，**不得重新执行**。回执摘要用于幂等时，要么改为带实例密钥的 HMAC，要么在 Purge 时替换为不可逆标记。需要测试：Purge 后同键同参、异键同内容、过期后重放这几种情况的行为。
6. **索引物理清除**：Purge 要从 FTS5 shadow 表真正移除 token。external-content 表要用正确的 `delete` 命令并传入旧值，或者使用 contentless-delete。启用 FTS5 `secure-delete` 或执行 merge/optimize，并处理 WAL checkpoint 与空闲页（`secure_delete`）。验收时要证明数据库文件、WAL 和索引中都查不到被清除的合成内容。
7. **旧备份**：恢复同版本旧快照会带回已清除的数据，也会带回旧凭据（1C.1 High）。1C.3 不能声称“Purge 后不可恢复”，必须把这一点写进恢复门禁：例如恢复后重放一份独立保存的 Purge 账本，并统一重新签发凭据。
8. **时钟契约**：处理 M-2。生命周期操作的到期和排序以 revision 为准，不以 `committed_at_ms` 为准。

## 7. 真实数据和线上恢复：仍为 NO-GO

以下门禁仍须逐项实测通过：

- 恢复防回退：旧快照的凭据、grant 和已清除数据，加上签发回执对账（1C.1 High/Medium）。
- 完整路径 TOCTOU 与工作区目录对象移动后的重绑。
- 实际断电和 OS 崩溃后的 WAL 一致性（目前只验证了进程强杀）。
- 官方 Codex / Antigravity 客户端的实际取消、超时和未知结果恢复，目前为 `unknown`。
- Agent 的 OS 钥匙串后端、M1b 以及非默认文件系统。
- 归档、删除、Purge 及其索引物理清除的独立验收（第 6 节）。
- 配额与磁盘耗尽行为（L-5），以及时钟契约（M-2）。

## 8. 证据类别汇总

| 类别 | 条目 |
|---|---|
| 静态源码发现 | M-2、L-4、L-5、Info，以及第 2 节中的授权顺序、线性化分析和日志与泄露检查 |
| 动态复现（复核探针，合成数据） | M-1（Purge 拓扑与复活）、L-1 补测（create 和指针回滚）、L-2（接受 Cf 字符）、L-3（`title:null`）、最坏结果预算 10,510 / 20,558 B、线上 JSON 摘要规范化 |
| 已有测试与 CI 证据 | 第 4 节 |
| 未验证 | COMMIT 期 I/O 或延迟外键失败、时钟步进实测、实际断电、官方客户端取消、Agent OS 钥匙串、完整路径 TOCTOU、旧备份权限回退的缓解方案 |

---

本轮复核到此结束，等待负责人决策。没有执行合并、提交、推送，也没有启动 Phase 1C.3。
