# Phase 1E Windows 单项目受控真实试用报告（脱敏归档版）

> **结论：CONDITIONAL SCOPE PASS（限定范围内通过）**  
> 本次试用仅验证 **无模型（model-free）MCP 协议层单项目受控真实数据路径**，不构成厂商客户端（Antigravity / Codex 等）原生真实数据接入验收，亦不等同于正式真实自举、正式恢复开启、长期无人值守运行或 Phase 2 准入。Phase 1D/1E 原有 `PARTIAL` 项与剩余风险继续保留。

结构化脱敏证据见 [`docs/evidence/phase-1e-controlled-real-trial-evidence.sanitized.json`](evidence/phase-1e-controlled-real-trial-evidence.sanitized.json)（与本地归档件逐字节一致，SHA-256 `dda37f4a3ee31d746b97d8e6a7cfe8db0bb6e32cec8d35160c365b4d9d8bcf15`；原始脱敏报告归档 SHA-256 `90f0eb6bb7f9b1b12e4553ae2b500e79a71b5dd5d855fcb2f59dca6b291ea275`）。

---

## 1. 试用范围与固定基线

| 项目 | 固定值 / 证据 |
| :--- | :--- |
| 仓库 | `zhazhongshizi/Mnemosyne` |
| 固定主线分支与 Commit SHA | `main` @ `0927352dfb9636dbd8a5330cfb18fa9805926c85` |
| 固定 Git Tree SHA | `788c546dce3d3e6cf6fa139a9da37af96418c28f` |
| 对应主线 CI | [Run `48025480964`](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48025480964)（`4/4 PASS`） |
| Rust 生产代码变更 | `0`（完全未修改） |
| 实测二进制 `mnemosyne.exe` SHA-256 | `a0452d73eea8468c2b6e44da394b830cdcf7b5a872701dadc1fbf416d2975149` |
| 受控试用助手版本 | `1.2.0-r6`（Schema v3；已在定向验证后冻结，**不合并入主线**） |
| 运行平台与隔离边界 | Windows x86_64、单本地账户、私有 NTFS 目录、单项目、仅 `127.0.0.1` 回环、`os-keyring`（Windows Credential Manager） |
| 时间与预算约束 | 12 分钟停止写入 / `<13` 分钟普通凭据服务端硬失效 / 15 分钟硬截止停机；单项目、最多 1 条记忆 + 1 条 checkpoint、WAL `<=16 MiB`、数据+运行目录 `<=64 MiB`、剩余磁盘 `>=1 GiB` |
| 监督与执行模式 | 负责人本机人工监督 + 独立显式路径 `EmergencyStop` 入口；本机代理作为操作者通过受控脚本执行无模型 MCP 协议步骤 |

### 1.1 冻结的 `1.2.0-r6` 助手摘要（与审查包一致，未合入主线）

| 文件 | 字节数 | SHA-256 |
| :--- | ---: | :--- |
| `MnemosyneTrial.ps1` | `220,480` | `4c352d1ad7c400322224833a956af2c30cb78a7411a5fc392d0b157e302000fe` |
| `Test-MnemosyneTrialSynthetic.ps1` | `115,762` | `acd3777fa8b270a5d62be57a57df03acab356f71b71702661db98eb00622a47d` |
| `README.md` | `12,826` | `28e2320aa660d2c9397a2f9c86a5d64e6e1bb6c1615c611d2676ef1db4b03973` |
| `Mnemosyne-TrialHelper-Review-0927352-r6.zip` | `85,648` | `fe022590399e78cbcb4a154b4b882b1c4c5c7f4818b36fcd5a5d5107a45a8e59` |

### 1.2 试用前合成验证基线与验收口径

- `r3`（Astra 独立复核）：`47/47 PASS`（`1062.181s`，含 12m/`<13m`/15m 正式墙钟无人操作全流程）
- `r4`（Astra 独立复核）：`11/11 PASS`（`-TargetedR4Only`，`144.086s`）
- `r5`（Astra 独立复核）：`4/4 PASS`（`-TargetedR5Only`，`111.936s`）
- `r6`（**由负责人接受有限风险后批准由 Developer 完成最终定向验证并冻结，未获得新的 Astra 独立验收**）：`7/7 PASS`（`-TargetedR6Only`，`87.734s`）

---

## 2. 首次尝试（Attempt 1）：异常触发、只读对账与受控凭据清理

- **试用目录（脱敏表示）**：`<USER_HOME>\Mnemosyne-Trial-Real-20261209`（原始受保护现场目录在原位只读保留，未删除、未迁移）
- **发生现象**：
  1. `Start` 阶段完整编译固定基线 `0927352`（耗时 `104.549s`，生成并固定二进制 SHA-256 `a0452d73...`），私有 NTFS 预检通过，成功拉起 Daemon（`de25a4b1-22cd-4a2d-8002-355a132551ae`，回环 `127.0.0.1:62423`）及独立 Watchdog，创建单项目并签发 3 个 `os-keyring` 凭据（`admin` / `writer` / `reader`）。
  2. `Start` 命令所在 shell 进程退出后，宿主环境（Antigravity `run_command`）的 Windows Job Object 同步终止了子进程树（`HOST-WIN-JOB-OBJECT-01`），导致 Daemon 与 Watchdog 一并退出并遗留 `stale_endpoint`。
  3. 后续写入前存活与健康检查立即拦截，**未发生任何业务记忆写入**（`writes_used = 0`，`checkpoints_used = 0`），按安全降级流程执行 `Halt`（原因：`antigravity_run_command_job_object_killed_daemon_and_watchdog_on_start_exit`）与只读 `Reconcile`，记录 3 个凭据仍处于 `PRESENT`（`CredReadW = 0/0/0`），保留全部现场并暂停。
- **经负责人明确授权的受控清理**：
  - 仅在原目录使用已核验原二进制（`a0452d73...`）与已有管理员凭据临时启动受控清理实例（`e4642de7-530a-482c-83a6-4feb4318513b`，恢复识别原失效实例 `de25a4b1-...`），不重签凭据、不开放业务写入、不恢复旧快照、不操作其他实例。
  - 精确核销全部 3 个残留凭据并停机，核验结果：
    - `CredReadW`（清理前 → 清理后）：`admin: 0 -> 1168`，`writer: 0 -> 1168`，`reader: 0 -> 1168`（`ERROR_NOT_FOUND`）
    - 停机状态：`post_status = stopped`（退出码 `6`），`post_stop = not_running`
    - 残留检查：`endpoint_gone = true`，`wal_gone = true`，`shm_gone = true`，`running_mnemosyne_procs = 0`
    - 原始只读对账文件 `last-reconcile.json` 与异常现场完整保留，另生成清理审计文件 `credential-cleanup-audit.json`（`all_confirmed_clean = true`）。

---

## 3. 第二次尝试（Attempt 2）：单会话完整受控真实试用（PASS）

- **试用目录（脱敏表示）**：`<USER_HOME>\Mnemosyne-Trial-Real-20261209-2`（原始受保护证据目录在原位保留，未删除、未重启、未迁移）
- **执行方式**：经负责人批准，复用已核验二进制（`a0452d73...`，重新核验 SHA-256 与全新目标目录安全基线），在同一条连续 PowerShell 执行会话内顺序完成 `Start -> Write -> Search -> Checkpoint -> Receive -> Budget/Reconcile -> Shutdown`，总耗时 **`10.755s`**。

### 3.1 分阶段验收结果

| 阶段 | 状态 | 关键脱敏证据 |
| :--- | :--- | :--- |
| **Start** | PASS | `build_mode=verified_reuse_binary`；Daemon `789e7b5d-bc12-44c7-9f57-d4113849a55f`（`127.0.0.1:58842`）；SQLite `3.54.1`（`wal`，schema `v12`）；`os-keyring`；Watchdog 启动并健康；单项目 `05ef31a6-50c9-4bcf-b08d-e28e256a6a38`；`writer`（`write`，TTL `750s`）与 `reader`（`read`，TTL `750s`）均满足统一试用起点后 `<780s` 失效约束 |
| **Write** | PASS | 写入 1 条经负责人确认的非敏感真实记忆：`memory_id=e48c7d0f-2d25-4ae4-ab07-a6779230e341`，`revision=1`，`kind=project`，`body_bytes=278`，`body_sha256=5605f91cf8ed7efd4ae774a290237a947278d1e8b35f398a0f3be230fbdd45c6`，`receipt_after_cutoff=false`（标题与正文已脱敏，不入归档） |
| **Search** | PASS | 单关键词检索命中 `hit_count=1`，精确命中 `e48c7d0f-...`，来源标注 `source_kind=agent_report`、`verification_status=unverified`、`revision=1` |
| **Checkpoint** | PASS | 写入 1 条交接检查点：`checkpoint_id=05b2899b-cc51-4283-9dce-0ce735ad5908`，`revision=1`，绑定 `git_sha=0927352...` 与引用 `e48c7d0f-...@rev1`，`receipt_after_cutoff=false` |
| **Receive（独立只读身份）** | PASS | 独立 `reader`（`scope=read`，`write_generation=0`）读取项目上下文与检查点，`referenced_count=1`，`referenced_memory_id=e48c7d0f-...`，`body_exact_match=true`，`memory_list_count=2` |
| **Budget & Reconcile** | PASS | `elapsed=6.28s`，`WAL=1,207,192 B`（`<16 MiB`），`data+runtime=1,244,603 B`（`<64 MiB`），`free_disk=85.66 GB`（`>=1 GiB`），`writes_used=1`，`checkpoints_used=1`，`violations=[]`，`binary_sha256_ok=true`，`directory_objects_intact=true`，`issuances=committed`，`pending_unknown=0`，`body_sha256_ok=true` |
| **Shutdown（停机与凭据核销）** | PASS | 耗时 `1,717 ms`（总经过 `9.395s / 900s`，`within_hard_deadline=true`）；`post_status=stopped`，`post_stop=not_running`，`endpoint/wal/shm=gone`；`CredReadW`：`admin=1168`、`writer=1168`、`reader=1168`（`all_confirmed_clean=true`，`unknown_count=0`，`present_count=0`）；Watchdog 自然退出（`exited_after_shutdown`）；`running_mnemosyne_now=0`；现场证据保留（`evidence_removed=false`） |

两次试用均已独立确认服务完全停止、全部试用凭据精确核销、无残留 `mnemosyne` 进程。

---

## 4. 已发现的宿主环境约束（`HOST-WIN-JOB-OBJECT-01`）

### 4.1 Antigravity `run_command` 的 Windows Job Object 子进程回收约束

- **约束编号**：`HOST-WIN-JOB-OBJECT-01`
- **现象事实**：在 Windows 上，Antigravity 工具执行器 `run_command` 为每次命令调用绑定 Windows Job Object；当该次命令退出时，Job Object 会同步终止其派生的全部子进程树，即使子进程以分离方式启动（包括本地 Mnemosyne Daemon 与后台 Watchdog）。
- **实际影响**：
  - 无法在“命令 1 调用 `Start` 后退出、命令 2 再调用 `Write`”的跨 `run_command` 模式下维持常驻 Daemon。
  - 若由代理通过 `run_command` 驱动短生命周期流程，必须在**单条连续会话**内完成启动、操作与停机；本次严格遵守不绕过宿主 Job Object 隔离或禁用安全机制的原则。
- **对后续常驻服务与原生客户端集成设计的影响**：
  - 后续若接入原生桌面客户端或支持跨会话长期工作，Daemon 生命周期不能寄宿在短暂的工具子 shell 内，而须由**独立宿主终端 / 官方受控启动入口 / 后续审定的后台服务管理机制**承载，并同时保持现有的回环认证、OS 排他锁、实例身份校验与凭据生命周期约束。

---

## 5. 明确的验收边界与非声明事项

1. **仅通过无模型 MCP 协议层真实数据试用**：本次直接通过冻结的 `r6` PowerShell 助手与本地 `mnemosyne` MCP / CLI 交互，**未接入 Antigravity、Codex 或任何其他厂商客户端，未调用厂商模型，未修改全局客户端配置**。
2. **不等同于厂商客户端原生真实数据接入或正式自举**：不能因本轮 PASS 推论原生桌面/CLI 客户端真实数据接入、长期无人值守跨会话自举、多项目并行调度或跨平台（Linux/macOS/WSL2）真实试用已通过。
3. **保留 Phase 1D/1E 原有 PARTIAL 项与剩余风险**：本次受控试用成功不代表关闭 E1 受管恢复（按负责人决策 A 保持关闭）、E2.1 完整祖先链与 SQLite VFS 对象绑定（M1b）、E2.2 真实提供者故障及 macOS/Linux 钥匙串实测、E3.1 物理断电/厂商真实丢回执、E3.2 共享 FTS5 BM25 统计与时序隔离、E3.4 全库/主体/磁盘配额或 1D 延期客户端/平台组合。见 [Phase 1E 风险登记](phase-1e-risk-register.md) 与 [Phase 1E 独立终审](phase-1e-final-review.md)。
4. **助手层与服务端边界不变**：时间/磁盘/WAL/64 MiB/写次数/Watchdog 属助手层操作员停止线；`<780s` 普通凭据过期（`UNAUTHENTICATED`）、`remove-grant`（`FORBIDDEN`）、`token revoke`/停机、`os-keyring` 与幂等事务属 Rust 服务端硬限制。`r6` 助手由负责人接受有限风险后经 Developer 定向验证并冻结，未获得新的 Astra 独立验收，且不合并入主线。
5. **未开放事项**：正式恢复、旧快照实际恢复、线上恢复、长期无人值守运行、正式真实项目自举、助手合并入主线、Phase 2 开发均**继续保持既有准入限制（NO-GO / 未批准）**。
6. **工作树迁移后验收不自动继承**：本报告记录的试用是在原活动路径下于工作区收拢迁移前完成的；工作目录整理至 `.local/worktrees/` 后，不宣称迁移后的路径环境已自动通过原有试用验收。
