# Phase 1E · Windows 合成持久化跨启动与隔夜只读验证报告（脱敏归档版）

> **结论：CONDITIONAL SCOPE PASS（限定范围内通过）**  
> 本报告归档 2026-12-10 至 2026-12-11 在 Windows x86_64 上针对同一受保护私有 NTFS 持久化数据库完成的三阶段合成验证：Stage 1 初始合成写入与正常停机、Stage 2 同日原位重启盲读及只读负向写验证（停机间隔 `37.02s`），以及 Stage 3 跨日隔夜正常停机后的独立只读补验（实际停机跨度 **`26.46` 小时 / `95,258.48s`**）。  
> **整体 Phase 1D/1E 仍维持 `PARTIAL`**。本结论仅证明正常停机后同一本地持久化库可被新服务实例、新短期只读凭据及全新 Antigravity 会话准确读回且零业务篡改；**不代表异常断电/崩溃恢复、正式受管恢复（决策 A 保持关闭）、Linux/macOS 真实验证、长期无人值守运行、有限自举或正式自举通过，也不开放 Phase 2**。

结构化脱敏证据见 [`docs/evidence/phase-1e-persistence-verification-windows.sanitized.json`](evidence/phase-1e-persistence-verification-windows.sanitized.json)。公开件省略原始记忆与检查点正文、标题、随机合成标记、本机绝对路径、用户名、主机名、聊天 ID、本地端口、进程号及原始实例/主体/凭据 UUID；原始受保护测试现场保留于本机，不纳入公开仓库。

---

## 1. 基线、二进制与实测范围区分

| 维度 | 固定基线 / 实测事实 |
| :--- | :--- |
| **二进制构建源码基线** | `d968b36fe167297ee3f2a6ae5e531bbbdd76008f`（三平台原生 CI [Run `48468073718`](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48468073718) `4/4 PASS`） |
| **Stage 1/2 仓库 SHA（2026-12-10）** | `1f023c182befb3906a78bb4dc6099e9c0dce4507`（相对 `d968b36` 仅文档同步，0 Rust 源码与 `Cargo.lock` 改动） |
| **Stage 3 当前 `main` SHA（2026-12-11）** | `a2b717cfd3e1e74d3246a241d29b4ac451ace4a6`（相对 `1f023c1` 仅变更 11 份文档/计划文件，0 Rust 源码与 `Cargo.lock` 改动，工作树干净） |
| **三阶段复用的实际二进制** | Windows x86_64 release `mnemosyne.exe`，`13,033,984` 字节，SHA-256 `388a32933c03483664f55c2a288582b87726bcfbc0ba9121f813688471ba41e5`（与[Antigravity 原生试用](phase-1e-native-real-trial.md)、[Codex 合成预检](phase-1e-codex-native-precheck.md)及[跨厂商交接](phase-1e-cross-vendor-handoff.md)一致） |
| **官方客户端与工具** | Antigravity App `2.39.0`（`2.39.0.0`）+ `agy` CLI `1.5.25`（用于 `agy plugin validate --strict --json` 静态校验）；0 全局客户端配置改动 |
| **运行边界与安全约束** | Windows x86_64、单本地账户、同一受保护私有 NTFS 数据与运行目录（无外部继承 DACL）、单合成项目、`127.0.0.1` 认证回环、`os-keyring`（Windows Credential Manager）、外部独立 PowerShell 托管 Daemon（避开 `HOST-WIN-JOB-OBJECT-01`）；开启 `Request Review`（关闭 Turbo）逐次人工审批；每阶段均以 `endpoint.json` 的 `started_at_unix_ms` 计时，普通凭据服务端硬失效 `< 780s`，`15` 分钟内人工监督停机；WAL `<= 16 MiB`、数据+运行 `<= 64 MiB`、磁盘剩余 `>= 1 GiB` |
| **实测数据性质** | 仅合成测试数据；Stage 2 与 Stage 3 均未新建数据库、未导入或恢复快照、未修改生产代码；Stage 3 全程零业务写入 |

---

## 2. 三阶段服务实例与跨启动演化

三阶段均绑定同一持久化目录身份（`same_data_dir_id = true`），且每次正常重启均生成互不相同的 Daemon 实例并顺序写入 `daemon_lifecycle_ledger`（均无陈旧实例恢复，`recovered_stale_instance = null`）：

| 阶段 | 日期（+08:00） | 服务实例与引导序 | 停机跨度 / 运行耗时 | 角色、插件与传输 | 阶段结论 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Stage 1（初始写入与停机）** | 2026-12-10 | `stage1_instance`（`boot_seq = 1`） | 首次启动；运行 `544.43s` 后正常停机 | 写方主体（`write`），独立插件 `mnem-pw` / 服务键 `mem-pw`，独立 stdio 桥，凭据 TTL `697s`（硬失效 `+765.66s < 780s`） | **PASS** |
| **Stage 2（同日原位重启盲读）** | 2026-12-10 | `stage2_instance`（`boot_seq = 2`，不同于 Stage 1） | 距 Stage 1 停机 **`37.02s`**；运行 `311.29s` 后正常停机（自 Stage 1 启动总跨度 `892.73s < 900s`） | 新只读主体（`read`），独立插件 `mnem-pr` / 服务键 `mem-pr`，独立 stdio 桥，凭据 TTL `724s`（硬失效 `+766.10s < 780s`）；含只读负向写核验 | **PASS** |
| **Stage 3（隔夜跨日只读补验）** | 2026-12-11 | `stage3_instance`（`boot_seq = 3`，不同于 Stage 1/2） | 距 Stage 2 停机 **`95,258.48s`（`26.46` 小时）**；约 `310s`（~5 分钟）内完成盲读、撤权与正常停机 | 新只读主体（`read`），全新隔离工作区与独立插件 `mnem-po` / 服务键 `mem-po`，全新独立 stdio 桥，凭据 TTL `684s`（硬失效 `+749.36s < 780s`）；0 业务写入 | **PASS** |

---

## 3. 盲读结果、记录一致性与数据库不变量

### 3.1 Stage 1 写入基线与 Stage 2 短时跨重启验证（2026-12-10）

- **Stage 1 写入基线**：经 `Request Review` 写入 1 条合成 `experience` 记忆（rev `1`，UTF-8 `162 B`，`title_sha256 = 47bf5415...`，`body_sha256 = 5e1ca1e2...`）与 1 条合成 `working` checkpoint（rev `1`，UTF-8 `276 B`，`title_sha256 = 71dfe8a0...`，`body_sha256 = 62ed3aa3...`，绑定提交 `1f023c182befb3906a78bb4dc6099e9c0dce4507`），来源均为 Stage 1 写方主体、`agent_report` / `unverified`；检索命中 `2` 条，`write_generation = 0`。撤权并正常停机后，保留库大小为 `335,872 B`（SHA-256 `73e082a7...`），库内精确 2 条记录、2 条修订。
- **Stage 2 跨重启盲读与负向写核验**：停机 `37.02s` 后在原目录启动 `stage2_instance`；确认旧 Stage 1 写方凭据状态为 `revoked`、`CredReadW = 1168`，且使用旧凭据调用 `daemon_health` / `project_context` 均被拒绝（`UNAUTHENTICATED: daemon credential unavailable`）。全新 Antigravity 只读会话通过 `mnem-pr` / `mem-pr` 独立桥读回全部 2 条既有记录（标题与正文 SHA-256 精确匹配，合成检索命中 `2` 条，`write_generation = 0`）；负向写测试未落库（`neg_write_db_mem_hits = 0`、`neg_write_db_idem_hits = 0`）。停机后保留库仍为 `335,872 B`（SHA-256 `f73b2b8b...`），`memories = 2`、`memory_revisions = 2`、`memory_write_receipts = 2`。

### 3.2 Stage 3 26.46h 隔夜预检、盲读与停机后对账（2026-12-11）

1. **启动前只读预检**：跨日停机 `26.41h`（至实际启动为 `26.46h`）后核对原库字节与 SHA-256 与 Stage 2 停机留档完全一致（`335,872 B`，`f73b2b8b...`），无 `-wal`/`-shm`/`-journal`/`endpoint.json`；`mode=ro&immutable=1` 校验 `PRAGMA integrity_check = ok` 且 25 张表计数与 `db_counts_after_stage2` 逐项一致；私有 NTFS DACL（`data_dir_private = true`、`runtime_dir_private = true`）与 `os_keyring_available = true` 完整保持；`status = stopped`（退出码 `6`）；旧 3 个凭据槽（admin / stage1 writer / stage2 reader）`CredReadW` 均为 `1168`，枚举为 `0`，存活 `mnemosyne` 进程 `0`。
2. **新实例与盲读验证**：外部 PowerShell 启动 `stage3_instance`（SQLite `3.54.1 wal`、`schema_version = 12`、`foreign_keys_enabled = true`、`integrity_ok = true`、`control_protocol_version = 1.3`）。新实例内旧 Stage 1/2 凭据维持 `status = revoked`。新工作区配置并通过 `agy plugin validate --strict --json`（exit `0`）的独立插件 `mnem-po` / `mem-po`。全新 Antigravity 会话在提示词不含任何原正文、标题、随机标记、数字对、预期和值或 `git_sha` 的条件下，在 `Request Review` 逐次人工审批下按序完成 `daemon_health → project_context → memory_list → memory_get × 2 → memory_search`：
   - 进程表实证 Antigravity 拉起绑定新只读凭据选择器的独立 stdio 桥进程（未复用昨日桥或凭据）。
   - 准确读回 `stage3_instance`、新只读主体与 `read` 权限（`write_generation = 0`）、全部 `2` 条活跃记录（`working` rev 1 与 `experience` rev 1）的完整正文与标题、随机合成标记、数字对及算术和校验值、检查点 `git_sha = 1f023c182befb3906a78bb4dc6099e9c0dce4507`、Stage 1 写方来源（`agent_report` / `unverified`），以及 `memory_search` 命中 `2/2`（0 本地文件读取、0 终端调用、0 写入调用）。
3. **停机后业务不变量核对**：停机后对保留库（`335,872 B`，`PRAGMA integrity_check = ok`，SHA-256 `d9232af7...`）执行 `mode=ro&immutable=1` 复核：
   - **业务表零变更**：`memories = 2`、`memory_revisions = 2`、`memory_checkpoints = 1`、`memory_checkpoint_refs = 1`、`memory_search_rows = 2`、`memory_write_receipts = 2`、`memory_audit_events = 2`、`memory_erasure_tombstones = 0`；两条修订的 `title_sha256`、`body_sha256`、写方来源与 `committed_at_ms` 均与 Stage 1/2 逐字节一致。
   - **生命周期与身份审计精确递增**：`daemon_lifecycle_ledger = 3`（顺序记录 `boot_seq = 1, 2, 3`，均无陈旧实例恢复）、`identity_projects = 1`、`identity_workspaces = 3`、`identity_agents = 3`、`identity_principals = 4`、`identity_agent_credentials = 3`（全部已撤销）、`identity_project_grants = 0`、`identity_admin_events = 19`、`clock_recovery_events = 0`、`offline_recovery_candidate = 0`、`offline_recovery_outcomes = 0`。

---

## 4. 凭据生命周期、资源预算与停机清场证据

| 核验项 | Stage 1 | Stage 2 | Stage 3（26.46h 隔夜） |
| :--- | :--- | :--- | :--- |
| **普通凭据后端与硬失效** | `os_keyring`，`+765.66s < 780s`，用后撤销 | `os_keyring`，`+766.10s < 780s`，用后撤销 | `os_keyring`，`+749.36s < 780s`，用后撤销（`remove-grant` → `scope = null`，`revoke-credential` → `revoked`） |
| **活跃 WAL / 总目录采样** | WAL `32 B`；总计 `37,441 B` | WAL `32 B`；总计 `369,368 B` | WAL `32 B`（`<= 16 MiB`）；总计 `369,368 B`（`0.35 MiB <= 64 MiB`）；剩余磁盘 `>= 69 GiB` |
| **原实例停机与回执** | `status = stopped`，正常停机 | `status = stopped`，`shutdown.json` `failures = []` | 核验 `stage3_instance` 后外部 `token revoke` 返回 `revoked`；`status = stopped`（退出码 `6`）、`stop = not_running`（退出码 `0`）、`shutdown.json` 匹配原实例且 `failures = []`；`endpoint.json` / `-wal` / `-shm` 均消失 |
| **Windows 凭据核销（`CredReadW`）** | `admin = 1168`，`writer = 1168` | `admin / writer / reader = 1168`（3/3） | `admin / stage1_writer / stage2_reader / stage3_overnight_reader = 1168`（4/4）；`CredEnumerateW` 定向与 `*mnemosyne*` 均返回 `0` |
| **残留进程与客户端行为** | `0` 残留 `mnemosyne` 进程 | `0` 残留 `mnemosyne` 进程 | 再次观察到 `HOST-AGY-APP-239-MCP-01` 行为（移除工作区后 `language_server.exe` 持有 1 个空闲 Stage 3 stdio 桥），精确释放后存活 `mnemosyne` 进程为 **`0`** |

---

## 5. 验收边界与非声明项

1. **整体阶段状态不变**：Phase 1D/1E 整体仍为 **`PARTIAL`**。
2. **本轮 PASS 仅覆盖**：Windows x86_64 单本地账户私有 NTFS 目录下，Antigravity App `2.39.0` 经独立外部 PowerShell 托管的单一 Daemon，在**正常停机**后（短时 `37.02s` 与隔夜 `26.46h`）以新实例、新短期只读凭据与全新盲读会话准确读取既有合成持久化记录。
3. **本轮明确不代表**：
   - 异常断电、系统崩溃、I/O 故障或强制杀进程后的恢复能力；
   - 正式受管恢复、既有旧快照防回退或线上恢复（E1 决策 A 保持关闭）；
   - Linux / macOS 真机持久化或跨平台官方客户端实测；
   - 长期无人值守运行、Daemon 长期常驻托管治理或正式用户打包；
   - 有限自举或正式自举批准（有限自举仍待负责人单独审批），以及 Phase 2 准入。
