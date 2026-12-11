# Phase 1E · Windows 首次真实自举库跨停机只读恢复报告（脱敏归档版）

> **结论：`PASS`（限定范围：正常停机后原位只读盲读恢复、全程 `Request Review` 审批合规、业务记录不变、凭据核销与停机清场通过）**  
> 本报告归档 2026-12-11 在 `main` @ `d9c92b5378e02d0a1befa52728c2f81ffa7e9c22` 上经项目负责人批准、沿用 Astra High 独立审查 `CONDITIONAL GO` 约束开展的**首次真实自举保留库跨停机只读恢复**。在正常停机 **`29 分 27.88 秒`（`1,767.88s`）**后，原位复用既有受保护私有 NTFS 持久化真实库（不新建数据库、不导入快照、不执行正式受管恢复），由独立外部 PowerShell 启动新 Daemon 实例，通过独立短期只读凭据、独立插件与 stdio 桥，在全新 Antigravity 会话中全程 **`Request Review` 逐次人工审批**完成盲读恢复，随后完成撤权、凭据核销、安全停机与残留空闲桥清理。  
> **保留既有历史结论与严格范围边界**：首次有限真实自举写入阶段仍保留 **`PASS WITH PROCEDURAL DEVIATION`**（[首次有限真实自举报告](phase-1e-limited-bootstrap.md)，如实记录写入阶段未关闭 Turbo 的流程偏离）；**本轮只读 `PASS` 不覆盖该历史流程偏离，亦不扩大适用范围**。整体 Phase 1D/1E 仍维持 **`PARTIAL`**；实际受管恢复（决策 A 关闭）、异常断电恢复、旧快照回退/线上恢复、反向原生真实交接、Linux/macOS 真机客户端、长期无人值守、开放真实写入、正式自举及 Phase 2 均维持原有门禁。

结构化脱敏证据见 [`docs/evidence/phase-1e-real-db-readonly-recovery-windows.sanitized.json`](evidence/phase-1e-real-db-readonly-recovery-windows.sanitized.json)。本机受保护的真实持久化记忆库原位保留，不纳入公开仓库；公开件省略真实记忆与检查点正文、标题、检索原词、本机绝对路径、用户名、主机名、聊天 ID、本地端口、进程号及原始实例/数据目录/项目/工作区/主体/代理/会话/凭据/记录 UUID。

---

## 1. 基线与执行边界

| 维度 | 固定基线 / 实测事实 |
| :--- | :--- |
| **仓库基线** | `zhazhongshizi/Mnemosyne` · `main` @ `d9c92b5378e02d0a1befa52728c2f81ffa7e9c22`（与 `origin/main` 一致，PR #9 已合并，工作树全程干净；较首次自举基线 `91acc0d` 前进 3 个纯文档归档提交） |
| **二进制与源码一致性** | 复用 `d968b36` 构建的 Windows x86_64 release `mnemosyne.exe`（`13,033,984 B`，SHA-256 `388a32933c03483664f55c2a288582b87726bcfbc0ba9121f813688471ba41e5`）；`d968b36..d9c92b5` 之间 `crates/`、`apps/`、`Cargo.toml`、`Cargo.lock` 差异为 `0` |
| **官方客户端与工具** | Antigravity App `2.39.0` + `agy` CLI `1.5.25`（静态校验 `agy plugin validate --strict --json` 退出码 `0`）；`0` 全局配置改动 |
| **原位复用与隔离边界** | 原位复用首次有限真实自举保留的受保护私有 NTFS 持久化目录（不新建数据库、不导入快照、不执行正式受管恢复）；单本地账户无外部继承 DACL；仅 `127.0.0.1` 认证回环；`os-keyring`（Windows Credential Manager）；独立外部 PowerShell 手动启停 Daemon；独立隔离只读辅助工作区与独立严格 kebab-case 插件/服务键（`mnem-bsr` / `mem-bsr`），与旧写方隔离 |
| **时间、资源与权限预算** | 自新实例 `endpoint.json` 的 `started_at_unix_ms` 统一计时：短期只读凭据 `< 13` 分钟（`< 780s`）服务端硬失效、15 分钟内停机；WAL `<= 16 MiB`、数据+运行 `<= 64 MiB`、剩余磁盘 `>= 1 GiB`；仅授予既有项目 `read` 权限，全程保持 `Request Review` 逐次人工审批，严格禁止业务写入 |

---

## 2. 预检、盲读执行、数据不变性与清场证据

| 核验项 | 实测结果 | 判定 |
| :--- | :--- | :--- |
| **停机前只读预检与停机跨度** | 启动前核对保留库为 `356,352 B`、SHA-256 `836c769bdce9edd61a90f817c77912dfee918a5082558f31a7c4e1a334c30edc`（与首次自举归档逐字节一致）；以 `mode=ro&immutable=1` 确认 `PRAGMA integrity_check = ok`、全部 25 张表行数 100% 吻合；无 `-wal` / `-shm` / `endpoint.json`，`shutdown.json` 仍为原实例且 `failures = []`；`icacls` 与 `doctor` 确认目录及主库均为单用户受保护私密权限、`os_keyring_available = true`、`daemon_state = "stopped"`（`status` 退出码 `6`）；库内未撤销凭据 `0`、活跃授权 `0`、Win32 `CredEnumerateW` 全 `0`（`1168`）、存活 `mnemosyne` 进程 `0`、剩余磁盘 `69.28 GiB >= 1 GiB`。上次安全停机落盘至新实例启动的**精确跨停机跨度为 `29 分 27.88 秒`（`1,767.88s`）**。 | **PASS** |
| **新实例启动与只读配置** | 外部独立 PowerShell 原位启动新实例（`boot_seq = 2`、`recovered_stale_instance = null`、`SQLite 3.54.1 wal`、`schema_version = 12`、`control_protocol_version = 1.3`、`rejected_connections = 0`）。代理侧在 **`0.86s`** 内完成新独立只读主体创建、仅授予既有项目 `read` 权限、签发短期只读凭据（`TTL = 680s`，硬失效偏移 `+756.09s < 780s`），以及独立隔离只读工作区插件 `mnem-bsr` / `mem-bsr` 严格校验（exit `0`）。 | **PASS** |
| **全新会话盲读与 `Request Review` 审批** | 全新 Antigravity 会话经独立只读 stdio 桥连接，**全程关闭 Turbo、保持 `Request Review` 逐次人工审批**，**0 次写入工具调用、0 次本地仓库文件读取**，未提前提供任何记忆标题、正文或 checkpoint 内容。<br>- 首次尝试遇新工作区插件冷启动竞态未挂载服务，确认独立桥拉起后新建会话连通；<br>- 连通后 `daemon_health` 返回新实例，但纯 MCP 协议面缺少 `project_id` 发现工具（非 UUID 入参报错 `expected a project_id UUID`，未授权全零 UUID 被服务端正确拦截为 `HTTP 403`，验证零信任项目隔离生效）；<br>- 仅向同一新会话补充提供 `project_id` UUID 后，新会话在 **`19s`**（MCP 读调用执行 `15s`）内通过 `project_context`、`memory_list`、`memory_get (x2)`、`memory_history (x2)` 完成全部 2 条记录盲读恢复（全会话合计 `9` 次 MCP 只读调用 + `1` 次 `list_resources`）。 | **PASS** |
| **业务记录 100% 不变核验** | 停机后以 `mode=ro&immutable=1` 复核保留库（`PRAGMA integrity_check = ok`）：<br>- 业务记忆与恢复表全部零变动：`memories = 2`、`memory_revisions = 2`、`memory_checkpoints = 1`、`memory_checkpoint_refs = 1`、`memory_write_receipts = 2`、`memory_audit_events = 2`、`memory_search_rows = 2`、`memory_erasure_tombstones = 0`、`memory_evidence_reviews = 0`、`memory_replay_blocks = 0`、`write_generation = 0`、`clock_recovery_events = 0`、`offline_recovery_candidate = 0`、`offline_recovery_outcomes = 0`；<br>- 项目记忆（`kind = project`，rev `1`，`status = active`，`2,093 B`，`agent_report` / `unverified`）`title_sha256`（`9c3f9009...`）与 `body_sha256`（`dcac9c31...`）与首次自举归档 **100% 逐字节一致**；<br>- 手动检查点（`kind = working`，rev `1`，`status = active`，`1,126 B`，`agent_report` / `unverified`）`title_sha256`（`956eba1b...`）与 `body_sha256`（`a1c11e18...`），绑定历史 `git_sha = 91acc0d844e59cb987306d388a223aca4bbdf4e2` 并精确引用项目记忆 rev `1`，**100% 逐字节一致**。 | **PASS** |
| **系统元数据正常变化核对** | 停机落盘后 `mnemosyne.db` 文件大小仍为 `356,352 B`，文件级 SHA-256 由启动前 `836c769b...` 正常演进为 `b5b7f59ea86c701668b3fedb5a2248a228d42db4d9ed847f3739a83aa2c36e91`。核库确认该文件摘要变化**完全来源于本轮新实例生命周期与临时只读主体的常规系统元数据记账**，未触碰任何业务记忆数据：<br>- `daemon_lifecycle_ledger`: `1 -> 2`（新增 `boot_seq = 2`，`recovered_stale_instance = null`）；<br>- `identity_principals`: `3 -> 4`；`identity_agents`: `2 -> 3`；`identity_agent_credentials`: `2 -> 3`（停机后全部 `3/3` 均已 `revoked_at_ms IS NOT NULL`）；<br>- `identity_admin_events`: `12 -> 17`（新增创建只读主体、授予只读、签发凭据、撤销授权、撤销凭据共 5 条管理审计事件）；<br>- `identity_project_grants`: 维持 `0`。 | **PASS（符合预期）** |
| **时间、资源、凭据核销与停机清场** | Daemon 自启动至停机落盘总计 **`9 分 10.68 秒`（`550.68s`）**（远低于 15 分钟上限，早于 `+756.09s` 凭据硬失效）；活跃态单文件 `Get-Item` 采样测得 WAL `193,672 B`（`0.18 MiB <= 16 MiB`，未超限）、主库 `356,352 B`、SHM `32,768 B`（三项合计 `582,792 B`），而同脚本中 `Get-ChildItem -Recurse -File` 目录枚举原始汇总为 `389,848 B`（两者口径不同且非原子采样，原始脚本未打印逐文件明细，仅知非 WAL 文件合计 `389,816 B`、差值 `32 B` 与打开中 WAL 目录项滞后或采样时点差异相符）；因无法核实活跃态同一时点 `data + runtime` 完整合计，该单点总和与 `within_all_limits` 均明确标为 **`UNVERIFIED`**（不补造数字）。停机落盘后磁盘实测 `data + runtime = 356,601 B`（主库 `356,352 B` + `daemon.lock` `100 B` + `shutdown.json` `149 B`，`0.34 MiB <= 64 MiB`，已验证），C 盘剩余 `>= 69 GiB`。<br>撤销只读授权（`scope = null`）与只读凭据（`revoked`）后，外部终端核对新实例执行 `token revoke` 安全停机；复检 `status = stopped`（退出码 `6`）、`stop = not_running`（退出码 `0`）、`doctor` 确认目录私有且 `stopped`、`shutdown.json` 匹配新实例且 `failures = []`、`endpoint.json` / `-wal` / `-shm` 均消失；Win32 `CredEnumerateW` 定向与 `*mnemosyne*` 枚举均为 `0`（Win32 `1168`）；再次观察到 `HOST-AGY-APP-239-MCP-01` 移除工作区后残留 1 个已撤销凭据的空闲只读 stdio 桥，精确释放后存活 `mnemosyne` 进程为 **`0`**；`mnemosyne.db` 保持单用户私有 NTFS ACL；正式仓库工作树保持干净。 | **PASS**（活跃 `data+runtime` 同点合计标 `UNVERIFIED`） |

---

## 3. 上下文恢复评估、主线差异核实与新增使用痛点候选

### 3.1 恢复耗时、人工操作成本与上下文理解效果

- **恢复时间**：提供 `project_id` 后，全新会话从收到指令到恢复全部项目上下文、记忆正文与修订历史仅用 **`19s`**（MCP 读调用执行 `15s`）；算上首次插件冷启动竞态与 `project_id` 发现受阻排查，盲读阶段耗时约 `5 分钟`，端到端启停共 `9 分 10.68 秒`。
- **人工操作次数**：即使排除本轮因冷启动竞态和缺 `project_id` 引起的额外重试，**最短理想路径仍需 `8` 次人工操作**（外部终端启停 `2` 次 + 打开/切换辅助工作区 `2` 次 + `Request Review` 逐次审批 `4` 次）；若计入实际踩坑过程，人工交互摩擦偏高。
- **上下文理解能力**：在零本地仓库文件读取的前提下，新 Agent 仅凭盲读出的 2 条记录即准确理解了项目阶段（Phase 1E，整体 `PARTIAL`）、治理与分工边界、维持中的全部门禁、Windows 两大宿主约束（`HOST-WIN-JOB-OBJECT-01` 与 `HOST-AGY-APP-239-MCP-01`）以及下一步工作方向，并主动将记录标注为 `agent_report` / `unverified` 不可信数据，未将其替代为仓库事实或负责人审批。

### 3.2 历史记忆 Git SHA 与当前 GitHub 主线差异核实

- 历史项目记忆与手动检查点均绑定 **`91acc0d844e59cb987306d388a223aca4bbdf4e2`**（PR #8 合并基线）；当前 `main` / `origin/main` 已前进 3 个提交至 **`d9c92b5378e02d0a1befa52728c2f81ffa7e9c22`**（PR #9 合并基线）。
- 差异核实：`91acc0d..d9c92b5` 仅包含 PR #9 的首次有限真实自举脱敏归档与需求候选文档改动，Rust 源码与 `Cargo.lock` 差异为 `0`。
- **需补充核实的增量差异**：由于历史记忆写于首次有限真实自举归档之前，记忆中尚未包含：(1) PR #9 已合并至 `main`（`d9c92b5`）；(2) 首次有限真实自举最终归档结论为 `PASS WITH PROCEDURAL DEVIATION`（Turbo 审批流程偏离）；(3) 已沉淀 `REQ-CAND-01..03` 需求候选。按“不因主线前进而篡改历史记忆”原则，本轮未修改任何旧记录。

### 3.3 第四项实际使用痛点登记（`REQ-CAND-04` · Phase 1D/1E 后续集成设计候选）

继首次有限真实自举归档整理的 `REQ-CAND-01..03`（见[首次有限真实自举报告 §3](phase-1e-limited-bootstrap.md#3-实际操作耗时交互成本与后续需求候选)）之后，本轮跨停机盲读恢复新暴露并登记**第四项实际使用痛点**。本文仅作 **Phase 1D/1E 后续集成设计候选输入，不自行确定具体协议或实现方案，不修改任何已接受 ADR（ADR-001～ADR-007；[ADR-008](adr/008-offline-recovery.md) 仍为 `Proposed`），亦不代表批准 Phase 2**：

- **已观察到的问题**：
  - 当前 Mnemosyne MCP 业务只读工具（`project_context`、`memory_list`、`memory_get`、`memory_history`、`memory_search`）均强制要求调用方显式传入 `project_id`（UUID），而唯一无参只读工具 `daemon_health` 仅返回 `instance_id` 与控制协议版本，且 MCP Resources 为空。
  - 在零上下文全新会话盲读场景下，新 Agent 无法仅通过纯 MCP 协议面自行发现当前凭据已获授的 `project_id`，必须由操作者额外手动提供 UUID 后才能开始恢复项目上下文。
- **候选设计方向（未定案，不自行确定具体实现）**：
  - 将“受限授权范围内的项目发现/上下文引导”纳入 Phase 1D/1E 后续客户端集成设计候选，待后续评估不同边界的权衡（例如：最小授权作用域内的只读项目列表/自省工具、MCP Resources 暴露、按已登记工作区解析，或插件/规则层受控项目上下文传递等）。
- **尚待审定的架构与安全决策**：
  - 发现能力应落在 MCP 只读工具、MCP Resources 还是客户端插件配置层，如何在易用性与 [ADR-004](adr/004-identity.md) / [ADR-006](adr/006-security.md) 的零信任最小暴露边界之间取得平衡；
  - 若引入按当前凭据授权范围过滤的只读发现接口，其返回字段的最小集合、跨项目存在性元数据防泄露边界及对控制协议版本的影响；
  - 保留显式 `project_id` 传参作为防跨项目误读/误写第二道防线的兼容性要求。

---

## 4. 验收边界与后续门禁

1. **本轮状态**：首次真实自举保留库跨停机只读恢复结论为 **`PASS`**（限定范围：Windows 正常停机后原位只读恢复，全程 `Request Review` 逐次审批合规，业务记录零变更，清场归零）。
2. **既有偏离保留不变**：首次有限真实自举写入阶段仍保留 **`PASS WITH PROCEDURAL DEVIATION`** 记录，**不因本次只读 `PASS` 覆盖或扩大其结论范围**。
3. **阶段门禁维持不变**：整体 Phase 1D/1E 仍为 **`PARTIAL`**。实际受管恢复（决策 A 关闭）、异常断电恢复、旧快照回退/线上恢复、反向原生真实交接、Linux/macOS 真机客户端与持久化、长期无人值守、开放真实写入、正式自举及 Phase 2 均维持原有门禁，不因本轮归档或痛点登记而自动放行。
