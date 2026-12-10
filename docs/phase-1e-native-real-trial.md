# Phase 1E Windows Antigravity 官方 App 原生合成预检与受控真实记忆试用报告（脱敏归档版）

> **结论：CONDITIONAL SCOPE PASS（限定范围内通过）**  
> 本报告记录 2026-12-10 在固定主线 `main` @ `d968b36fe167297ee3f2a6ae5e531bbbdd76008f` 上完成的两轮 Antigravity 官方 App（`2.39.0.0`）受控合成数据预检（Round 1 `PARTIAL` / Round 2 `PASS`），以及经负责人单独批准执行的**首次 Windows Antigravity 官方 App 受控原生真实记忆试用**（`CONDITIONAL SCOPE PASS`）。  
> 本结果仅覆盖单项目、单条非敏感真实经验记忆、单条交接 checkpoint、人工全程监督、逐次人工审批、独立外部终端托管 Daemon 的短时受控路径；**不构成正式自举、长期无人值守运行、正式/旧快照/线上恢复、跨厂商（Codex）原生真实记忆联调、跨平台（Linux/macOS）真实试用或 Phase 2 准入**。Phase 1D/1E 原有 `PARTIAL` 项与剩余风险继续保留。

结构化脱敏证据见 [`docs/evidence/phase-1e-native-real-trial-windows.sanitized.json`](evidence/phase-1e-native-real-trial-windows.sanitized.json)。原始未脱敏现场目录保留于本机受保护路径，不纳入公开仓库。

---

## 1. 固定基线与统一约束

| 项目 | 固定值 / 证据 |
| :--- | :--- |
| 仓库与主线基线 | `zhazhongshizi/Mnemosyne` · `main` @ `d968b36fe167297ee3f2a6ae5e531bbbdd76008f` |
| 对应主线 CI | [Run `48468073718`](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48468073718)（`4/4 PASS`） |
| 实测二进制 `mnemosyne.exe` SHA-256 | `388a32933c03483664f55c2a288582b87726bcfbc0ba9121f813688471ba41e5`（`13,033,984` 字节；区别于前一日 `0927352` 无模型试用二进制 `a0452d73...`） |
| Rust 生产代码 / 全局配置变更 | `0`（不修改 Rust 生产代码，不开发新助手，不修改全局 MCP 配置） |
| 实测官方客户端 | Antigravity App **`2.39.0.0`** + Antigravity CLI（`agy`）`1.5.25`（用于 `agy plugin validate --strict --json` 静态校验） |
| 运行环境与边界 | Windows x86_64、单本地账户、全新受保护私有 NTFS 目录（无继承 DACL）、单项目、仅 `127.0.0.1` 回环、`os-keyring`（Windows Credential Manager） |
| Daemon 托管方式 | 独立外部 Windows PowerShell 7.6.10 终端启动/巡检/停机（避开 `HOST-WIN-JOB-OBJECT-01`），停机前均核验原实例 `instance_id` |
| 时间与资源边界 | 统一以 `endpoint.json` 的 `started_at_unix_ms` 计时：12 分钟停写 / `<780s` 普通凭据服务端硬失效 / 15 分钟硬停机；单项目、最多 1 条记忆 + 1 条 checkpoint；WAL `<=16 MiB`、数据+运行目录 `<=64 MiB`、剩余磁盘 `>=1 GiB` |
| 写入审批边界 | 关闭 Turbo，使用 `Request Review` 逐次人工审批；每次实际写入与 checkpoint 均在展开的 `Tool arguments` 面板看清参数后由操作者手动批准，并结合服务端只读回读核对约束写次数（不宣称 `r6` 助手写计数对原生 App 生效） |

---

## 2. 独立外部 PowerShell 托管 Daemon 实测结果

三轮实测（合成预检 Round 1、Round 2 与原生真实试用）均由负责人在 Antigravity 外部独立 Windows PowerShell 终端使用同一 `mnemosyne.exe` 执行 `start` / `status` / `token revoke`，未采用绕过宿主 Job Object 隔离的方式：

| 轮次 | 原 Daemon `instance_id` | 回环地址 | 存活与稳定性 | 停机核验 |
| :--- | :--- | :--- | :--- | :--- |
| 合成预检 Round 1 | `f1b224f6-a928-4ff8-9ab1-6547bf9c353a` | `127.0.0.1:52344` | 全程稳定存活，未被 `run_command` 回收 | 核验原实例后 `token revoke` 停机，无残留 WAL/SHM/endpoint |
| 合成预检 Round 2 | `2b3ba2b6-d6cc-40d1-bf10-f935fd691c9f` | `127.0.0.1:50341` | 全程稳定存活，供 Writer/Reader 双独立桥访问 | 核验原实例后 `token revoke` 停机，无残留 WAL/SHM/endpoint |
| 原生真实记忆试用 | `26c15b15-4d10-4d3e-909a-3adfb1e940d3` | `127.0.0.1:56046` | 全程稳定存活，耗时约 7 分钟完成闭环 | 核验原实例后 `token revoke` 停机，无残留 WAL/SHM/endpoint |

---

## 3. 合成预检 Round 1：失败根因与安全收尾（PARTIAL）

- **隔离目录（脱敏）**：`<USER_HOME>\Mnemosyne-Agy-Synth-Precheck-20261210`（原位保留）
- **配置方式**：`ws-writer` 与 `ws-reader` 共用相同插件名与服务键（`.agents/plugins/mnem/`、`mem` → Antigravity 服务名 `mnem_mem`）；初始工作区 `.gitignore` 误包含 `.agents/`。
- **过程与现象**：
  1. **初次发现阻塞与审批门禁校准**：清空 `.gitignore` 中的 `.agents/` 并刷新后，工作区成功发现 `mnem_mem`。中途确认不得启用 Turbo 自动放行，切换为 `Request Review` 逐次审批模式。
  2. **第一段 Writer（PASS）**：在 `ws-writer` 中逐次看清 `Tool arguments` 并手动批准，写入 1 条合成记忆（`0bee00d7-d9c1-48b3-a00d-e582d86d4218`，rev 1）与 1 条合成 checkpoint（`acb7211b-d21a-4cf8-aef8-521ac406109a`，rev 1），服务端只读回读精确一致；随后撤销 `writer` 授权与凭据（`d61d7cf4-...` → `revoked`）。
  3. **第二段 Reader（FAIL）**：在 `ws-reader` 新建会话调用 `mnem_mem` 的 `daemon_health` / `project_context` / `memory_search` 时均返回 `UNAUTHENTICATED: daemon credential unavailable`，未能完成跨会话只读恢复。
- **实证根因**：
  1. **同名插件 stdio 桥复用（主因）**：核查本机进程命令行发现，Antigravity App 的 `language_server.exe` 在同窗口切换至 `ws-reader` 时，**复用了 `ws-writer` 已启动的同名 `mnem_mem` stdio 桥进程**（仍绑定已撤销的 `writer` 凭据 `d61d7cf4-...`），未为 `ws-reader` 启动绑定 `reader` 凭据的新桥进程。
  2. **凭据硬失效叠加（次因）**：因前期排查消耗约 5 分钟，第二段执行时刻（`+805s`）已超过 `reader` 凭据在 `+764.2s`（`<780s`）的服务端硬失效时间，服务端确认该凭据状态为 `expired`。
- **安全收尾**：在 15 分钟硬停机线立即终止本轮，撤销 `reader` 授权与凭据，外部终端核验原实例 `f1b224f6-...` 后执行 `token revoke` 停机；5/5 Windows 凭据槽位（含初次重签前已撤销的 2 个选择器）`CredReadW` 均为 `1168`（`ERROR_NOT_FOUND`），`status = stopped`，无残留 WAL/SHM/endpoint。另观察到移除工作区后 `language_server.exe` 仍持有 1 个空闲无状态 stdio 桥子进程，随后在 Round 2 前精确清理确认 0 残留。

---

## 4. 合成预检 Round 2：插件名隔离验证（PASS）

- **隔离目录（脱敏）**：`<USER_HOME>\Mnemosyne-Agy-Synth-Precheck-20261210-2`（原位保留）
- **最小调整（零 Rust 源码改动）**：
  - 两个工作区分别采用不同的严格 kebab-case 插件名与 MCP server 键：`ws-writer-2` 使用 `mnem-w` / `mem-w`（服务名 `mnem-w_mem-w`），`ws-reader-2` 使用 `mnem-r` / `mem-r`（服务名 `mnem-r_mem-r`），均通过 `agy plugin validate --strict --json`（注：带下划线的名称在 strict 模式下会触发 kebab-case 警告）。
  - 工作区不设置忽略 `.agents/` 的 `.gitignore`，预先关闭 Turbo 保持 `Request Review`。
- **验收结果（总耗时约 8.5 分钟，全项 PASS）**：
  - **异步初始化确认**：首次打开 `ws-writer-2` 立即发起的首条对话早于插件异步启动完成，数秒后确认 `language_server.exe` 拉起 `mnem-w` stdio 桥进程，新建对话即正常调用 `mnem-w_mem-w`。
  - **第一段 Writer**：`Request Review` 逐次审批写入 1 条合成记忆（`e3a8c24e-...`，rev 1）与 1 条 checkpoint（`0e6392d6-...`，rev 1），服务端只读回读核验 2 条记录精确匹配，随即撤销 `writer` 授权与凭据（`5ffc21be-...` → `revoked`）。
  - **第二段 Reader（独立新桥实证）**：进程表确认 `language_server.exe` 为 `ws-reader-2` 拉起了**全新且独立的 stdio 桥进程**（绑定有效 `reader` 凭据 `fc8b7894-...`，与旧 `writer` 桥进程完全分离）。在未向新会话粘贴任何答案的条件下，仅凭 `mnem-r_mem-r` 读回同一原 Daemon `instance_id`（`2b3ba2b6-...`）、独立 `read` 身份、合成 `git_sha`、合成 marker、算式及正确和值（`655`）与 `writer` 来源信息。
  - **预算与清场**：WAL `1.20 MiB`、数据+运行目录 `1.24 MiB`、磁盘剩余 `75.24 GiB`；撤销 `reader`、外部终端核验原实例执行 `token revoke` 停机并释放两个空闲桥进程后，`3/3 CredReadW = 1168`，`0` 残留 `mnemosyne` 进程，`endpoint/wal/shm` 全部清除。

---

## 5. Antigravity App `2.39.0.0` 实测客户端行为记录（`HOST-AGY-APP-239-MCP-01`）

以下为本机 Windows x86_64 + Antigravity App `2.39.0.0` 的实测观察，仅作对应版本兼容性与操作边界依据：

1. **项目级插件发现与命名**：工作区 `.agents/plugins/<plugin>/` 无需改动全局配置即可加载；插件名须使用严格 kebab-case 以通过 `agy plugin validate --strict`，且工作区 `.gitignore` 不得忽略 `.agents/`。
2. **异步初始化窗口**：新打开工作区目录后，`language_server.exe` 异步拉起项目级 stdio MCP 进程；若打开后立即发对话，首条会话可能早于插件工具注入完成，需等待约 3–5 秒或新建会话。
3. **同窗口同名 stdio 桥复用**：在同一 Antigravity App 实例内跨工作区切换时，若两工作区声明相同的插件名与 MCP server 键，客户端会复用已存活的旧 stdio 桥进程（导致旧凭据/已撤销凭据被误复用）；采用不同的 kebab-case 插件名与 server 键可触发独立的 stdio 桥进程。
4. **移除工作区后的桥进程残留**：在 App 左侧移除测试工作区后，`language_server.exe` 不会自动终止已拉起的无状态 stdio 桥子进程；受控停机收尾需额外核验并清理这些无 DB 锁的空闲桥进程。
5. **逐次人工审批**：关闭 Turbo 并启用 `Request Review` 后，每次 MCP 写入/checkpoint 均需人工批准，完整 JSON 参数可在展开的 `Tool arguments` 区域核对。

---

## 6. 首次 Windows Antigravity 原生受控真实记忆试用（CONDITIONAL SCOPE PASS）

- **隔离目录（脱敏）**：`<USER_HOME>\Mnemosyne-Agy-Real-Trial-20261210`（原始受保护现场原位保留）
- **插件与身份隔离**：`ws-real-writer`（`mnem-rw` / `mem-rw` → `mnem-rw_mem-rw`）与 `ws-real-reader`（`mnem-rr` / `mem-rr` → `mnem-rr_mem-rr`），均通过 `agy plugin validate --strict --json`。
- **总耗时**：约 **7 分钟**（`2026-12-10T04:53:25.836Z` 外部启动 → `05:00:35Z` 停机清场完毕），全部位于 12 分钟停写线（`05:05:25Z`）、`<780s` 凭据失效线（`05:06:05Z`，`writer +759.63s` / `reader +759.82s`）与 15 分钟硬截止（`05:08:25Z`）之内。

### 6.1 分阶段脱敏核验结果

| 阶段 | 状态 | 脱敏证据 |
| :--- | :--- | :--- |
| **外部启动与配置** | PASS | 原实例 `26c15b15-4d10-4d3e-909a-3adfb1e940d3`（`127.0.0.1:56046`），SQLite `3.54.1 wal`，`os_keyring`，`data_dir_private=true`，`runtime_dir_private=true`；单项目 `925e862f-6052-4b42-b26e-eda0bbc793b5`；独立 `writer`（`write`）与 `reader`（`read`）凭据均 `<780s` |
| **第一段 Writer（原生 App，37s）** | PASS | 经 `Request Review` 逐次核对 `Tool arguments` 后手动批准，调用 `mnem-rw_mem-rw` 完成 `project_context` → `memory_write`（`3d728e98-db64-4714-a9db-5a6da722aa6a`，`kind=experience`，rev 1，`444` B UTF-8，`title_sha256=37262056...`，`body_sha256=ab00ce92...`，标题与正文脱敏不入公开库）→ `session_checkpoint`（`b767dd93-8ac7-491d-95cd-43002198da54`，rev 1，绑定真实 `main` Git SHA `d968b36fe167297ee3f2a6ae5e531bbbdd76008f`） |
| **服务端回读与 Writer 撤权** | PASS | 服务端只读回读确认库内精确 2 条记录，`title_sha256_match=true`、`body_sha256_match=true`、`checkpoint_git_sha_match=true`，来源署名 `writer` 主体 `3991106e-...`（`agent_report` / `unverified`）；随即完成 `remove-grant`（`scope=null`）与 `revoke-credential`（`335df847-...` → `revoked`） |
| **第二段 Reader 盲读恢复（原生 App，43s）** | PASS | OS 进程表确认 `language_server.exe` 拉起全新独立只读 stdio 桥（绑定有效 `reader` 凭据 `99f4e1ac-...`，与旧 `writer` 桥隔离）；未提供任何正文、标题或上段对话，仅调用 `mnem-rr_mem-rr` 完成 `daemon_health`（同实例 `26c15b15-...`）→ `project_context`（独立 `read` 主体 `8eeb0afe-...`）→ `memory_get`（checkpoint 与引用记忆）→ `memory_search`（中文关键词 FTS5 精确命中 `1/1`，查询词脱敏），准确恢复全部关键技术约束与 `writer` 来源/`unverified` 状态，0 写入、0 本地文件读取、0 终端调用 |
| **资源预算** | PASS | 峰值 WAL `1,268,992 B`（`1.21 MiB < 16 MiB`），数据+运行目录 `1,306,403 B`（`1.25 MiB < 64 MiB`），磁盘剩余 `75.24 GiB`（`>= 1 GiB`） |
| **安全停机与凭据核销** | PASS | 撤销 `reader` 授权与凭据；外部终端核验原实例 `26c15b15-...` 后执行 `token revoke` 停机并释放两个空闲无状态 stdio 桥；`post_status=stopped`（退出码 `6`）、`post_stop=not_running`、`endpoint/wal/shm=gone`；定点 `CredReadW`：`admin=1168`、`writer=1168`、`reader=1168`（3/3 `ERROR_NOT_FOUND`）；`running_mnemosyne_procs=0`；正式仓库工作树干净 |

---

## 7. 已验证能力与正式自举之间的剩余缺口（非声明边界）

本轮通过的是**限定范围的单项目受控原生真实记忆试用**，不关闭 Phase 1D/1E 原有 `PARTIAL` 项，亦**不开放正式自举、长期无人值守运行、正式/旧快照/线上恢复或 Phase 2**。距离正式自举仍存在以下明确缺口：

1. **客户端与常驻运维面**
   - **Daemon 长期常驻托管**：受 `HOST-WIN-JOB-OBJECT-01` 约束，当前依赖人工外部终端启停；尚无经审定的长期常驻托管与生命周期治理方案。
   - **Antigravity 插件桥治理（`HOST-AGY-APP-239-MCP-01`）**：移除工作区后 `language_server.exe` 不自动清理 stdio 桥进程、同窗口多身份依赖拆分插件名/服务名、新工作区需等待异步初始化；尚无正式用户侧打包与运维手册。
   - **双厂商与跨平台缺口**：本次仅覆盖 Windows Antigravity App `2.39.0.0`，未涵盖 Codex App/CLI 原生真实记忆联调与跨厂商真实交接、App Stop、同会话重连、厂商真实丢回执，以及 Linux/macOS 真机官方客户端。
2. **核心安全与数据治理面（保留 Phase 1E 原有 `PARTIAL`）**
   - **E1 恢复安全**：实际受管恢复按负责人决策 A 保持关闭；旧快照防回退与线上恢复仍 NO-GO。
   - **E2.1 路径绑定（M1b）**：当前依赖受治理私有 NTFS 根目录与人工监督，尚未实现完整祖先链及 SQLite 主库/WAL/SHM/锁的句柄绑定。
   - **E2.2 凭据与提供者边界**：真实 Windows 凭据提供者部分故障注入、macOS Keychain、Linux Secret Service 实际后端仍未验证。
   - **E3.1–E3.4 长期运行边界**：物理断电恢复、共享 FTS5 BM25 跨项目统计/时序隔离、真实模型提示词注入边界、全库/主体/磁盘/WAL 长期配额与人工维护归档流程（Phase 2）尚未闭合。
