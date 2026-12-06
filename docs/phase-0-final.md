# Phase 0 最终收尾与全量 ADR 验收报告

> 报告更新日期：2026-12-06  
> 演进链路：Codex 初始提交 `d5f6cd5d74aafa66116c17cd88c36f6c76be5891` → CI 基线提交 `fe6789e9168e0b25b4c1c67a981e333e9a07d6ab` → CI 证据归档提交 `3dad7520550cd87a5446e344ed192cae08dd208c` → 本轮全量 ADR 定案收尾提交  
> 私有仓库：`https://github.com/zhazhongshizi/Mnemosyne`（Private）  
> 历史阶段快照保留：[Phase 0 初始验收报告](phase-0.md) · [Phase 0 独立交叉审查报告](phase-0-review.md)

---

## 1. 最终结论

**Phase 0 全部技术验证门禁与七份架构决策（ADR-001～ADR-007）均已完成收尾定案。**

1. **三平台原生 CI 与依赖审计连续全绿**：GitHub Actions 在 `fe6789e`（Run `47615585272`）与 `3dad752`（Run `47615999890`）两次运行中均以 **4/4 作业一次通过**（`windows-2022`、`ubuntu-24.04`、`macos-15` 原生编译/单测/协议安全 smoke test，以及 `audit` 作业 `cargo deny check` + `cargo audit`），零交叉编译替代、零失败重试。
2. **七份 ADR 全部审定**：
   - **完全批准（`accepted`）**：[ADR-001](adr/001-platform.md)、[ADR-002](adr/002-transport.md)、[ADR-004](adr/004-identity.md)、[ADR-005](adr/005-adapters.md)、[ADR-006](adr/006-security.md)、[ADR-007](adr/007-release.md)。
   - **有条件批准（`accepted` · conditional）**：[ADR-003](adr/003-storage.md)——专用数据库线程、有界请求通道、背压/超时/提交后语义及 WAL/外键/迁移回滚/在线热备的**架构方向已批准**；`rusqlite`（`bundled` SQLite）驱动及 FTS5 分词组合的**技术选型尚待 Phase 1 初始子阶段实测通过后最终锁定**（保留基于实测重新评估 `sqlx` 的可能）。
3. **跨文档一致性与阶段纪律**：已核对全部七份 ADR、[PLAN.md](../PLAN.md)、[AGENTS.md](../AGENTS.md)、[兼容性矩阵](compatibility.md) 与 [威胁模型](security.md) 的一致性。本轮未擅自扩大 Phase 1 范围、未引入任何新依赖或 Phase 1 业务代码，完成后停机等待项目负责人正式批准启动 Phase 1。

---

## 2. 最终 ADR 状态总表与待验证条件

| ADR | 最终状态 | 已批准架构方向 | 尚待后续阶段实测验证的条件 |
|---|---|---|---|
| [ADR-001 平台基线与分发边界](adr/001-platform.md) | `accepted` | Windows x86_64、Linux x86_64、macOS ARM64 保持 Tier 1；Linux CI 采用 `ubuntu-24.04` 并与未来发行包 glibc 下限解耦；macOS ARM64 采用原生 `macos-15` runner；WSL2 单列互操作专项 | Phase 5 发行包格式与低版本 glibc 兼容矩阵；Linux/macOS 真机官方客户端实测 |
| [ADR-002 单服务与本地传输](adr/002-transport.md) | `accepted` | 每数据目录唯一持有 OS 排他文件锁的 Daemon（禁止仅靠 PID 文件）；默认仅绑定 `127.0.0.1` Streamable HTTP + 无业务状态且不直连 DB 的 `mnemosyne mcp` `stdio` 薄桥；受保护运行时目录存放不含令牌的端点发现信息；明确异常退出、失效端点接管、有界重连、协议版本兼容、凭据轮换与 WSL2 Interop 薄桥 | Phase 1 三平台排他锁竞争与强杀恢复、运行时目录权限（`0700`/`0600`/Windows ACL）负向测试、薄桥重连/版本不匹配/令牌轮换与 WSL2 Interop 实测 |
| [ADR-003 SQLite 驱动、恢复和检索](adr/003-storage.md) | `accepted`（**有条件批准**） | **架构已批准**：专用 DB 工作线程 + 有界请求通道 + 背压拒绝/排队与执行超时/`COMMIT` 后取消不伪造回滚语义 + WAL/外键/版本化迁移事务回滚/SQLite 在线备份 | **Phase 1 初始子阶段准入门槛（选型待验证）**：三平台实测 `rusqlite` + `bundled` SQLite（未验证前不宣称通过，保留重评 `sqlx`）；对比 FTS5 默认分词、`trigram` 与精确匹配在连续中文、二字中文词、英文、代码标识符、路径片段及混合语言 6 类样本上的表现 |
| [ADR-004 项目身份、证据和删除](adr/004-identity.md) | `accepted` | 服务端生成并区分 `project_id`/`workspace_id`/`memory_id`/`principal_id`/`agent_id`/`session_id`/`revision`（禁以路径/目录名/Git remote/厂商会话 ID 为全局项目身份）；显式工作区映射支持多平台、迁移与 Git Worktree；复合作用域 + TTL + 内容冲突检测幂等键；单事务 `expected_revision` CAS；来源与验证分离（禁将 `agent_report` 直接视为 `verified`）；记忆属不可信数据；区分归档、软删除与管理级彻底清除（Purge）及索引/审计 tombstone/离线备份边界；服务端独立控制跨项目授权 | Phase 1 验证多工作区/Worktree 符号链接规范化、并发 CAS 冲突、同键异参冲突拒绝、跨项目越权拦截，以及 Purge 后主表/修订表/FTS5/空闲页无残留 |
| [ADR-005 客户端能力及降级](adr/005-adapters.md) | `accepted` | MCP、Plugin、Hooks、ACP 职责分离；厂商专用适配器严格隔离在边界层，禁止侵入核心或直连数据库；能力矩阵按真实客户端版本留证，未测能力保持 `unknown`；Hook 不可用时降级至 Skill、手动 MCP 调用或 CLI；完整程序化调度仍安排在 Phase 4 | 桌面 App UI 挂载与审批实测、Linux/macOS 真机官方客户端实测、Phase 2 各客户端 Hook 退出语义、Phase 4 ACP `session/cancel` 与 App Server 兼容测试 |
| [ADR-006 本地通信与凭据安全](adr/006-security.md) | `accepted` | 本机受认证 HTTP + `mnemosyne mcp` `stdio` 薄桥双接入；优先 OS 安全凭据存储，无桌面 Linux 采用 `0700`/`0600` 受保护秘密文件或受控环境变量分级回退；WSL2 优先同环境或经 Interop 调用宿主薄桥 | Phase 1 三平台 OS 凭据存储读写、无桌面 Linux 权限回退与防泄露负向测试 |
| [ADR-007 工程规范与依赖治理](adr/007-release.md) | `accepted` | `MIT OR Apache-2.0` 双许可证；Rust Edition 2024、锁定 `1.96.0`、MSRV 依实测确定；`deny.toml` + `cargo-deny`/`cargo-audit` 审计；第三方 GitHub Actions 全量 40 位 Commit SHA 锁定 | 新增存储/平台依赖时持续通过三平台 `cargo-deny` 与 `cargo-audit`；Phase 5 代码签名、公证与 SBOM |

---

## 3. GitHub 托管三平台 CI 与依赖审计实际结果

经 `gh run list` 与 `gh run view` 实时核查，远端 `main` 分支最近两次推送的原生工作流运行结果如下（无任何失败运行记录）：

1. **最新远端 `main` 运行（Run `47615999890`）**
   - **运行链接**：`https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47615999890`
   - **被测 Commit SHA**：`3dad7520550cd87a5446e344ed192cae08dd208c`
   - **总体状态**：`completed` / **`success`**（4/4 作业全部通过）
2. **Phase 0 收尾代码基线运行（Run `47615585272`）**
   - **运行链接**：`https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47615585272`
   - **被测 Commit SHA**：`fe6789e9168e0b25b4c1c67a981e333e9a07d6ab`
   - **总体状态**：`completed` / **`success`**（4/4 作业全部通过）

| 作业名称 | 原生 Runner / 目标三元组 | 最新 Run `47615999890` Job ID | 基线 Run `47615585272` Job ID | 实跑验证内容与结论 |
|---|---|---|---|---|
| `probe (windows-2022, x86_64-pc-windows-msvc)` | `windows-2022` / `x86_64-pc-windows-msvc` | `145976134618` · **PASS** | `145974865145` · **PASS** | 原生 `rustc` host 与 Node 24 LTS 断言、`fmt`/`check`/`clippy -D warnings`、Rust 单测（2/2）、`node tests/probe.mjs` 全绿 |
| `probe (ubuntu-24.04, x86_64-unknown-linux-gnu)` | `ubuntu-24.04` / `x86_64-unknown-linux-gnu` | `145976134612` · **PASS** | `145974865120` · **PASS** | 同上，Linux x86_64 原生构建、单测与协议/安全边界 smoke test 全绿 |
| `probe (macos-15, aarch64-apple-darwin)` | `macos-15` / `aarch64-apple-darwin` | `145976134422` · **PASS** | `145974865205` · **PASS** | 同上，Apple Silicon ARM64 原生构建、单测与协议/安全边界 smoke test 全绿 |
| `audit` | `ubuntu-24.04`（供应链与许可审计） | `145976134644` · **PASS** | `145974864963` · **PASS** | `cargo deny check`（`advisories`、`bans`、`licenses`、`sources` 全通过）+ `cargo audit`（113 个锁包 0 漏洞）全绿 |

> 注：本轮仅提交文档与 ADR 更新，未修改任何 Rust 源码、`Cargo.lock` 或 CI 工作流；按 `AGENTS.md` 规范，本地提交后不自动执行 `git push`，待负责人授权推送后将在远端再次触发相同工作流。

---

## 4. 验收状态汇总（PASS / FAIL / NOT RUN / DEFERRED）

- **PASS（托管 CI）**：Windows x86_64（`windows-2022`）、Linux x86_64（`ubuntu-24.04`）、macOS ARM64（`macos-15`）原生编译、格式、Clippy、单测、双客户端 MCP 协议与 401/403/404/405/413 负向安全测试全通过；`cargo-deny` 与 `cargo-audit` 审计通过。
- **PASS（Windows x86_64 真机实测）**：本机 5 步基础检查通过；Codex CLI `0.173.0`（App Server）与 Antigravity CLI `1.5.25`（ACP v1 及 `--agy-turn` 真实模型回合、Headless `-p` + 工作区插件/`AGENTS.md`/Skill/`SessionStart` Hook）访问同一存活 Rust 探针并返回一致实例 UUID。
- **FAIL**：无（WSL2 NAT 下 guest 直连宿主 `127.0.0.1` 不通属已知网络隔离特性，已由 [ADR-002](adr/002-transport.md) 与 [ADR-006](adr/006-security.md) 定案通过同环境运行或 WSL2 Interop `mnemosyne.exe mcp` 薄桥解决）。
- **NOT RUN（保持 `unknown`，未推断为已通过）**：
  - Linux x86_64 与 macOS ARM64 真机上的 Codex / Antigravity 官方客户端实测。
  - Codex Desktop App 与 Antigravity Desktop App UI 直接挂载本服务及 UI 权限审批流。
  - 纯 WSL2 原生编译及 WSL2 Interop `stdio` 薄桥端到端实测。
  - Codex 插件/Hooks、Antigravity `PreToolUse`/`PostToolUse`/`Stop` Hook 退出语义、ACP `session/cancel` 取消终态与配额耗尽边界。
  - 本机直接执行 `cargo-deny` / `cargo-audit`（已在 GitHub CI `audit` 作业实跑通过，本机未擅自安装全局二进制）。
- **DEFERRED（严格留待后续阶段）**：
  - **Phase 1（初始子阶段）**：[ADR-003](adr/003-storage.md) 存储驱动（`rusqlite` + `bundled` SQLite）三平台恢复/备份验证与 6 类语料检索分词对比门禁。
  - **Phase 1（MVP 主体）**：单 Daemon（OS 单例锁 + 受保护端点发现 + 令牌轮换 + HTTP header 超时/连接数限制）、无状态 `mnemosyne mcp` `stdio` 薄桥、OS 安全凭据存储与无桌面 Linux `0600` 回退、显式工作区映射、幂等与修订 CAS、归档/软删/管理级 Purge、双端基础接入与脱敏审计。
  - **Phase 2–5**：自动工作记忆 Hooks、语义检索与可选加速后端、多 Agent 任务调度与隔离 Git Worktree、可选 Tauri GUI 与签名发行包。

---

## 5. 剩余风险清单与 Phase 1 启动前置说明

| 风险类别 | 具体风险描述 | 已批准缓解与门禁措施 |
|---|---|---|
| 存储驱动与分词选型尚未经真实负载实测 | `rusqlite`（`bundled` SQLite）在三平台的链接耗时、专用线程超时中断行为，以及 FTS5 默认分词/`trigram` 对连续中文与二字中文词的召回盲区尚未跑实测样本 | 已在 [ADR-003](adr/003-storage.md) 设为有条件批准并列为 **Phase 1 初始子阶段硬性准入门槛**；实测未达标则评估 `sqlx` 或调整“FTS5 + 精确/受控子串回退”组合 |
| 单例锁、异常退出与端点/凭据竞态 | 进程崩溃残留端点文件、跨平台文件锁语义差异或令牌轮换瞬间的客户端 `401` 断流 | 已在 [ADR-002](adr/002-transport.md) 禁止仅靠 PID 文件，要求 OS 排他文件锁 + 受保护运行时原子端点发现 + 有界重连与单次重读凭据；Phase 1 专项做并发抢锁与强杀恢复测试 |
| 记忆污染、并发覆盖与物理清除残留 | Agent 自述被误信为事实、提示词注入覆盖约束、并发更新丢写，或硬删除后 FTS5/空闲页/外部备份仍有残留 | 已在 [ADR-004](adr/004-identity.md) 强制来源与验证分离、不可信数据边界、单事务 `expected_revision` CAS、复合幂等键，以及管理级 Purge 联动清理与离线备份风险提示 |
| 客户端版本漂移与桌面端未验证缺口 | 桌面 App UI、其他 OS 客户端或实验性接口（如 Codex App Server 特定方法、AGY 插件 64 字符工具名上限）可能随上游版本变化 | 已在 [ADR-005](adr/005-adapters.md) 强制外围隔离、未测保持 `unknown`，并保留 Skill / 手动 MCP / CLI 降级路径 |
| 本地 HTTP 连接耗尽残余风险 | Phase 0 探针尚未限制慢速 HTTP 请求头读取时间与内核并发 TCP 连接数 | 已记录于 [威胁模型](security.md)，列为 Phase 1 生产 Daemon 网络入口必补项 |

**当前阶段动作**：Phase 0 文档与架构决策已全部就绪并提交本地版本库；现按指令停止，等待项目负责人审阅并正式批准进入 **Phase 1（首先执行 ADR-003 初始存储与检索技术验证子阶段）**。
