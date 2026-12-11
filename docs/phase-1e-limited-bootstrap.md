# Phase 1E · Windows 首次有限真实自举报告与 Phase 2 需求候选（脱敏归档版）

> **结论：`PASS WITH PROCEDURAL DEVIATION`（数据、边界与清场通过，存在明确审批流程偏离）**  
> 本报告归档 2026-12-11 在 `main` @ `91acc0d844e59cb987306d388a223aca4bbdf4e2` 上经项目负责人批准开展的**首次 Windows 人工监督有限真实自举**：新建独立受保护私有 NTFS 持久化真实库，写入 1 条经负责人预先确认的非敏感 Mnemosyne 项目基线记忆（`< 4 KiB`）与 1 个绑定当前主线的手动检查点，并完成服务端独立只读回读、撤权、凭据核销、安全停机与残留空闲桥清场。  
> **如实记录的流程偏离**：本轮原定约束要求 Antigravity 写入阶段关闭 Turbo 并使用 `Request Review` 逐次人工审批；实际操作中因多窗口切换繁琐，操作者忘记关闭 **Turbo**，写入会话在 Turbo 自动放行模式下执行。**本报告不将此次运行描述为完全符合原逐次人工审批要求**。  
> **整体阶段与未执行边界**：Phase 1D/1E 整体仍维持 **`PARTIAL`**。**从本次保留的真实自举库进行跨停机后新会话只读恢复标为 `NOT RUN`**（留待下次实际开发任务时单独授权执行）。本文整理的 Phase 2 需求候选仅作后续立项与设计输入，**不构成 Phase 2 批准，亦不修改任何已接受 ADR**。

结构化脱敏证据见 [`docs/evidence/phase-1e-limited-bootstrap-windows.sanitized.json`](evidence/phase-1e-limited-bootstrap-windows.sanitized.json)。本机受保护的真实持久化记忆库原位保留，不纳入公开仓库；公开件省略真实记忆与检查点正文、标题、检索原词、本机绝对路径、用户名、主机名、聊天 ID、本地端口、进程号及原始实例/项目/工作区/主体/凭据/记录 UUID。

---

## 1. 基线与执行边界

| 维度 | 固定基线 / 实测事实 |
| :--- | :--- |
| **仓库基线** | `zhazhongshizi/Mnemosyne` · `main` @ `91acc0d844e59cb987306d388a223aca4bbdf4e2`（PR #8 已合并，CI [Run `48748813978`](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48748813978) `4/4 PASS`，工作树干净） |
| **二进制与源码一致性** | 复用 `d968b36` 构建的 Windows x86_64 release `mnemosyne.exe`（`13,033,984 B`，SHA-256 `388a32933c03483664f55c2a288582b87726bcfbc0ba9121f813688471ba41e5`）；`d968b36..91acc0d` 之间 `crates/`、`apps/`、`Cargo.toml`、`Cargo.lock` 差异为 `0` |
| **官方客户端与工具** | Antigravity App `2.39.0` + `agy` CLI `1.5.25`（静态校验 `agy plugin validate --strict --json`）；0 全局配置改动 |
| **存储与安全隔离** | 全新独立受保护私有 NTFS 持久化真实目录（不复用任何合成或历史试用库），单本地账户无外部继承 DACL；单 Mnemosyne 项目并登记正式仓库工作区；仅 `127.0.0.1` 认证回环；`os-keyring`（Windows Credential Manager）；独立外部 PowerShell 手动启停 Daemon；临时写方插件 `mnem-bsw` / `mem-bsw` 置于独立隔离辅助工作区以保持正式仓库工作树干净 |
| **时间与资源门限** | 自 `endpoint.json` 的 `started_at_unix_ms` 统一计时：12 分钟停写、普通凭据 `< 13` 分钟（`< 780s`）服务端硬失效、15 分钟内停机；最多 1 条 `< 4 KiB` 项目记忆 + 1 个手动 checkpoint；WAL `<= 16 MiB`、数据+运行 `<= 64 MiB`、剩余磁盘 `>= 1 GiB` |

---

## 2. 实际执行结果、数据完整性与清场证据

| 核验项 | 实测结果 | 判定 |
| :--- | :--- | :--- |
| **建库与初始化** | 新建私有 NTFS 根目录、`data` 与 `runtime` 并设置单用户受保护 DACL；`doctor` 确认 `data_dir_private = true`、`runtime_dir_private = true`、`os_keyring_available = true`；外部 PowerShell 启动新实例（`boot_seq = 1`、`SQLite 3.54.1 wal`、`schema_version = 12`、`control_protocol_version = 1.3`、`recovered_stale_instance = null`）。代理侧在 `1.05s` 内完成建项、正式仓库工作区登记、写方短期凭据签发（`TTL = 715s`，硬失效 `+749.12s < 780s`）及 `mnem-bsw` / `mem-bsw` 插件校验（exit `0`）。 | **PASS** |
| **正文预审与实际写入** | 待写入的项目记忆（`2,093 B < 4 KiB`，不含凭据/路径/私密数据，可由 Git 与仓库文档重建）与手动检查点字段在启动 Daemon 前经负责人明确审阅批准。Antigravity 写入会话在启动后 `+234.78s` 提交 `memory_write`、`+251.48s` 提交 `session_checkpoint`（间隔 `16.70s`）；进程表确认拉起独立写方 stdio 桥。 | **PASS（数据）** |
| **审批模式流程偏离** | **实测未满足原定 `Request Review` 逐次人工审批约束**：操作者在切换多窗口过程中忘记关闭 **Turbo**，4 次 MCP 工具调用在 Turbo 自动放行下完成。独立服务端回读与停机后核库证实未发生越界写入，但**流程偏离须如实登记，不得按完全符合原审批要求记账**。 | **DEVIATION** |
| **独立只读回读与库一致性** | 撤销写方授权与凭据后，使用独立临时只读核验主体通过官方 MCP 桥回读并随即撤权核销；停机后另以 `mode=ro&immutable=1` 校验保留库（`356,352 B`，SHA-256 `836c769b...`，`PRAGMA integrity_check = ok`）：<br>- 精确 `2` 条活跃记录（`memories = 2`、`memory_revisions = 2`、`memory_checkpoints = 1`、`memory_checkpoint_refs = 1`、`memory_write_receipts = 2`、`memory_audit_events = 2`、`offline_recovery_* = 0`、`write_generation = 0`）；<br>- 项目记忆（`kind = project`，rev `1`，`2,093 B`）的 `title_sha256`（`9c3f9009...`）与 `body_sha256`（`dcac9c31...`）与批准原文 **100% 逐字节匹配**；<br>- 手动检查点（`kind = working`，rev `1`，`1,126 B`，`title_sha256 = 956eba1b...`，`body_sha256 = a1c11e18...`）绑定 `git_sha = 91acc0d844e59cb987306d388a223aca4bbdf4e2` 并精确引用项目记忆 rev `1`；<br>- 来源均为 `agent_report` / `unverified`；中文 FTS5 检索分别命中 `2/2` 与 `1/1`。 | **PASS** |
| **资源消耗与时限** | Daemon 自启动至停机落盘总计 **`~5.9` 分钟（`~356s`）**，远低于 12m/13m/15m 预算；写后活跃采样 WAL `32 B`（`<= 16 MiB`）、`data + runtime = 37,443 B`（`0.04 MiB <= 64 MiB`），停机落盘后保留库 `356,352 B`（`0.34 MiB`），剩余磁盘 `>= 69 GiB`（`>= 1 GiB`）。 | **PASS** |
| **撤权、核销与安全停机** | `identity_project_grants = 0`，库内 2 个普通 Agent 凭据（写方 + 临时只读核验方）均已 `revoked_at_ms != NULL`；外部终端核对原实例后执行 `token revoke` 返回 `revoked`；停机后 `status = stopped`（退出码 `6`）、`stop = not_running`（退出码 `0`）、`shutdown.json` 匹配原实例且 `failures = []`、`endpoint.json` / `-wal` / `-shm` 均消失；`3/3` Windows Credential Manager 槽位（admin / writer / temp_verifier）`CredReadW = 1168` 且定向与 `*mnemosyne*` 枚举均为 `0`；再次观察到 `HOST-AGY-APP-239-MCP-01` 移除工作区后空闲写方桥残留，精确释放后存活 `mnemosyne` 进程为 **`0`**；正式仓库工作树保持干净。 | **PASS** |
| **真实库跨停机只读恢复** | **本轮未执行（`NOT RUN`）**。已保留受保护真实持久化库原位不动，留待下次实际开发任务时由负责人单独授权验证新会话跨停机只读恢复。 | **NOT RUN** |

---

## 3. 实际操作耗时、交互成本与后续需求候选

本轮实际运行中，代理侧自动化配置仅耗时 **`1.05s`**，而端到端流程（预检确认约 `3m 53s` + 启动与写入约 `4m 12s` + 回读撤权停机约 `1m 44s`）的主要成本集中在**人工跨 3 个独立窗口往返**（主会话 ↔ 外部 PowerShell 执行 2 轮启停 ↔ 临时隔离工作区新建/移除），并直接诱发了操作者因繁琐而漏切 `Request Review` 的模式漂移。

以下将本次实测暴露的三类核心痛点整理为后续需求候选，**严格区分“已观察到的问题”“候选解决方案”与“尚待审定的架构决策”**；各项候选均未获批进入实施，**不修改已接受的 ADR-001～ADR-007（[ADR-008](adr/008-offline-recovery.md) 仍为 `Proposed` 提案，并非已接受决策），亦不代表批准进入 Phase 2**：

### 候选方向 1：服务端写入授权与硬性预算护栏

- **已观察到的问题**：
  - 高频逐次人工审批在真实使用中容易产生审批疲劳，并已在本轮实测中导致操作者漏切 `Request Review`（沿用 Turbo 自动放行）。
  - 当前单靠客户端 UI 审批模式承担单次写入节流与防越界职责，一旦客户端处于自动放行模式，服务端仅存在项目级 8192 条修订软门槛与单次 4 KiB 载荷上限，缺乏按会话/短期令牌粒度的硬性写入预算护栏。
- **候选解决方案（未定案）**：
  - **读写分级**：保持只读操作低摩擦直通，将护栏集中于写路径（`memory_write` / `memory_update` / `session_checkpoint` / 状态变更）。
  - **服务端可配置写配额令牌**：签发短期写凭据时支持绑定可选的硬性上限（如最大写次数、单会话最大写入字节、允许的 `MemoryKind` 集合、单次写后自动降级或失效）。
  - **服务端内容与防误写校验**：在服务端前置非敏感规则提示/拒绝（如疑似密钥/令牌模式拦截）与清晰的修订回退/归档审计视图，作为客户端确认的纵深防御而非替代官方审批。
- **尚待审定的架构决策**：
  - 写配额边界应绑定在 `credential`、`session` 还是 `project_grant` 层，以及是否需要修订 [ADR-004](adr/004-identity.md) / [ADR-006](adr/006-security.md) 与控制协议版本。
  - 在不替代官方客户端审批边界（[ADR-005](adr/005-adapters.md)）的前提下，服务端硬护栏与客户端审批模式的职责切分及错误语义。
  - 疑似敏感内容拦截的误报边界与人工覆写/审计策略。

### 候选方向 2：正式项目工作区低摩擦接入及 stdio 桥生命周期

- **已观察到的问题**：
  - 受 `HOST-AGY-APP-239-MCP-01` 影响，为避免在正式仓库留下未跟踪 `.agents/` 插件文件及规避同窗口同名桥进程复用，每次自举或角色切换均需额外新建/打开独立辅助工作区并手配不同 kebab-case 插件/服务键。
  - 每次测试/会话移除工作区后，Antigravity `language_server.exe` 仍持续持有已撤销凭据对应的空闲 `mnemosyne mcp` stdio 桥子进程，必须人工核查并手动终止（本轮与此前持久化补验均复现）。
- **候选解决方案（未定案）**：
  - **正式工作区无污染挂载方案**：研究经官方支持的本地排除（如用户级或 `.git/info/exclude` 配合显式打包模板）或标准化单插件多项目路由配置，使日常使用无需反复新建临时工作区。
  - **stdio 薄桥自清理与空闲退出机制**：在 `mnemosyne mcp` 薄桥层增加标准输入 EOF 检测强化、上游 Daemon 停机/凭据永久撤销后的确定性退出，以及可配置的空闲超时收敛，减少僵尸/孤儿桥滞留。
  - **清晰的角色/会话切换约定**：明确读/写凭据轮换在单插件入口下的客户端兼容边界，并形成官方客户端运维手册。
- **尚待审定的架构决策**：
  - 薄桥在凭据被撤销或空闲超时后主动退出，对各官方客户端（Antigravity / Codex App 与 CLI）自动重连或错误提示的实际行为影响，须按客户端版本实测验证。
  - 是否允许单插件承载可切换/自动续期凭据，以及该机制与“禁止静默提权、读写分离、最小授权”（[ADR-006](adr/006-security.md)）之间的权衡。
  - 正式用户侧插件分发与仓库内隔离配置的标准形态（不触碰全局客户端配置的边界如何定义）。

### 候选方向 3：安全的服务按需启动与托管机制

- **已观察到的问题**：
  - 受 Windows 宿主约束 `HOST-WIN-JOB-OBJECT-01` 影响，每次真实使用都必须由用户手动打开独立外部 PowerShell 窗口执行建库/启动、巡检与 `token revoke` 停机，日常使用摩擦过高，难以支撑连续多会话开发。
- **候选解决方案（未定案）**：
  - **OS 原生受控用户级托管**：评估各 Tier 1 平台原生用户级服务/计划机制（Windows 用户级受控启动器或显式注册任务、Linux `systemd --user`、macOS `launchd` LaunchAgent），遵循最小权限、单用户隔离与显式启停。
  - **受控按需自启与空闲优雅停机**：评估由独立官方入口或客户端薄桥在受授权条件下触发单实例 Daemon 按需启动，并在无活跃连接超过窗口后自动执行受控停机与凭据轮换/清理。
  - **明确运维状态观测**：提供轻量化单条状态/停机核验命令（汇总实例、资源预算、活跃连接与凭据槽位状态），降低人工核对成本。
- **尚待审定的架构决策**：
  - 若引入按需自启或用户级后台托管，如何严格满足“不绕过宿主沙箱/Job Object 隔离、不静默安装系统服务、不扩大默认监听面”的既有安全红线（`AGENTS.md` §1、§2.7 与 [ADR-002](adr/002-transport.md)、[ADR-006](adr/006-security.md)）。
  - 后台常驻/按需托管下的管理员与普通凭据生命周期策略（替代当前短时试验 `< 780s` 硬失效），以及跨重启/异常退出的状态对账边界（与 E1 决策 A 的衔接）。
  - Windows / Linux / macOS 三平台托管方案的最小共同基线与平台专有 PAL 边界（[ADR-001](adr/001-platform.md)）。

---

## 4. 验收边界与后续门禁

1. **本轮状态**：首次 Windows 有限真实自举归档结论为 **`PASS WITH PROCEDURAL DEVIATION`**，如实保留 Turbo 流程偏离，**不按完全符合原逐次人工审批要求记账**。
2. **保留库与未测项**：本次新建的私有持久化真实库已原位保留供未来复用；**从该真实库执行跨停机后新会话只读恢复为 `NOT RUN`**，须在下次实际开发任务中单独授权执行。
3. **阶段门禁维持不变**：整体 Phase 1D/1E 仍为 **`PARTIAL`**。实际受管恢复（决策 A）、异常断电恢复、旧快照回退/线上恢复、反向原生真实交接、Linux/macOS 真机客户端、长期无人值守、正式自举及 Phase 2 均维持原有门禁，不因本轮归档或需求整理而自动开放。
