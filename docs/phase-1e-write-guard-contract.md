# Phase 1E · 服务端写入硬护栏设计合同

状态 **Proposed** · 第一批，仅供独立 Reviewer 审阅 · 2026-12-11。设计基线 `d9c92b5378e02d0a1befa52728c2f81ffa7e9c22`。

[候选 ADR-009](adr/009-project-write-permits.md)记录决策，[验收矩阵](phase-1e-write-guard-verification.md)定义证据。采用 Astra 的方案 A。历史 [Turbo 审批偏离](phase-1e-limited-bootstrap.md)继续按原报告记账。并行归档分支 `fb48725` 记录的跨停机只读通过独立成立。服务器按已授权的项目、写操作、次数和逻辑字节准入。官方客户端仍须逐次人工审批。服务端看不到可靠的人工审批证明或客户端会话身份，许可证也无法证明某段正文已经获得授权。

## 1. 基线路径及覆盖

[Daemon 路由](../crates/daemon/src/lib.rs)提供受认证的本机 HTTP MCP 与独立 `/control/identity`。[`stdio` 薄桥](../crates/bridge/src/stdio_bridge.rs)使用指定 Agent 凭据转发到同一 HTTP 服务。[MCP handler](../crates/daemon/src/mcp_server.rs)取认证身份，[Storage](../crates/storage/src/memory.rs)在 `BEGIN IMMEDIATE` 内重新核验凭据、项目 grant 和代次。许可证在共同事务入口 `apply_mutation` 强制执行，下面六个变体必须显式映射操作。后续普通写入口在这一边界声明计费与授权映射才可开放。

| 普通 MCP 入口 | Storage 写入口 | 计费操作名 | 关键副作用 | 首轮合成许可 |
| --- | --- | --- | --- | --- |
| `memory_write` | `create_memory` | `memory_write` | 新记忆、首修订、FTS、审计、回执 | 1 |
| `session_checkpoint` | [`write_checkpoint`](../crates/storage/src/memory/checkpoint.rs) | `session_checkpoint` | working 记忆、首修订、checkpoint 和项目内精确修订引用、FTS、审计、回执 | 1 |
| `memory_update` | `update_memory` | `memory_update` | patch、CAS、完整新修订、FTS、审计、回执 | 拒绝 |
| `memory_archive` | `archive_memory` | `memory_archive` | 状态 CAS、新修订、移出 FTS、审计、回执 | 拒绝 |
| `memory_soft_delete` | `delete_memory` | `memory_delete` | 状态 CAS、新修订、移出 FTS、审计、回执 | 拒绝 |
| `memory_reactivate` | `reactivate_memory` | `memory_reactivate` | 状态 CAS、新修订、恢复 FTS、审计、回执 | 拒绝 |

`project_check_write` 继续报告 grant 与 `write_generation`，帮助文字注明实际提交需要有效许可证。其余读取、health 和 MCP 协议方法保持现有授权。证据复核和经确认的 Purge 只有管理员控制路径，沿用各自条件与审计。身份、工作区、备份、时钟管理和停机也保留各自授权。核对 CLI、控制路由和插件只通向已有服务。普通 Agent 无后台写入路径，`StorageHandle::write_tx` 属内部基础设施，服务边界外不得直接暴露它。

## 2. Schema v12 → v13

沿用 [迁移账本](../crates/storage/src/migration.rs)与 ADR-003。追加 `write_guard_v13.sql`，保留 MNEM application ID、v1–v12 名称、SQL 和校验。单个 `BEGIN IMMEDIATE` 创建结构、回填 grant 版本、`foreign_key_check`、记录 v13 和更新 `user_version`。失败恢复 v12；重启按账本重试。全新库也走同一迁移。无 schema 降级。拟在 Daemon v13 写连接上于任何迁移或管理/业务写之前启用并核验 WAL `synchronous=FULL`，独立 Phase 1A 验证库保留原配置。现行 NORMAL 允许主机故障丢失已确认的保护启用或已用键，旧凭据可能因此回到兼容路径。FULL 需要在首批实现复核同步开销，实际设备断电与独立可信状态整体回退另有门禁。 [SQLite synchronous 模式](https://www.sqlite.org/pragma.html#pragma_synchronous)下面是实施约束，SQL 应直接表达可验证的约束，限时与跨表状态仍需事务校验。

| 结构 | 列及约束 |
| --- | --- |
| `identity_project_grants` | 重建表，保留原四列值和原索引，增加 `auth_version INTEGER NOT NULL UNIQUE`。按 `(principal_id, project_id)` 稳定排序分配正整数，保留原 `session_id`。新增单行版本分配器，初值等于回填最大值或 0。在同事务中单调分配，范围 1–2⁵³−1，耗尽失败。版本的唯一和不可复用承诺针对已提交的授权状态。 |
| `project_write_protection` | 每项目至多一行，PK/FK `project_id`，`enabled_at_ms`、`enabled_by`。管理员外键包含 `kind='admin'`。缺行代表兼容模式。启用是单向转换。 |
| `project_write_permits` | 服务生成 `permit_id` PK，`issue_request_id` UNIQUE、签发请求摘要 BLOB(32)，`project_id` FK 指向已保护项目，`principal_id`、`credential_id` 按复合 FK 指向确切凭据及其所属主体（给凭据表追加对应 UNIQUE 索引），持久保存 `auth_version`、`write_generation`、`daemon_instance_id`、`issued_at_ms`、`expires_at_ms`、`run_deadline_ms`、启动内单调截止毫秒、`billing_version`、管理员 actor（含 `kind=admin` 的复合 FK）、总次数/单次字节/累计字节限额和已用总次数/字节数。终止标记为 `closed_reason` 和 `closed_at_ms`，同时为空或同时非空。许可绑定字段与限额写入后固定。 |
| `project_write_permit_ops` | FK `permit_id`，PK `(permit_id, operation)`，只接受首表六种操作，存正整数操作上限和已用次数。无行表示拒绝。两层计数非负且不超各自上限。 |
| `memory_write_receipts` | 加可空 `permit_id` FK。保留原主键 `(project_id, principal_id, operation, idempotency_key)`、摘要算法、目标修订关联和 TTL。v12 回执的 `permit_id` 为 NULL；受保护提交必须写入绑定的许可 ID。 |
| `protected_write_keys` | PK `(project_id, principal_id, operation, key_mac)`，FK 项目和主体。32 字节 MAC 复用 [replay_guard](../crates/storage/src/replay_guard.rs)现有每库密钥与确切作用域。受保护成功保留 `permit_id` FK、`charged_bytes`、`committed_at_ms`，旧历史保留行的后三列均为空。无正文、原始幂等键、请求摘要、目标记忆 ID 或修订。 |
| `write_guard_admin_events` | 复用现有审计模式，单独受限枚举 `enable` / `issue` / `revoke`。记录项目、操作者、时间及适用的许可 ID。系统失效的原因反映在许可状态。保留现有证据和身份审计表。 |

每个项目用静态部分唯一索引 `UNIQUE(project_id) WHERE closed_reason IS NULL`，避免依赖 SQL 的当前时间条件。另设 `UNIQUE(project_id, credential_id)` 覆盖历史，保证该项目的同一确切凭据至多获得一张许可证。保存许可历史和已用键标记；其占用计入后续存储治理。FK 检查覆盖重建后的新旧关系，验证用 SQL 查账，且追加迁移后将测试专用的候选库 schema 引用提升到 v13，保留现有拒绝条件。

迁移不启用任一项目，也不签发许可证、不调整既有回执的 TTL。管理员启用项目时，在同一事务中锁定保护状态，并预留该项目当时仍保留的既有回执键和有期限的防重放标记（含已有离线候选结果记录的 MAC）。旧回执给不出确切凭据和许可绑定，启用后只产生已保留键冲突，避免把旧回执变成新写入。用项目索引限量扫描候选，候选总数超过 16,384 或时限 15 秒则整笔失败，保护状态保持原值。已经按 v12 规则清理的旧键无法从 v12 恢复，启用状态只在管理员看到成功收据后可用于受控试验。

## 3. 保护状态、绑定和生命周期

1. **启用。** 管理员清点在途写入，选择项目并明确确认保护。以 worker 事务排序为界，在启用前提交的写入按当时的兼容模式处理；启用后旧凭据的写 scope 单独无效。已启用且无许可的项目对普通 Agent 保持可读。
2. **授权版本。** 新增 grant 或实际改变 scope 时分配新版本。同 scope 更新是空操作，保持版本和原 `session_id`。删除 grant 同事务关闭绑定许可证，重新授予获得全新版本；scope 改变也同事务关闭旧证。签发和消费都查询确切 `(project, principal, auth_version)` 的当前 write grant。凭据撤销同事务关闭绑定许可证，重签生成另一 credential ID。许可无需保存认证材料，也无需查询 keyring 来源来推断身份。
3. **签发。** 仅在已保护、存在有效 write grant、凭据属同一主体且当前有效、可信时间可用时执行。每轮使用专用的新凭据，先签发许可证再将凭据选择器交给 Agent。v13 建议要求凭据的 `issued_at_ms > enabled_at_ms`，同毫秒签发的凭据按不符合条件处理。许可证绑定当前 Daemon `instance_id` 与现有全库 `write_generation`。若项目未关闭行已明确失效，签发事务先以明确原因关闭，再插入新证；仍有效则 `CONFLICT`，不隐式替换或补额。再次签发使用新凭据及新管理请求 ID，并走同样的显式审批。两类写入的生效点都在服务端 worker；网络到达时间与客户端提示框时间没有授权语义。
4. **消费。** 同时核对项目、主体、确切凭据、授权版本、现行代次、本次 Daemon 实例、可信时限和操作 allowlist。请求 `write_generation` 继续遵循零代次可省、非零代次必须匹配规则。预算耗尽是仍有效许可证的余额状态，允许在原证有效期内按第 5 节重取相同回执。额度耗尽不释放签发槽。许可证撤销或有效截止前，管理员须显式撤销才可更换。
5. **失效。** 显式撤销、grant 变化、凭据撤销/到期、代次变更、可信截止、重启和可观测时钟故障均挡住后续写入及普通回执重取。撤销只接受项目加精确许可 ID，不影响其他证。结束态单向，记录保留，预算无需清零。重启马上按 instance ID 拒绝原许可，原计数仍可对账。时钟恢复在现有事务内推进代次、撤销凭据并标记旧许可证失效，保留已用键。`status` 按有效谓词读取，签发可惰性落盘确定的关闭原因，无需定时任务。时钟不可信时允许显式撤销，用可信下界标记并注明时间来源，禁止签发。
6. **时限。** 在同一 worker 内使用 [SecurityClock](../crates/storage/src/clock.rs)的持久墙钟下界和单调读数；入队截止不作为许可时间。实际截止 `min(now + ttl, credential.expires_at_ms, run_deadline_ms)`，以排他端点比较。用签发时的单调读数加剩余时长生成同实例的第二道截止。读取门禁和进入提交前都须通过当前墙钟及单调截止，进入提交是最后授权点。提交和磁盘 I/O 可能跨过截止，已进入提交的事务按成功或未知处理。签发须在进入提交前用同一时钟规则复验，避免发布已到期的许可。受保护事务的墙钟复验不在事务内另开写入。复验将本代次已接受的最大墙钟时间保存在 worker 内存的单一水位。许可判断至少使用该水位，因此业务回滚和小幅回摆无法恢复已观察到的许可过期。前置持久水位继续按既有 SecurityClock 规则更新。现有 SecurityClock 执行真实时间观察时，如遇可观测回拨、异常跳变或时钟不可用，锁住本 `(instance_id, write_generation)` 的旧许可证。恢复可信时间后仍需重启或完成既有经批准的时钟恢复，由新代次显式签发。本实例只保留当前代次的单一故障闩锁和墙钟水位。重启本身是失效边界。

运行时不持有厂商令牌、无需新增 PAL 或供应商依赖。升级启用是安全管理动作，不能通过设置为空、许可证不存在、读状态失败或排队超时切回兼容模式。正式受管恢复维持 [决策 A](phase-1e-recovery-decision.md)，旧快照恢复仍在门禁外。

## 4. 管理端和边界参数

沿用 [AdminIdentityRequest](../crates/protocol/src/identity.rs)、[daemon 管理路由](../crates/daemon/src/identity.rs)的管理员 bearer、`management` 锁、认证代次重验与受控 CLI。命令名以下为候选；控制协议小版本拟从 1.3 到 1.4，原命令及管理消息维持兼容。旧服务对新增命令清楚返回不支持或由 CLI 按公布的控制版本先行拒绝。普通 bearer 即使伪造请求体里的管理员 ID 也过不了控制路由；管理员 bearer 走普通 MCP 写工具同样无 Agent 身份。

| 变体 | 请求及结果 |
| --- | --- |
| `EnableProjectWriteProtection` | `project_id` + 显式确认，返回原始启用记录。相同项目重复启用只读回现有记录。 |
| `IssueProjectWritePermit` | `issue_request_id` UUID、`project_id`、`principal_id`、`credential_id`、`expected_auth_version`、`expected_write_generation`、`ttl_ms`、`run_deadline_ms` 和显式预算。成功返回许可证 ID、绑定、有效截止及初始预算。管理员先从 status 读版本，避免审阅之后发生降权再授予。相同请求 ID 与规范化参数一致时只返回原签发结果及当前状态；异参冲突。规范化请求摘要留在签发记录，含全部签发入参及明确的枚举映射。 |
| `RevokeProjectWritePermit` | `project_id` + `permit_id`，返回当前终态及原终止证据。对已关闭的同证重复调用无副作用。撤销可用性独立于预算和时钟健康。 |
| `ProjectWriteProtectionStatus` | `project_id`，可选查询 `principal_id` 与 `permit_id` 或 `issue_request_id`。返回保护状态、指定主体的当前 grant 及代次、当前开放证或指定历史证、剩余额度和时钟状态。点查，无全库扫描或任意过滤。查询不推进安全时钟或修改许可证。 |
| `ProtectedWriteOutcome` | `project_id` + `principal_id` + 操作名 + 原幂等键，按 MAC 点查。结果只有 `committed`（许可证、计费、提交时间）、`reserved_legacy` 或 `not_observed`，无原回执、负载、目标或密钥。CLI 由受控标准输入读取原键，避免落在 argv 或日志。 |

状态查询在同一 worker 读快照上执行，读取持久下界和已观测的实例内时钟状态，无需采样墙钟。时间不确定时返回最后可信下界及 `clock_unavailable` 或 `eligibility_unknown`，避免把账面 OPEN 当成可写。提交结果的 MAC 点查可独立于时钟正常性进行。请求字段严格解析，拒绝未知操作和重复操作条目。有界样例基线如下，最终产品上限待确认。

| 参数 | 服务端候选范围（整数） | 首轮合成配置 |
| --- | --- | --- |
| 总次数 | 1–32 | 2 |
| 每操作次数 | 1–总次数，最多六项，合计至少总次数。省略即 0。 | 写记忆 1、checkpoint 1，其余省略 |
| 单次逻辑字节 | 1–16,384 | 8,192 |
| 累计逻辑字节 | 单次限额–min(262,144, 总次数 × 单次限额) | 12,288 |
| 请求 TTL | 1–1,800,000 ms，实际截止必须晚于可信当前时间 | 至多 720,000 ms，且受凭据和本轮运行截止约束 |

操作限额与累计检查使用显式整数范围、`checked_add` 和 checked 算术。超过预算直接拒绝，没有自动续期、充值或重试。可显式配置 CAS 类操作用于独立合成夹具，首轮官方客户端许可始终按表中两种操作配置。

## 5. 提交、幂等与未知结果

同一 `BEGIN IMMEDIATE` 内按以下次序。安全时钟下界的前置持久观察与既有语义一致，可独立推进；管理员审计、普通写入和预算互不借用。普通拒绝无逐次持久审计行。

1. 现行凭据与项目 write grant → 检查请求代次 → 查项目保护状态 → 保护项目检验有效许可及操作范围。任一失败先于读取目标、回执或预算详情。
2. 保留现有 Purge / 时钟恢复的暂时防重放检查。按旧四元组读取回执并按 MAC 查永久已用标记。原证仍有效且绑定一致、回执尚在 TTL、内容摘要一致、目标与精确提交修订仍存在且当前状态满足现有要求，才原样返回回执。重放在预算检查之前，且无需以旧 `expected_revision` 再做 CAS。任何跨证、旧凭据、旧授权版本、旧代次、Purge 预留、过期回执或异参不得原样回执或再执行。其他有效证收到稳定的键已用冲突，禁止回退到“查无回执就新写”。
3. 新键计算完整写入计划（CAS、状态、容量、引用及实际落库数据）。按配套计费格式计费，用同一事务内有条件的更新扣总次数、操作次数和逻辑累计字节；检查受影响行数，准入偏序维持 worker 串行。然后写修订、更新当前指针/状态、checkpoint 引用、FTS、原审计、原回执与永久标记，任何失败整笔回滚。实现可在事务内稍后扣账，前提是错误统一回滚且响应仅在 COMMIT 成功后发布。
4. preflight 验证继续在 worker 上执行。将落定的当前代次、有效期与时间水位传到 `ExecutionGate`，在其将请求切换为 `in_commit` 的同一次临界区完成最终时钟和时限复验，并保留执行超时/取消判定。在 gate 临界区不执行 SQL，避免 progress handler 重入。获得提交权后不因请求断开而补偿回滚。余额最后一笔竞争恰好一笔通过，撤销和写入以实际 worker/SQLite 顺序判定，撤销的成功结果出来后旧证再无新的授权提交。
5. 已发送后断线、超时、进程退出或提交阶段 I/O 错误可能结果未知。CLI / 薄桥不自动重放可能已派发的写入。沿用薄桥对明确未派发的连接失败及带拒绝标记的认证失败的有限恢复。由管理员用查询接口对账。`not_observed` 仅表示该读快照无记录。需确认无旧请求仍能提交，先撤销目标许可证或核实已确实失效，再在 worker 上查询；遇存储不可用继续保留未知。COMMIT 错误后须确认连接已回到 autocommit，无法确认时隔离 worker、停止业务接入，待干净重开后再查询。只对已知完成且可确认回滚的失败作未提交声明。不得换证、换键补写同一不明意图。对于已知提交只回读证据，经过新的人工授权才可作新的独立业务写入。

永久标记只保留成功证据和拒绝重放需要的最少信息。普通回执保持 24 小时 TTL，并可因 Purge/时钟恢复按既有规则删除。永久标记不会因回执清理、Purge、授权/凭据/代次变动或重启被清除。管理员据此只能确认提交/保留状态；有效许可下能够返回的普通回执仍受目标适用性约束。未保护项目完整保留原回执 TTL、清理和复用规则。

## 6. 协议、日志与实施顺序

- MCP 保持现有输入、工具名、成功回执和审批交互。凭据或 scope 不合法仍用现有 401/403 与桥映射。scope 通过后的许可证、操作或预算拒绝建议保留 HTTP 200 JSON-RPC 业务错误，分别用现有 `-32001` / `-32029` 及固定 `reason`（`write_permit_required`、`write_operation_denied`、`write_budget_exceeded`）。回执冲突用 `-32009`，提交状态未知/时钟阻断用 `-32008` 且区分原因。预提交参数错误、CAS 冲突、排队背压沿用现有语义。禁止把预算冲突包装成会触发薄桥实例重协商的 HTTP 409。
- 失败原因只取固定小枚举，默认按进程维护饱和计数，可节流汇总到原诊断日志。无每次拒绝的 DB 行、无按客户 ID 增长的维度、无 bearer、路径、正文、摘要、原始幂等键、请求/响应体或凭据选择器。已有请求体、连接、队列和执行上限继续执行。
- 实现批次依序为：迁移与旧二进制夹具、管理路径及身份失效；计费编码与六入口事务接线、永久预留及对账；最后运行故障注入、三平台 CI 与双官方客户端合成验证。变更落点见[验收矩阵](phase-1e-write-guard-verification.md)，各批均在合成库验证，保留已有回归。
