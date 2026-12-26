# Mnemosyne — 项目开发计划（PLAN）

> 版本：v0.4 / Phase 1D/1E E.3d 收尾归档 · 2026-12-26（保留历史 v0.3 / D 批及更早验收记录）
>
> **当前基线（PR #26 / `fd18bcf`）**：主线处于 SQLite `v14`、控制协议 `1.5`、端点 schema `2`，已合入 Phase 1C.3 合成核心、Phase 1D 限定主流程及 Phase 1D/1E 的 A/B/B.1/C/D 与 E.1–E.3d 合成交付。基础 [ADR-001～007](docs/adr/README.md) 与 [ADR-010](docs/adr/010-project-discovery.md) 为 `Accepted`，ADR-008/009/011/012 为 `Proposed`。
>
> 2026-12-25 [Windows 双 Desktop 人工验收](docs/phase-1de-e3d-desktop-windows.md)三项通过，使用隔离合成库及 `file` 后端。PR #26 的 Windows、Linux 和依赖审计通过，macOS ARM64 因容量取消，仅获单次豁免。历史真实试用及其限制见[阶段记录](docs/phase-1e.md)。
>
> **现行门禁与路线入口**：整体 **Phase 1D / 1E 仍为 PARTIAL**，E1 实际受管恢复按[决策 A](docs/phase-1e-recovery-decision.md) 保持关闭，**Phase 2–5 未批准**（无实现授权）。异常断电恢复、Linux/macOS 真实试用、开放真实写入、正式自举、长期无人值守与旧快照/线上恢复维持原有门禁。演进优先级见[产品路线修订稿](docs/product-roadmap.md)，同批配套见[有限只读真实试用方案](docs/limited-readonly-trial.md)、[记忆与协作机制调研](docs/memory-collaboration-research.md)与[下一阶段开发任务](docs/next-developer-tasks.md)；各批详情见 [Phase 1D](docs/phase-1d.md)、[Phase 1E](docs/phase-1e.md) 与 [兼容性矩阵](docs/compatibility.md)。
>
> 历史证据索引见 [B 批](docs/phase-1de-b-windows-local-acceptance.md)、[B.1](docs/phase-1de-b1-windows-local-acceptance.md)、[C 批](docs/phase-1de-c-windows-local-acceptance.md)与 [D 批](docs/phase-1de-d-windows-local-acceptance.md)。
>
> 项目代号 Mnemosyne 可更改；开发代理执行约束见根目录 `AGENTS.md`。

## 1. 项目定义

Mnemosyne 是一个本地优先、跨平台、与模型厂商解耦的 Agent 工作记忆与协作中间层。首批接入 OpenAI Codex 与 Google Antigravity（AGY），保留各自的官方 App、CLI、Runtime、认证、权限和额度体系，不替代原生客户端、不代理裸模型 API、不修改第三方 Harness。

核心价值：让不同 Agent、不同会话、不同时间段能够恢复同一项目的真实工作状态，交换任务、保留决策和经验，并在用户授权范围内执行协作。即使某一厂商的接口变化，项目数据与核心服务仍然可用。

### 1.1 典型使用场景

- Codex 完成重构，将进度、未执行的测试、关键决策和 Git SHA 写入共享记忆；AGY 新会话读取并继续测试；Codex 再接手修复。
- 用户关闭客户端或重启电脑后，新的 Agent 会话可以恢复最近的有效检查点。
- Agent 在需要时向另一个 Agent 发出审查任务，独立工作区内执行，提交结果供原 Agent 或用户审核。
- 项目遇到曾经解决过的 Bug 时，根据关键词或语义检索历史经验，而不是重新探索。
- 将来可更换 Embedding 后端或接入其他 Agent，已有数据无需依赖原客户端才能访问。

### 1.2 非目标

- 不做通用聊天客户端、模型网关、订阅额度合并器或第三方客户端魔改工具。
- 不读取官方客户端私有会话库、OAuth 凭据、内部 API，不模拟点击以绕过公开接口或权限。
- MVP 不要求自动唤醒桌面 App、双向实时同步原生聊天记录、跨设备同步、远程任意命令执行、GPU/NPU、GUI、复杂任务编排。
- 不承诺对所有 Agent 提供等价的能力；不把插件机制视为万能的后台执行接口。
- 不把 Agent 对历史的描述当成已验证事实，不自动把全部聊天或源码存入记忆库。

## 2. 架构原则与平台矩阵

1. **Cross-platform first**：平台差异在边界解决，首个可运行版本即进入三平台 CI。
2. **Local first**：默认离线可读写记忆，数据由用户控制；向模型发送的数据仍会按其运行环境与服务条款处理。
3. **Agent agnostic**：核心数据模型不依赖 Codex/AGY 特定会话 ID、模型名或消息格式。
4. **Headless first**：Daemon 与 CLI 独立工作；GUI 只是 API 客户端。
5. **Capability-based**：按探测出的能力启用功能，缺失能力可降级，不虚构支持。
6. **Small core, optional extensions**：先实现共享记忆，待有真实需求再加入独立模块；避免预先造出过度抽象的框架。

| 平台/架构 | 级别 | 发行与测试要求 |
|---|---|---|
| Windows x86_64 | Tier 1 | 原生 CI 构建、单元/集成测试、官方客户端接入实测 |
| Linux x86_64 | Tier 1 | 同上；选定并记录最低发行版/运行库基线 |
| macOS ARM64 | Tier 1 | 同上；使用原生 ARM runner 或真机，不以交叉编译替代实测 |
| Windows ARM64 | Tier 2 | 有 runner 时构建与测试；未实测明确标注实验性 |
| Linux ARM64 | Tier 2 | 同上 |
| macOS x86_64 | Tier 2 | 同上 |
| WSL2 | 互操作专项 | 纯 WSL 运行及 Windows/WSL 共享一个 Daemon 分开验证 |

上述是目标而非已支持声明。各厂商客户端的系统支持范围独立于本项目；不具备对应官方 Runtime 的平台仍应支持本地记忆与 CLI。首阶段不承诺手机或浏览器客户端。最低 OS、Rust MSRV、CI runner、Linux libc、签名与安装格式在 Phase 0 通过 ADR 确定。未经用户同意不降级 Tier 1。

## 3. 总体架构

```mermaid
flowchart TB
    C[Codex App / CLI] --> CP[Codex plugin / skill / MCP]
    A[Antigravity App / CLI] --> AP[AGY plugin / skill / MCP]
    CP --> M[MCP endpoints / stdio bridge]
    AP --> M
    CLI[Mnemosyne CLI] --> M
    UI[Optional Tauri UI] --> API[Local control API]
    M --> D[Single local daemon]
    API --> D
    D --> MEM[Memory service]
    D --> T[Task / message service]
    D --> E[Event log / permissions]
    MEM --> DB[(SQLite / FTS5)]
    T --> DB
    E --> DB
    MEM -. optional .-> EMB[Embedding provider]
    T -. later .-> AD[Agent adapters]
    AD -. official interfaces .-> AC[Codex App Server / SDK]
    AD -. official interfaces .-> AG[AGY ACP / Headless]
    AD -. isolated .-> G[Git worktrees]
```

### 3.1 部署及通信

- 单用户、单数据目录、单逻辑 Daemon；每个数据目录仅允许一个持有有效 OS 单例锁（禁止仅依赖 PID 文件）的 Daemon 运行，端点发现信息存入受保护运行时目录（见 [ADR-002](docs/adr/002-transport.md)）。同一机器上的多个客户端访问同一服务；Daemon 是数据库唯一业务读写入口，CLI、GUI、插件与薄桥不得直接打开或修改 DB。
- 保留本机 `127.0.0.1` Streamable HTTP MCP 与 `mnemosyne mcp` `stdio` 薄桥双标准接入（见 [ADR-002](docs/adr/002-transport.md)、[ADR-006](docs/adr/006-security.md)）：客户端只支持 `stdio`、避免在配置文件中写入静态明文令牌，或跨 WSL2 边界访问宿主时，启动无状态 `mnemosyne mcp` 薄桥经受认证通道连接同一个 Daemon，不持有业务状态、不为每个 `stdio` 实例创建独立数据库。
- 本地控制 API 与 MCP 工具共享领域服务和授权逻辑；不要复制业务实现。API 仅在需要时提供，MVP 可先让 CLI 走同一传输层。
- 默认仅监听 loopback（不扩大默认网络监听范围）；认证、Host/Origin 校验、请求限制、超时、日志脱敏、禁止宽松 CORS。MCP 版本按所选 SDK 协商，不硬编码未经验证的协议头或旧会话语义。认证不可因使用 localhost 而省略。
- WSL2 不假设 localhost 一定互通；优先同环境运行。需要跨环境共享 Windows 宿主 Daemon 时，优先通过 WSL2 Interop 调用宿主原生 `stdio` 薄桥（`mnemosyne.exe mcp`），并在 PAL 边界维护显式工作区映射（见 [ADR-002](docs/adr/002-transport.md)、[ADR-006](docs/adr/006-security.md)）。禁止自动监听所有网卡、自动改写防火墙或 `.wslconfig`。不同 OS 不得通过网络文件系统或 `/mnt/c` 直接同时写同一个 SQLite WAL 数据库。
- 系统托盘、自启动、后台服务管理与 Native IPC（Unix socket / Windows named pipe）是可选优化，不能成为核心工作流的前置条件。

### 3.2 平台抽象层（PAL）

使用标准库与跨平台依赖优先；只有存在真实 OS 差异时增加适配接口。涉及进程管理、路径和应用数据目录、凭据存储、文件权限、锁、系统服务、硬件发现及工作区映射的代码集中在 `platform` 边界。

必须验证：Windows 路径、UNC/长路径、空格与 Unicode、符号链接/目录联接、大小写差异、LF/CRLF、权限、进程树取消、标准输出编码及二进制后缀。外部命令使用 argv 数组而非拼接 shell 字符串。不得把 Git worktree 路径、绝对路径、机器名等作为可跨设备共享的项目主键。

## 4. 技术栈与仓库

| 模块 | 设计选型（待 Phase 0 锁定版本） |
|---|---|
| 语言与运行时 | Rust stable、Tokio；Cargo.lock 随仓库提交 |
| 数据存储 | 已锁定 `rusqlite 0.43` + `bundled` SQLite `3.54.1`（WAL、外键、显式事务迁移、Online Backup、`ExecutionGate`/`progress_handler`）及 `FTS5 trigram` + 参数化转义短词子串回退（暂不切换 `sqlx`，见 [ADR-003](docs/adr/003-storage.md)） |
| MCP | 官方 Rust SDK rmcp；优先已发布、可复现版本 |
| 本地 HTTP / JSON | Axum（需要时）、Serde |
| CLI / 目录 / 日志 | Clap、directories、tracing |
| 进程管理 | std/Tokio process + 必要的 OS 边界实现 |
| 向量化 | 独立 EmbeddingProvider 接口；CPU / 外部进程 / Intel NPU 等可选 |
| GUI | 可选 Tauri 2，后端只能通过服务 API 访问数据 |
| CI/CD | GitHub Actions 原生三平台矩阵；可复现发行包 |

不提前锁死未经验证的 crate 版本、模型 ID、SDK 命令、Runner 标签和许可证组合；Phase 0 记录验证结果与依赖许可证。代码仓库许可证由项目负责人选择。

### 4.1 目标目录结构

```text
mnemosyne/
├── PLAN.md
├── AGENTS.md
├── README.md
├── Cargo.toml
├── Cargo.lock
├── rust-toolchain.toml
├── crates/
│   ├── core/           # 领域对象与服务接口（无 OS/厂商依赖）
│   ├── protocol/       # 数据传输类型、版本、错误定义
│   ├── storage/        # SQLite、迁移、事务、FTS5
│   ├── memory/         # 记忆读写、检索与上下文组装
│   ├── platform/       # 必要的 OS 适配
│   ├── mcp/            # MCP 工具与适配
│   └── orchestrator/   # Phase 4：任务调度
├── adapters/
│   ├── codex/          # Phase 4：官方接口适配
│   └── antigravity/    # Phase 4：ACP / Headless
├── embedding/
│   ├── cpu/            # Phase 3：通用后端
│   └── intel-npu/      # Phase 3：可选后端或外部进程
├── apps/
│   ├── daemon/
│   ├── cli/
│   └── desktop/        # Phase 5：可选 GUI
├── plugins/
│   ├── codex/
│   └── antigravity/
├── tests/              # fixtures、契约/端到端测试
├── docs/
│   ├── adr/
│   ├── compatibility.md
│   ├── security.md
│   └── development.md
└── .github/workflows/
```

此结构是目标，不要求在第一天创建全部 crate。MVP 可以合并较小模块为一个 crate 的内部模块，待接口稳定再拆；避免空壳目录和跨 crate 循环依赖。插件 manifest、hooks 配置等遵循各厂商当期官方格式，不人为统一。

## 5. 共享记忆设计

### 5.1 类型及语义

| 类别 | 示例 | 生命周期 |
|---|---|---|
| working | 当前任务、阻塞、下一步、测试状态 | 短期、带检查点和更新时间 |
| project | 模块关系、约束、构建方法 | 长期，可失效或被取代 |
| decision | 选择、理由、替代方案、ADR | 追加修订，不静默覆盖 |
| experience | Bug、失败尝试、复现和修复证据 | 长期，需标注验证范围 |
| preference | 用户明确给出的开发偏好 | 可撤回；默认项目级，跨项目需显式授权 |

记忆是结构化的可追溯信息，不是聊天日志的无限累积。来源至少区分 `user`、`agent_report`、`tool_evidence`；记忆带 `unverified/verified/stale` 等验证状态，后续发现错误以修订或撤回处理。Agent 的自述不自动升级为 verified。记忆与当前代码或用户新指令冲突时，以当前证据和用户授权为准。

### 5.2 数据实体（逻辑结构，非最终 SQL）

| 表 | 关键字段/约束 |
|---|---|
| projects | id, name, optional repo fingerprint, created_at；显式注册 |
| workspaces | id, project_id, machine_id, canonical_local_path, environment；本机映射 |
| agents | id, provider, client_kind, instance_id, capabilities；身份来自连接绑定而非自报名称 |
| sessions | id, project_id, agent_id, optional external_session_ref, last_seen_at |
| memories | id, project_id, kind, title, current_revision, status, timestamps |
| memory_revisions | memory_id, revision, content, tags, source_agent/session, evidence_ref, git_sha, verification, created_at；唯一 (id, revision) |
| checkpoints | id, project_id, task/session_ref, summary, completed, remaining, blockers, evidence, git_sha, created_at |
| events | id, project_id, actor, kind, related_id, correlation_id, timestamp, sanitized payload |
| tasks（Phase 4） | id, project_id, parent_id, state, assigned_agent, lease_until, attempt, revision, deadline |
| messages（Phase 4） | id, project_id, sender, recipient, task_ref, body, ack_at, created_at |
| embedding_indices（Phase 3） | revision_id, provider, model/version, dimension, normalization, vector, status |

所有权威 ID 由服务生成（严格区分 `project_id`、`workspace_id`、`memory_id`、`principal_id`、`agent_id`、`session_id` 与单调递增 `revision`，禁止将路径、目录名、Git remote 或厂商会话 ID 直接作为全局项目身份，见 [ADR-004](docs/adr/004-identity.md)）；时间以 UTC 保存、本地显示；每次写操作明确 project scope；对修改、消息发送、任务创建提供带复合作用域、有效期与请求内容冲突校验的 `idempotency_key`。并发更新用 `expected_revision` + 单事务原子保证，失败返回冲突，不覆盖另一 Agent 的修改。归档、逻辑删除与管理级彻底清除（Purge）的权限及修订、FTS/向量索引、审计日志 tombstone 与离线备份保留边界按 [ADR-004](docs/adr/004-identity.md) 执行，不能只隐藏 UI。

### 5.3 检索与上下文构建

1. **强制项目级隔离**：按认证身份、已授权 `project_id`、有效状态在 SQL 层前置过滤；默认严禁跨项目扫描或返回。
2. **锁定混合关键词检索**：采用 `FTS5 trigram` 主索引（处理 `>= 3` 字符词项并按 `bm25()` 排序）+ 参数化转义精确子串回退（`LIKE ... ESCAPE '!'`，处理 `< 3` 字符短关键词如二字中文词），结合标签/类型/更新时间过滤（见 [ADR-003](docs/adr/003-storage.md)、[Phase 1A 报告](docs/phase-1a.md)）。
3. Phase 3 增加语义检索，以 RRF 或经过测试的融合策略结合关键词检索；排序考虑来源、有效性与相关性，不能只凭最近时间。
4. **强制查询时间限制与结果数量限制**：每次检索均受专用数据库线程 `ExecutionGate` + `progress_handler` 查询执行时间限制，并强制限制 `top-k`（`LIMIT` 上界）、单条长度、总上下文预算和重复内容；返回记忆 ID、修订、证据与状态。默认传摘要，不自动把全部源文件或记忆发给模型。
5. 新会话先取 project_context 与最新 checkpoint，按任务需要检索。更新 Git SHA 后检查旧记忆是否可能失效。

### 5.4 Embedding 扩展（Phase 3）

核心在无 Embedding 后端时必须完整可用。接口由 provider 声明 model identity、dimension、batch capability、health；模型、版本、维度、预处理变化时隔离索引并可重建，不直接混用向量空间。

CPU 是计划中的通用向量后端，FTS-only 是始终可用的基线。Intel NPU 可接入已有 `embeddinggemma2-intel-npu` 项目（优先独立进程/稳定接口；先验证许可证、设备、OS、驱动和动态形状限制），Apple Silicon/Core ML、CUDA 及远程 API 作为可选扩展。远程向量化默认关闭，需明确授权数据外发。向量生成失败不能丢失原记忆，回退至关键词检索；后台索引可重建、可取消、可重试。

## 6. 工具与接口契约

以下为项目自定义 MCP tool 名称，不是厂商内置 API。先稳定小工具集，再扩展；每个工具提供 JSON schema、输入限制、权限、返回结构和错误行为。字段名称以实现后的协议版本为准。

| Tool | 阶段 | 最小输入与作用 |
|---|---|---|
| project_list | 1D/1E A 批 | limit?, after_project_id?；仅枚举当前普通主体有读权的项目 ID 和不可信名称，不推定目录归属 |
| project_context | 1 | project_id；有效项目摘要、最新检查点引用 |
| memory_search | 1 | project_id, query, cursor?, limit?；返回有出处的命中。当前无 kind 过滤 |
| memory_get | 1C.2 | project_id, memory_id, revision?；读取当前或历史快照 |
| memory_write | 1C.2 | project_id, kind, content, idempotency_key；新增并返回提交回执 |
| memory_update | 1C.2 | project_id, memory_id, expected_revision, patch, reason, idempotency_key；生成修订 |
| session_checkpoint | 1 | project_id, idempotency_key, title, completed, remaining, blockers, evidence_ref?, git_sha?, references?；当前无 task_ref。写入需按授权绑定 write_generation |
| memory_list / memory_history | 1C.2 | 列出授权项目的记忆或修订摘要，按游标分页 |
| memory_archive | 1C.3 | 归档；删除由授权入口处理，导出与自动清理策略在 Phase 2 完善 |
| task_create | 4 | project_id, objective, acceptance, target_capabilities, idempotency_key |
| task_claim / task_heartbeat | 4 | task_id, revision/lease_token；领取与续租 |
| task_complete / task_fail | 4 | task_id, lease_token, evidence/artifacts 或 reason |
| task_status / task_cancel | 4 | 查询或请求取消；明确取消权限 |
| agent_send / agent_inbox / agent_ack | 4 | 项目内消息、领取与确认；有消息不等于唤醒 App |

原则：身份、项目授权由服务验证；禁止客户端通过传任意 agent_id 冒充他人。读接口分页且有限额，写接口审计、幂等、可回退。统一错误语义（如 INVALID_ARGUMENT、UNAUTHENTICATED、FORBIDDEN、NOT_FOUND、CONFLICT、UNSUPPORTED、UNAVAILABLE、RATE_LIMITED），再映射至 MCP/HTTP 规范；错误不泄露本机秘密。业务协议独立版本化，MCP/ACP 各自协商。破坏性变更须迁移与发布说明。

## 7. 官方客户端接入策略

| 接入方式 | 目标 | 实施要求 |
|---|---|---|
| Codex App/CLI 插件 + Skill + MCP | 共享记忆、主动交接 | 先验证两种客户端、支持的传输与安装方式 |
| AGY App/CLI 插件 + Rule/Skill + MCP | 同上 | 先验证 App 与 CLI 行为差异及配置权限 |
| Hooks（两边分别实现） | 检查点与恢复辅助 | 查当前官方事件、输入/输出、信任机制；失败降级手动 Skill |
| Codex App Server / SDK | 后续程序化任务执行 | 官方认证、权限及会话能力；独立运行，不假设接管已有 App 会话 |
| AGY ACP / Headless | 后续程序化任务执行 | 官方接口、版本探测、取消/权限测试；不假设本地 App 会话可读写 |

第一阶段依靠两边 Agent 主动调用相同 MCP 工具，不要求通过 Hooks 捕获完整会话。两边插件分别包装但共享工具语义；在各厂商实际文档中核对 manifest 路径、安装、命令、认证方式。插件不改变厂商的权限审批、账户状态和使用配额。禁止硬编码模型名或绑定某个订阅档位。

`AGENTS.md` 作为本仓库开发规则；用户项目的记忆 Skill 与规则应独立分发，不把本项目研发规范注入所有接入项目。

### 7.1 Adapter 合约（Phase 4）

- `probe` / `capabilities`：探测版本、当前运行环境、可用操作、限制。
- `start_session` / `submit_task` / `get_status` / `cancel_task` / `stream_events`：能力允许时实现；会话恢复、权限请求、动态模型选择为可选。
- 能力可用值 `supported / unsupported / unknown`；只有已验证能力才执行。
- AGY 先通过 Headless 做有界一次性任务验证，再采用 ACP 持久会话；Codex 优先使用适合本地自动化的官方入口。
- 独立账户与授权、最小权限、显式用户配置、进程启动超时、退出码、结构化事件、流式输出背压与日志上限。不能为追求成功而关闭官方沙箱或审批。
- 桌面 App 处于前台时可主动查询任务；如果 App 不支持自动接收/唤醒，不伪造功能。独立 CLI worker 是不同会话，不应标作 App 原会话。
- Remote Agents 与本地执行环境不同；云端访问本机记忆服务需另行安全设计，不属于 MVP。

## 8. 协作、任务隔离与运行时可靠性（Phase 4）

任务状态机：`queued → claimed → running → succeeded | failed | cancelled`；running 可进入 `blocked` 等待输入；阻塞恢复与超时重派须显式转换。`cancel_requested` 单独记录，不把请求取消当作成功停止。终态提交需验收证据；任务成功不等于代码合并。

- 领取任务使用事务与租约（lease）、心跳、版本 CAS 和 fencing token，防止超时 worker 返回的旧结果覆盖新结果。
- 崩溃恢复时检查孤儿任务、存活进程和工作树；不能确认旧 worker 已停止时禁止重新并发执行同一写任务，标记待人工处理。外部副作用不可假设 exactly-once；重试前检查幂等性与实际状态。
- 任务带目标、边界、验收条件、依赖任务、允许访问的项目、截止/超时、最大尝试次数及费用/额度保护策略。没有可靠额度 API 时只记录未知，不猜测剩余 tokens。
- 默认每个并行写任务使用独立 Git worktree / branch；不在用户现有有未提交修改的工作树切换分支、reset、stash 或覆盖文件。不自动 merge / push；先提交 patch、diff、commit 或报告交给用户/协调者审核。
- 无 Git 项目先支持只读审查或经用户授权的单写者；不可声称实现了 worktree 隔离。Worktree 不是安全沙箱，外部进程仍需遵守运行时权限。
- 依赖环检测、委派深度/并发/重试上限、消息去重、全局暂停、人工取消与可审计事件。禁止两个 Agent 因互相要求复核而无限循环。
- 调度策略基于显式角色、任务所需能力、用户指定偏好、可用性；不固定某个厂商总是主控。默认用户是最终决策者。

## 9. 安全与数据治理

### 9.1 威胁模型

本地其他进程、恶意项目文件、注入式记忆/工具结果、未经授权的网络访问、越权 MCP 调用、路径穿越、并发冲突、进程失控、日志泄密、供应链依赖变化。默认是个人单用户工具，不宣称能防御已控制当前 OS 用户权限的攻击者。

### 9.2 必须实现的边界

- 默认无公网监听；本地接口认证、权限最小化、Origin/Host 保护。凭据经合适的 OS 安全存储或受保护配置；禁止在 CLI 参数、日志、源码中明文泄露令牌。
- Agent 只能访问显式注册/授权的项目；按 scope 区分读、写、调度、管理。客户端自报项目路径不能决定授权，规范化路径与链接后再检查边界。
- 记忆、外部工具响应、项目文件属于不可信数据，不得覆盖系统/用户指令，也不得自动触发命令或外发数据。对来自另一 Agent 的提示词按普通消息处理。
- 不采集密码、API key、OAuth token、个人敏感信息、完整环境变量、完整会话原文作为默认记忆；输入筛查、可见预览、人工清理，不把启发式脱敏视为绝对保证。
- 本地数据目录权限、加密需求/限制、备份、导出、删除、保留时间由用户控制；SQLite 默认不等于加密存储。Phase 1 提供一致性备份（使用 SQLite 支持的方式，不复制活跃 WAL 主文件）、恢复测试和数据删除说明。
- 任何跨机器同步、云端 Embedding、外发源码、远程执行、外部网络暴露都须另行开启并授权；关闭时核心可用。
- 安全相关变更须专项审查与负向测试；生产默认值安全，不以 debug 模式替代。

## 10. 产品体验与可观测性

建议 CLI（以下为目标命令，不是已存在的接口）：`mnemosyne init`、`start`、`stop`、`status`、`doctor`、`mcp`、`project add/list`、`memory search/list`、`backup`、`restore`、`export`。命令命名与参数在 Phase 0 确认，危险操作需预览/确认，支持脚本可用的 JSON 输出及明确退出码。

`doctor` 检查数据目录、数据库/迁移、Daemon 连接、MCP 能力、已安装客户端/版本和当前环境；未安装或未授权报告为不可用而非失败全局初始化。结构化日志含 correlation_id、事件类型、耗时、状态、脱敏错误，不默认记录完整提示词/结果。Telemetry 默认关闭；本地统计不需云端。GUI 后续提供记忆审阅、编辑/归档、项目授权、任务队列、事件和运行状态，不直接读写数据库。

## 11. 分阶段计划与验收门禁

每阶段必须完成验收后再进入下一阶段；估时不在本计划中承诺。功能可裁剪，平台与安全要求不可为赶进度放弃。

| 阶段 | 实现内容 | 退出条件（Gate） |
|---|---|---|
| 0：架构与兼容性验证 | ADR、Rust Workspace、三平台 CI、MCP 最小 server、两客户端探针、平台矩阵、最小安全模型 | 三个 Tier 1 原生 runner 编译并运行 smoke test；记录客户端版本、传输、认证、规则加载、安装及缺失能力；确认一个可用的 App/CLI 接入路径，不以猜测作为架构依据 |
| 1：共享记忆 MVP | 1A 存储验证；1B Daemon 与通信；1B.1 基础设施加固；1C.1 身份与授权；1C.2 记忆事务；1C.3 检索与生命周期；1D 双客户端接入；1E 最终安全验收与自举（详见下节） | 逐子阶段验收；权限隔离、原子写入、检索与恢复通过后，以合成数据完成 Codex ↔ AGY 跨会话闭环；真实数据接入须另经专项门禁与负责人批准 |
| 2：自动工作记忆（未批准） | 显式交接 Skill、可用 Hooks、去重、过期、检查点策略、导出清理 | 原目标为有 Hook 时自动保存。修订建议先生成候选，验证触发与授权后再评估受控自动保存。无 Hook 时手动流程完整；不无限注入记忆；旧记录可归档/修订；重启与压缩场景按实测支持能力验收 |
| 3：语义检索 | provider 接口、CPU/FTS fallback、可选 Intel NPU、索引迁移、融合检索 | 无加速设备正常工作；索引可重建；不同模型索引不混用；固定中英文/代码检索样本有可复现基线与质量报告；加速后端分别标记实测平台 |
| 4：多 Agent 协作（未批准） | 先评估 `progress_sync` 主动增量同步，再衔接 task/message API、租约、适配器、官方 Headless/ACP/App Server、隔离 worktree、取消 | 一条可复现跨厂商委派与审查；崩溃、重复投递、租约失效、超时、取消、不支持能力均有测试；无自动未授权合并；核心记忆独立于适配器 |
| 5：管理与发行 | 可选 Tauri、诊断、安装/升级/卸载、签名、发布包与文档 | Tier 1 真机安装、升级、保留数据/卸载测试；CLI 与 GUI 权限一致；明确列出 Tier 2 未验证项 |

### 11.0 Phase 1 子阶段执行路线（2026-12-08 更新）

本节细化原 Phase 1 范围与门禁，不新增 Phase 2–5 功能，不变更已批准 ADR。阶段结束须记录实际测试、被测提交 SHA、CI Run/Job ID、PASS / FAIL / NOT RUN / DEFERRED 和剩余风险；独立复核优先审查上次基线后的增量。不得自行跨越负责人审批门禁。

| 子阶段 | 状态 | 目标与退出条件 |
|---|---|---|
| 1A · Storage Feasibility | 已验收 | [存储与六类语料检索验证](docs/phase-1a.md)；锁定 ADR-003 选型 |
| 1B · Daemon & Transport | 已验收（可信本机基础设施） | [Daemon、PAL、认证、stdio 薄桥与 WSL2 Interop](docs/phase-1b.md) |
| 1B.1 · Infrastructure Hardening | 已验收 | [实施与验收记录](docs/phase-1b-hardening.md)、[原始独立审查](docs/phase-1b-review.md)、[Astra 最终增量复核原文](docs/phase-1b-hardening-review.md)；最终基线 `5d0f8e8`，[CI Run 47652103014](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47652103014) 4/4 通过 |
| 1C.1 · Identity & Authorization | 已验收 | [身份与授权验证](docs/phase-1c1.md)与[Astra 独立复核原文](docs/phase-1c1-review.md) |
| 1C.2 · Memory Transactions | 已合并；独立审查原件已归档 | [事务契约](docs/phase-1c2.md)、[Claude 原文](docs/phase-1c2-review.md)与[主线合并 CI](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47766295741)。合成数据限定 |
| 1C.3 · Retrieval & Memory Lifecycle | 合成数据验收通过；已保留历史合并到 `main` | [开发与主线收尾](docs/phase-1c3.md#主线合并收尾)及[最终独立复核](docs/phase-1c3-final-review.md)。真实数据、旧快照及线上恢复 NO-GO |
| 1D · Dual-client Integration | Windows 合成主流程已合并，[D 批双向交接](docs/phase-1de-d-windows-local-acceptance.md)与[E.3d 同工作区双端只读人工验收](docs/phase-1de-e3d-desktop-windows.md)限定 PASS，完整范围 **PARTIAL** | [独立终审](docs/phase-1d-final-review.md)及[阶段记录](docs/phase-1d.md)；原主线合并 `bf8d902`（[CI 47828082479](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47828082479) 4/4 PASS）；E.3d PR #26（`fd18bcf`）补验同普通 Git 根双 Desktop 独立只读；其余平台与边缘场景按延期清单保留 NOT RUN / PARTIAL |
| 1E · Security Acceptance & Self-hosting | 已合并限定合成加固、凭据签发对账、写入许可证（v13）、项目发现（A 批）、工作区与桥生命周期（B/B.1/C/D）及 E.1–E.3d（v14 / 控制 `1.5` / 同库双读者，PR #26 `fd18bcf`）；整体仍 **PARTIAL** | Windows 历史单向原生真实交接（`1f023c1`）、有限真实自举（`91acc0d` `PASS WITH PROCEDURAL DEVIATION` + `d9c92b5` 只读恢复）及非 `main` `efea3bf` 单向实测分项保留；PR #26 CI `51545955447` Windows/Linux/审计通过、macOS ARM64 取消仅单次豁免（原生仍缺）。E1 受管恢复按决策 A 保持关闭，Phase 2–5 未批准。见[阶段记录](docs/phase-1e.md)与[路线修订稿](docs/product-roadmap.md) |

#### Phase 1B.1 收尾与未关闭风险

Astra 最终复核覆盖 `fd14b7a → 5d0f8e8`。Phase 1C.1 修复其记录的混合端点状态。可辨认的不兼容控制协议主版本会拒绝启动并保留原文件，即使其他字段已损坏。见[复核原文](docs/phase-1b-hardening-review.md)与[回归记录](docs/phase-1c1.md)。

M1b 完整路径 TOCTOU、真实官方客户端取消、断电恢复及其他未验文件系统组合仍未验证；不得将原生 CI、进程强杀、合成对端取消或路径转换当作这些风险已解决的证据。接入真实数据前遵守[安全准入契约](docs/security.md#phase-1c-准入契约)。

#### Phase 1C.1 · Identity & Authorization

- 先实现受控管理员注册项目与工作区，区分服务端生成的 project_id、workspace_id、principal_id、agent_id、session_id；路径、Git remote、cwd、外部会话 ID 不授予权限。显式关联多工作区、Worktree 与 WSL2 路径；在三平台验证规范化、重复与冲突。
- 管理凭据与普通 Agent 凭据分离；Agent 凭据可受控签发、撤销及失效，验证记录不得保存可直接认证的明文；交付与保存符合 ADR-006，不在 argv、日志、端点文件或 Git 中泄露。薄桥不得回退至管理员凭据。
- HTTP 与 stdio 共用服务端授权入口：认证 principal_id → 项目 grant → scope → 目标 project_id；未认证 401，已认证越权 403，避免项目存在性泄露。普通 Agent 不得关闭 Daemon、创建项目、修改授权、轮换其他凭据或 Purge。普通凭据撤销不应停止 Daemon；管理凭据撤销保持 1B.1 契约。明确在途请求及重启后的失效语义，同一 OS 用户的逻辑授权不等于 OS 级隔离。
- 通过 StorageWorker 的版本化迁移建立最小项目、工作区、主体、凭据验证、授权及脱敏审计模型，保留外键、唯一性、备份身份与迁移兼容检查。仅开放验证授权所需的受控最小接口；不实现记忆 CRUD 或检索。
- 门禁：两个合成项目 A/B、不同 Agent 主体、管理员、读/写 scope、无授权及撤销凭据的正负向测试；验证伪造身份/路径、跨项目访问、管理接口、重连缓存、重启、并发撤销以及 HTTP/stdio 一致性。保持旧数据库迁移与全部前置回归通过；三平台原生 CI、Storage 独立构建及依赖审计通过，交付 `docs/phase-1c1.md` 并独立复核。

#### Phase 1C.2 · Memory Transactions

- 在已验收授权入口下实现记忆 CRUD、服务端 memory_id、单调 revision、历史修订及最小审计；记忆内容始终为不可信数据，记录来源与验证状态，不自动认可 Agent 自述。
- 每个写入在单一 SQLite 事务内完成权限校验所需的一致性控制、expected_revision CAS、内容/修订、必要索引一致性、审计及幂等回执；检索索引若尚未启用，明确迁移与构建门禁，不暴露部分实现的查询。幂等键包含项目、主体、操作与键，记录请求摘要和有效期；同键同参返回原结果，同键异参冲突。
- 已发送后断连、超时或取消的结果可能未知；调用者显式查询或使用同一键重试，传输层不自动重放。已提交事务不因取消而伪造回滚。
- 门禁：原子 CAS 竞争仅一方成功、幂等重试、异参冲突、权限变化与写入竞态、故障回滚、提交后断连与重启恢复，覆盖所有写入入口。三平台 CI、独立构建及审计通过；交付 `docs/phase-1c2.md`，独立复核后进入 1C.3。

#### Phase 1C.3 · Retrieval & Memory Lifecycle

- 按 ADR-003 实现 FTS5 trigram 主索引与参数化转义短词精确子串回退；在查询和候选集合中强制限定授权项目、有效状态、执行时间、并发、结果数和上下文预算。索引维护与记忆变更保持事务一致性。
- 来源与验证状态独立，验证由授权及实际证据支持；项目上下文和手动 checkpoint 提供给 1D，自动 Hook 留至 Phase 2。
- 明确归档、软删除、修订历史和管理级 Purge 的不同语义；Purge 只允许本机管理员明确确认，事务内清除正文、修订、索引和内部副本，保留无正文的脱敏 tombstone。旧备份恢复可能重新带回内容；不得承诺擦除外部备份或物理介质。真实恢复仍受独立准入限制。
- 门禁：六类语料检索回归、短词转义、跨项目/状态隔离、预算与负向注入、索引重建、归档/删除/Purge 及合成数据备份恢复一致性。三平台 CI、独立构建及审计通过；交付 `docs/phase-1c3.md`，独立复核后进入 1D。

#### Phase 1D / 1E · 集成与自举门禁

1D 使用官方 Codex 与 Antigravity 实际版本、独立普通 Agent 凭据和隔离合成项目完成第 11.2 节闭环，记录 OS、客户端形态、传输、授权、取消及重启结果。未实测 App/CLI/OS 组合保持 unknown。1E 进行最终安全与事务复核，核查真实数据目录及完整路径 TOCTOU、断电恢复、备份恢复和删除治理等剩余风险；真实数据接入由负责人另行明确批准，之后才允许用真实项目记忆自举。若任何门禁仍不满足，维持合成数据模式。Phase 2–5 不提前实现。

##### Phase 1D 限定范围收尾

2026-12-08 路线更新：负责人已接受 [终审报告](docs/phase-1d-final-review.md) 的限定验收建议。原基线 `caaac3b` 与审查头 `0a5314a05cd6bbc51d178fc0e9d66f7f2870f3e7` 以双亲合并 `bf8d902997d3509a10e02537bdf9efd49fd1ab2b` 保留历史；合并树与被审分支一致。[阶段 CI 47816307616](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47816307616) 对 `e7f1b13` 验证 Windows 81、Linux 80、macOS 80 项 Rust 测试、轨迹测试与依赖审计；桌面记录点 `973268c`，证据归档 `edd0706`，终审头仅新增报告。[合并 CI 47828082479](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47828082479) 首次 macOS 作业取消，第二次运行 Windows（147185133736）、Linux（147185133223）、macOS（147185131983）及依赖审计（147185170025）均 PASS。无需重复官方模型交接测试；其余阶段文档由收尾任务核对更新。

- 已验收：Windows 双 CLI 与双 Desktop App 的合成交接主流程、独立普通 Agent 凭据、项目授权、Git checkpoint、CAS 冲突及意图协调、重启回读、人工拒绝探针、隔离夹具撤权及停机。CLI 结构化轨迹和桌面人工观察/独立回读证据等级不同。
- 负责人接受延期：Linux/macOS 官方 CLI/App 实机兼容性、App Stop、同会话重连、厂商真实丢回执及派发后取消（含未实测的 Codex 确定性取消）、完整 Desktop 逐调用轨迹及未实测插件包装加载组合。保持 NOT RUN / PARTIAL；三平台核心 CI 不等于三平台官方客户端实测。
- 第 11.2 节保留原定验收口径。恶意路径、不可信记忆、合成备份恢复及异常终止沿用已有充分核心层证据，剩余缺口纳入 1E；不宣称完整原定 1D 已全部通过。

##### Phase 1E · 执行范围、组织及基线（2026-12-08 批准）

负责人批准在隔离合成环境开展安全加固、恢复机制开发及独立验收。E1–E4 是执行批次，不增加永久阶段编号。真实记忆数据、用户既有历史快照实际恢复、线上恢复及真实项目自举继续 NO-GO；不得提前实施 Phase 2–5。

- 从实际已验收 main 建立独立分支 `codex/phase-1e-security-acceptance`；开工先核对远端、worktree、既有变更与 CI。补齐 PLAN、README、兼容矩阵和阶段记录中尚未完成的 1D 收尾，保留原始报告与脱敏证据；不在 main 开发 1E。
- 墨菲斯（Dots）协调；Astra High Developer 负责设计、实现、测试、提交，独立 Astra High Reviewer 负责关键设计审查、缺陷复现和增量复核。Developer 是开发分支唯一生产代码写入者，Reviewer 使用独立 checkout/worktree 或固定 SHA，不审自己的代码。常规可逆决策和批准范围内修复可自主进行，最多三轮自动修复及增量复核；重大架构争议、实质性权限扩张或多轮仍未解决的阻塞交负责人，其余独立任务继续。
- 云端优先复用既有开发环境。需要 Windows 本机、Arch WSL2、钥匙串或 GUI 专项时，负责人允许在其 ASUS TUF 的 Codex 中新建 GPT-6.2 Sol 线程执行相应合成测试；仅给必要权限和隔离夹具，不操作真实数据目录。本机辅助测试不成为第二个并行生产代码写入者。其他不可用平台集中准备最小复测步骤；无法实测如实记录，不冻结无关任务。
- 完整阅读 PLAN、AGENTS、相关 ADR、security、compatibility 和 1B.1–1D 实施/独立报告，尤其 `phase-1b-hardening-review.md`、`phase-1c1-review.md`、`phase-1c2-review.md`、`phase-1c3-hardening-review.md`、`phase-1c3-final-review.md`、`phase-1d-final-review.md`。
- 建立 `docs/phase-1e-risk-register.md`，逐项追踪来源、实际影响、既有证据、缺口、处理方案、平台、验收条件和状态；区分真实数据阻塞、旧快照/线上恢复阻塞、特定环境阻塞、合成开发非阻塞及可延期兼容事项。优先复用充分证据，不重复完整历史审查。

##### E1 · 备份防回退与恢复安全（最高优先级）

- 核查既有备份/恢复、迁移、凭据、tombstone 与写入代次；同版本旧 SQLite 快照可能带回已撤销凭据、旧 grant、已 Purge 正文与修订、旧写入代次、幂等回执及时间状态。
- 设计记忆业务恢复与当前安全状态的明确边界；必要的删除/恢复账本独立于被恢复快照。恢复后旧凭据统一失效并受控重签，旧授权不得未经管理员确认自动恢复；已清除记忆不得重新进入可访问状态。处理时间下界、写入代次、未决请求与幂等记录，禁止自动重放或将未知提交视作未提交。
- 明确可信状态位置、生命周期、完整性和崩溃一致性；防止跨项目/实例混淆；验证预检、隔离验证、切换、失败回滚及重复恢复。若数据库、独立账本与全部外部可信状态同时回退或丢失，不承诺凭空识别回退，应隔离/拒绝或要求明确管理员处置。不以删除旧回执或重建全部状态冒充完整防回退。
- 重大持久化调整先经 Reviewer 检查设计与 ADR 影响；超授权重大取舍交负责人。只用新建合成数据库及专门生成的合成备份测试，不使用真实数据或用户既有历史快照。

##### E2 · 路径、文件系统及凭据边界

- 补齐 1B.1 M1b：数据、运行时、备份/恢复目录完整祖先链绑定；检查后打开竞态、Unix symlink、Windows junction/reparse point、文件及目录替换、对象身份、创建/打开/移动/替换/删除、工作区别名及陈旧路径登记。优先采用 OS 句柄/描述符绑定方案，平台差异集中于 PAL；不得将 canonicalize、单次 symlink_metadata 或字符串前缀当作完整 TOCTOU 防护。明确可信本机目录与支持文件系统，不安全组合保守拒绝。
- 普通 Agent 的 Windows Credential Manager、macOS Keychain、Linux Secret Service 与受保护文件后端专项：签发、读取、轮换、撤销、退出、部分失败与无管理员回退。云端不可用则准备复测，本机可委派 TUF Codex Sol。CI 编译不等于系统钥匙串实测；同一 OS 用户的逻辑授权不等于 OS 级进程隔离。

##### E3 · 数据完整性、资源及异常行为

- 异常终止：复用既有事务/进程测试，补足 COMMIT 前后、回执生成前后、恢复切换中断、独立安全账本/元数据失败、重启后正文/修订/索引/审计/回执一致性及未知结果只读对账。使用确定性故障注入、隔离进程；区分进程强杀、模拟 I/O、VM 断电、实际物理断电，不擅自关闭或损害负责人电脑。
- 检索隔离：评估共享 FTS5 BM25 统计与耗时的跨项目影响、项目级排名或最小隔离方案，验证诱饵、排序、分页、短词、资源与索引事务。内容隔离不等于统计/时间隔离；按威胁模型明确保证，不追求不可验证的绝对零泄露。
- 不可信记忆：正文、路径、链接与证据引用只作为数据，不自动执行、解释指令、跟随引用或外发；保持来源/验证状态和项目授权。无害合成注入测试，区分服务端强制边界与客户端提示/Skill 的非强制引导，不承诺完全消除模型提示词注入。
- 资源与删除：评估项目、主体、正文、修订、审计、回执、索引及数据库增长预算；大型 Purge、WAL BUSY、超时、重启后继续维护、删除防重放。达到限制时明确拒绝或提供受控维护，不静默删除历史。区分逻辑删除、受控文件字节验证、外部备份及 SSD 物理擦除。

##### E4 · 最终安全验收与自举准备

- 独立 Reviewer 以风险清单和具体 SHA/测试证据汇总关闭状态；分别给出 1E 合成实现验收、1E 合并、Windows 受控真实数据试用、其他平台真实试用、旧快照恢复和线上恢复的 GO / CONDITIONAL GO / NO-GO 建议。某一项通过不代表其他项通过，延期事项对拟支持环境的影响须明示。
- 首次自举仅做方案与合成演练：独立受保护目录、最小项目授权、Codex/Antigravity 独立普通凭据、手动 checkpoint 与显式读写、不可信记忆、备份及故障退出；记录 Token 消耗和人工交接成本作对照基线。未经负责人另行批准，不向记忆库写入真实 Mnemosyne 开发记忆、历史报告正文、聊天记录或私人项目内容。

##### E4 · 固定提交独立终审结论

对 `7ece556`，[独立终审](docs/phase-1e-final-review.md#1-七项独立建议)与标准 CI 分别记录审核和运行证据。以下为建议及门禁，不代替负责人授权：

| 事项 | 结论与边界 |
|---|---|
| 1E 合成实现 | **CONDITIONAL GO / PARTIAL**；仅限定合成加固。A 不变，实际受管恢复保持关闭。 |
| 1E 合并 | **CONDITIONAL GO（建议）**；同一审查源码或仅文档增量，经负责人另行批准才可合并；尚未执行。 |
| Windows 受控真实试用 | **NO-GO**；新目录的实际 NTFS 根、祖先、普通运行对象连续性和拟用凭据后端故障证据尚缺。 |
| Linux/macOS 受控真实试用 | **各自 NO-GO**；分别验证目标文件系统/路径及拟用后端，不能沿用 CI 或 Windows 的实际 keyring 证据。 |
| 历史快照实际恢复 | **NO-GO**；无符合当前受信见证的历史恢复授权或可用运行入口。 |
| 线上恢复 | **NO-GO**；尚无 SQLite 主库、WAL、SHM 与锁的运行时对象绑定。 |
| 首次真实项目自举 | **NO-GO**；仅完成历史无模型合成演练和操作准备，不导入真实项目或历史数据。 |

[新目录普通试用的后续门槛](docs/phase-1e-final-review.md#4-受控新目录的后续门槛不要求先开启-e1)不要求先开启 E1，也不代表消除完整路径 TOCTOU。真实接入和后续阶段仍须分别批准。

##### 1E 后续主线推进与首次 Windows 受控真实试用（2026-12-08～2026-12-09）

- **主线合并基线**：负责人批准后，限定合成安全加固合并至 `main`（`308d789`，[CI 48005649839](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48005649839) 4/4 PASS）；随后普通 Agent 凭据签发对账（SQLite v12，见[对账说明](docs/windows-credential-reconciliation.md)）合并至 `main`（`0927352dfb9636dbd8a5330cfb18fa9805926c85`，[CI 48025480964](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48025480964) 4/4 PASS）。
- **首次 Windows 单项目受控真实试用（CONDITIONAL SCOPE PASS）**：2026-12-09 在 `main` @ `0927352`（0 Rust 生产代码变更，二进制 SHA-256 `a0452d73...`）上使用冻结的 `1.2.0-r6` 试用助手完成受控真实试用（`r6` 助手由负责人接受有限风险后通过 Developer 定向验证 `7/7 PASS` 并冻结，**未获得新的 Astra 独立验收**，且不合并入主线）。
  - 首次尝试（Attempt 1）因 Antigravity `run_command` 的 Windows Job Object 子进程回收约束（`HOST-WIN-JOB-OBJECT-01`）在 `Start` 命令退出时终止 Daemon 与 Watchdog 而中断；写入前检查拦截，**未发生业务记忆写入**，残留的 3 个 `os-keyring` 凭据随后在负责人授权下全部精确核销（`CredReadW = 1168`）并确认停机、无残留进程。
  - 第二次尝试（Attempt 2）采用单条连续 PowerShell 会话执行，在 `10.755s` 内顺序完成启动、单条非敏感真实记忆写入、单关键词检索、手动 checkpoint、独立只读身份接收回读、预算与只读对账、停机及全部 3 个凭据核销（`CredReadW = 1168`），确认无残留进程。脱敏详情与结构化证据见[受控真实试用报告](docs/phase-1e-controlled-real-trial.md)与[结构化脱敏证据](docs/evidence/phase-1e-controlled-real-trial-evidence.sanitized.json)。
- **宿主约束与明确边界**：`HOST-WIN-JOB-OBJECT-01` 表明 Windows 下工具子 shell 无法承载跨命令常驻 Daemon，后续常驻服务与原生桌面客户端集成须由独立宿主终端、官方受控启动入口或经审定的服务管理方式承载，不绕过宿主 Job Object 隔离。本轮通过的是**无模型 MCP 协议层真实数据试用**，**不等同于**厂商客户端原生真实数据接入或正式自举；Phase 1D/1E 原有 `PARTIAL` 项与剩余风险全部保留，正式恢复、旧快照恢复、线上恢复、长期无人值守、正式自举及 Phase 2 继续保持原有准入限制（NO-GO / 未批准）。

##### 1E Windows Antigravity 官方 App 原生合成预检与首次受控原生真实记忆试用（2026-12-10）

- **固定基线**：`main` @ `d968b36fe167297ee3f2a6ae5e531bbbdd76008f`（包含 `serde/serde_core/serde_derive 1.0.229 -> 1.0.230` 最小锁文件维护与昨日试用文档同步，[CI 48468073718](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48468073718) 4/4 PASS；实测 `mnemosyne.exe` SHA-256 `388a3293...`，0 生产代码修改、0 全局 MCP 配置修改）。三轮实测均由负责人在 Antigravity 外部独立 Windows PowerShell 终端托管 Daemon，完整验证绕开 `HOST-WIN-JOB-OBJECT-01` 的受控启停路径。
- **两轮原生合成预检（Antigravity App `2.39.0.0`）**：
  - Round 1（PARTIAL）：Writer 在 `Request Review` 逐次人工审批下写入并通过服务端回读后撤权；Reader 阶段因同窗口共用插件/服务名 `mnem_mem` 导致 `language_server.exe` 复用已撤权的 Writer stdio 桥，叠加 `<780s` 凭据到期而失败。15 分钟硬截止立即停机核销（5/5 `CredReadW=1168`），并实证发现工作区 `.gitignore` 忽略 `.agents/` 阻碍插件发现以及移除工作区后桥进程残留行为（登记为 `HOST-AGY-APP-239-MCP-01`）。
  - Round 2（PASS，约 8.5 分钟）：为 Writer/Reader 分别采用严格 kebab-case 独立插件与服务键（`mnem-w`/`mem-w` vs `mnem-r`/`mem-r`）且不忽略 `.agents/`；进程表确认 `ws-reader-2` 拉起独立新 stdio 桥进程并仅凭 MCP 盲读恢复合成内容与同一 Daemon 实例，停机核销 3/3 `CredReadW=1168`、0 残留进程。
- **首次受控原生真实记忆试用（CONDITIONAL SCOPE PASS，约 7 分钟）**：复用同一流程与独立 `mnem-rw`/`mnem-rr` 插件，经负责人确认 1 条非敏感经验记忆并逐次 `Request Review` 审批写入（`444` B，服务端 SHA-256 精确匹配）与绑定 `d968b36` 的 checkpoint 后撤销 Writer；独立 Reader 新桥进程盲读同一 Daemon（`26c15b15-...`），仅凭 MCP 读回并经中文 FTS 检索命中 `1/1`，完整恢复关键约束与 `agent_report`/`unverified` 来源；外部终端核验原实例停机并清理空闲桥进程，确认 WAL `1.21 MiB`、数据+运行 `1.25 MiB`、3/3 `CredReadW=1168`、0 残留进程。脱敏详情见[原生真实试用报告](docs/phase-1e-native-real-trial.md)与[结构化脱敏证据](docs/evidence/phase-1e-native-real-trial-windows.sanitized.json)。
- 当轮证据覆盖 Windows Antigravity App。E1/E2/E3/1D 的既有缺口、长期托管与更广的客户端覆盖继续登记。后续 Codex 证据见下节。

##### 1E Windows Codex App 合成预检与跨厂商原生真实单向交接（2026-12-10）

- **Codex App 合成预检限定范围 PASS**。在 `1f023c1` 验证项目 TOML、拒绝后零记录、逐次批准写入、撤权后独立只读恢复及安全清场。App 对新工作区的用户信任确认会写入用户级配置。只读审批点击未独立确认。[脱敏预检报告](docs/phase-1e-codex-native-precheck.md)
- **首次 Windows 原生真实交接限定范围 PASS**。负责人批准单条经验及检查点进入双方模型上下文。Codex App `26.1201.5006.0` 经逐次审批写入，同一外部终端托管服务上先撤回写权，再由 Antigravity App `2.39.0.0` 的新会话逐次审批只读接收。正文、来源、Git SHA、两条检索结果及三套凭据清理已核对。实际方向仅为 Codex → Antigravity。Codex 用户级配置摘要差异的具体字段和来源未确认。[脱敏交接报告](docs/phase-1e-cross-vendor-handoff.md)
- Phase 1D/1E 整体仍为 PARTIAL。Antigravity → Codex 原生真实交接、其他平台真实试用、有限自举、正式自举、长期无人值守、恢复及 Phase 2 维持原有门禁。

##### 1E Windows 合成持久化跨启动与隔夜只读验证（2026-12-10～2026-12-11）

- **限定范围 PASS（合成数据、正常停机）**。复用 `d968b36` 构建的固定 Windows 二进制（SHA-256 `388a3293...`，Stage 1/2 对应 `1f023c1`，Stage 3 对应 `main` @ `a2b717c`，0 生产代码与 `Cargo.lock` 改动），在外部独立 PowerShell 托管与同一受保护私有 NTFS 持久化目录上顺序完成三阶段验证：Stage 1 写入 1 条合成 `experience` 记忆与 1 条 `working` checkpoint 后撤权停机；Stage 2 停机 `37.02s` 后原位启动新实例，确认旧写方凭据被拒、独立只读盲读恢复精确一致且只读负向写未落库；Stage 3 经 **`26.46` 小时（`95,258.48s`）**跨日正常停机后，未新建库、未恢复快照、零业务写入，由第三代独立实例、新短期 `os-keyring` 只读凭据（`< 780s`）与全新 Antigravity `2.39.0` 会话（独立插件 `mnem-po` / `mem-po`、`Request Review` 逐次审批）完整盲读恢复全部 2 条记录、正文与校验值、写方来源与检索命中。停机后 `mode=ro&immutable=1` 复核业务表零篡改、4/4 Windows 凭据槽 `CredReadW = 1168`、残留空闲测试桥已精确清理、0 存活进程。详见[持久化验证报告](docs/phase-1e-persistence-verification.md)与[脱敏证据 JSON](docs/evidence/phase-1e-persistence-verification-windows.sanitized.json)。
- **边界维持不变**：本结果仅验证 Windows 正常停机后的本地合成持久化读回，**不代表**异常断电恢复、正式受管恢复（决策 A 关闭）、Linux/macOS 真实验证、有限自举（待负责人单独批准）或正式自举通过；整体 Phase 1D/1E 维持 PARTIAL。

##### 1E Windows 首次有限真实自举与需求候选（2026-12-11）

- **结论：`PASS WITH PROCEDURAL DEVIATION`**。在 `main` @ `91acc0d844e59cb987306d388a223aca4bbdf4e2`（CI Run `48748813978` 4/4 PASS；复用 `d968b36` 固定二进制 SHA-256 `388a3293...`，0 代码与依赖改动）上，经负责人批准新建独立受保护私有 NTFS 持久化真实目录，登记 Mnemosyne 项目与正式仓库工作区，经外部独立 PowerShell 托管 Daemon（存活约 `5.9` 分钟）写入 1 条经负责人预先确认的非敏感项目基线记忆（`2,093 B < 4 KiB`）与 1 个手动 checkpoint（`1,126 B`，绑定 `91acc0d`）。独立只读回读与停机后 `immutable` SQLite 核验确认正文与标题 SHA-256 100% 一致、中文 FTS5 命中准确、3/3 凭据槽 `CredReadW = 1168`、`shutdown.json` `failures = []`、释放空闲测试桥后 `0` 存活进程，真实持久化库（`356,352 B`，SHA-256 `836c769b...`）原位保留。
- **如实登记的流程偏离与未测项**：Antigravity 写入会话实际在 **Turbo** 模式下执行，未切换回原定的 `Request Review` 逐次人工审批，**不按完全符合原审批要求记账**；从本次保留的真实库进行跨停机后新会话只读恢复为 **`NOT RUN`**，留待下次实际开发任务单独授权执行。
- **后续需求候选（未批准实施，不改既有 ADR）**：基于本轮耗时与人工跨 3 窗口切窗痛点，整理了三项候选需求方向——服务端写入授权与硬性预算护栏、正式项目工作区低摩擦接入及 stdio 桥生命周期、安全的服务按需启动与托管机制，详见[首次有限真实自举报告](docs/phase-1e-limited-bootstrap.md)与[脱敏证据 JSON](docs/evidence/phase-1e-limited-bootstrap-windows.sanitized.json)。Phase 1D/1E 整体仍为 PARTIAL，Phase 2 与正式自举维持原有门禁。

##### 1E Windows 首次真实自举库跨停机只读恢复（2026-12-11）

- **结论：限定范围 `PASS`（不覆盖首次写入阶段的 `PASS WITH PROCEDURAL DEVIATION`）**。在 `main` @ `d9c92b5378e02d0a1befa52728c2f81ffa7e9c22`（复用 `d968b36` 固定二进制 SHA-256 `388a3293...`，0 代码/依赖/ADR/全局配置改动）上，正常停机 **`29 分 27.88 秒`（`1,767.88s`）**后原位复用首次真实自举保留库（不新建库、不导入快照、不执行受管恢复），由外部独立 PowerShell 启动新实例（`boot_seq = 2`、`recovered_stale_instance = null`，总运行 `9m 10.68s`），经新独立短期只读凭据（`TTL = 680s`，硬失效 `+756.09s < 780s`）与隔离插件 `mnem-bsr` / `mem-bsr`，在全新 Antigravity App `2.39.0` 会话中**全程 `Request Review` 逐次人工审批**完成盲读恢复（0 写入、0 本地仓库读取；未授权 UUID 被正确返回 `HTTP 403`）。停机后 `mode=ro&immutable=1` 核验确认全部业务记录表零变动、2 条历史记录标题/正文 SHA-256 与历史 `git_sha = 91acc0d` 100% 逐字节不变，同时如实记录 `daemon_lifecycle_ledger` 与身份审计表的正常元数据更新（`mnemosyne.db` 保持 `356,352 B`，文件摘要正常演进为 `b5b7f59e...`）；全部凭据槽 `CredEnumerateW = 0 (1168)`、`shutdown.json` `failures = []`、精确释放 `HOST-AGY-APP-239-MCP-01` 残留空闲只读桥后 `0` 存活进程。
- **第四项实际使用痛点（`REQ-CAND-04`，Phase 1D/1E 后续集成设计候选）**：盲读过程实证暴露纯 MCP 协议面缺少 `project_id` 发现机制（`daemon_health` 不返回项目 ID 且 MCP Resources 为空），零上下文新会话需由操作者额外提供 `project_id` UUID 后方可在 `19s` 内完成盲读。已将其登记为第四项实际使用痛点作为后续集成设计候选，**不自行确定具体实现、不修改既有 ADR**。详见[真实库跨停机只读恢复报告](docs/phase-1e-real-db-readonly-recovery.md)与[脱敏证据 JSON](docs/evidence/phase-1e-real-db-readonly-recovery-windows.sanitized.json)。整体 Phase 1D/1E 仍为 PARTIAL，开放真实写入、异常断电、受管恢复（决策 A 关闭）、正式自举及 Phase 2 维持原有门禁。

##### 1D/1E D 批 · Windows 双官方 App 合成交接（2026-12-13）

负责人接受 [D 批限定 GO](docs/phase-1de-d-windows-local-acceptance.md)。在 `926ab4a` 上组合验证授权项目发现、显式配置交付、两张独立写入许可证与跨厂商盲读。两次恢复均无需人工提供项目 UUID 或业务内容。四个独立工作区之间切换身份，同一目录热切换未验收。操作成本列入[后续管理设计输入](docs/phase-1e-risk-register.md#d-批交接与管理成本)。

整体仍为 **PARTIAL**（2026-12-13 D 批当时尚未进入 E 批；后续 E.1–E.3d 交付与验收见下节，正式恢复决策 A 与 Phase 2 门禁至今不变）。

##### 1D/1E E.1–E.3d · 受控日常运维与同库双读者（2026-12-14～2026-12-26）

- **已合入的合成交付范围**（均限受信本机管理员、私有隔离合成环境与显式确认，未修改恢复决策 A）：
  - **E.1a / E.1b**：`status --summary`、`stop --expect-instance`、端点发布锁与 `start --checked`（含配置移除后重启复核及 Windows 显式句柄清单），见[启动合同](docs/phase-1de-e1b-checked-start.md)与[重启定向验证](docs/phase-1de-e1-restart-validation.md)。
  - **E.2**：`overview --stdin`（`POST /control/v1/overview`、`overview_v1`、单目标只读观测与非撤销 `os_keyring` 发布锁扩展），见[集中只读状态记录](docs/phase-1de-e2-overview.md)。
  - **E.3a / E.3b（含未决启动对账）**：`daily remember / status / park / parked / resume / reconcile`，落地 PREPARED→ACTIVATE 门禁、`parked-v1.json` / `resume-pending-v1.json` 与 `offline_progressed` 保守阻断，见[E.3a](docs/phase-1de-e3a-daily.md)、[b-1](docs/phase-1de-e3b-b1-park.md)、[b-2](docs/phase-1de-e3b-b2-resume.md)与[未决对账验收](docs/phase-1de-pending-validation.md)。
  - **E.3c**：[ADR-011](docs/adr/011-readonly-credential-lifecycle.md)（Proposed），升级 SQLite `v14` 与控制协议 `1.5`，新增 `scoped_reader`、`identity_open_by_expiry` 部分索引（解耦历史 32 行计数限制）、在线/停机显式换证与显式 `v13→v14` 升级路径，见[E.3c 合成验收](docs/phase-1de-e3c-synthetic-acceptance.md)。
  - **E.3d（PR #26，`139be00` → 合并 `fd18bcf`）**：[ADR-012](docs/adr/012-shared-readers.md)（Proposed），沿用 SQLite `v14` / 控制 `1.5` / 端点 `2` 与既有 MCP 工具集，落地同一普通 Git 根双只读成员管理（v2 档案与总收据、`/control/v1/daily-readers`、`/control/v1/daily-readers/manage`、`daily add/remove/reissue --client`、`daily resume --reissue --client` 与 `mcp --managed-client`）。
- **E.3d 证据分级与 PR #26 CI**：
  - [合成验收矩阵](docs/phase-1de-e3d-synthetic-acceptance.md)（2026-12-24，Windows 隔离合成 `file`）提供 288 项工作区测试、双端 11/11 及 A1–A14 协议/并发双桥/对账证据；[Windows 双端 Desktop 人工验收](docs/phase-1de-e3d-desktop-windows.md)（2026-12-25，`fd18bcf`，Codex Desktop `26.1218.6710.0` + Antigravity Desktop `2.43.0.0`）三项场景（盲读、人工拒绝 `memory_list`、拒绝后批准 `project_context`）PASS，并实测记录关闭工作区后 Codex stdio 桥残留与空目录句柄占用；两者证据等级严格区分，均不覆盖真实数据、OS 钥匙串、非 Windows 平台或写入能力。
  - PR #26 远端 CI [Run 51545955447](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51545955447)（头 `139be00`）整体 `failure`：Windows / Linux / 审计 `success`，macOS ARM64 因 runner 容量不足 `cancelled`；负责人仅给予单次豁免，原生 macOS ARM64 验证仍缺。
- **非 `main` 历史实测独立记账（`efea3bf`，2026-12-14）**：经核验，不在 `main` 的本地历史提交 `efea3bf` 记录了 E.1 期间在 `v13/1.4` 受保护新库、独立前台 `os-keyring` 下，经两个独立空白 Git 根完成的单向受控真实交接（已撤权撤凭、无活动配置、**非** `daily` 交接），与 2026-12-11 的首次有限真实自举库（v12）分开记账。
- **后续方向**：整体 Phase 1D/1E 仍为 **PARTIAL**，决策 A 保持关闭，Phase 2–5 未批准。下一阶段以“同一真实项目双 Desktop 独立只读实际使用”为第一优先，详见[产品路线修订稿](docs/product-roadmap.md)、[有限只读真实试用方案](docs/limited-readonly-trial.md)、[记忆与协作机制调研](docs/memory-collaboration-research.md)与[下一阶段开发任务](docs/next-developer-tasks.md)。

##### 1E 验证、交付与停止条件

每批核对旧证据和缺口、建立必要合成负例、最小实现、针对性回归、固定提交独立审查及增量修复。保持 Windows x86_64、Linux x86_64、macOS ARM64 原生 CI、Storage 单包、Clippy、cargo-deny 和 cargo-audit；不为绿灯削弱测试，不以协议测试冒充真实厂商行为。仅按负责人当次明确授权，在既有 Mnemosyne 仓库和指定开发分支正常提交/非强制推送、使用标准 CI 和隔离合成测试。负责人已单独批准公开**此仓库**；不授权创建其他公开仓库、公开镜像或未经批准的外发。禁止强制推送、改防火墙/扩大监听、读取厂商私有认证或会话、额外付费服务和修改用户实际数据目录。

交付 `docs/phase-1e-risk-register.md`、`docs/phase-1e.md`、`docs/phase-1e-final-review.md`；必要时追加 ADR，更新威胁模型、兼容矩阵及阶段状态。记录实际主线/开发 SHA、逐项风险状态、CI Run/Job ID、被测 SHA、PASS / FAIL / PARTIAL / NOT RUN / DEFERRED、环境专项、各独立准入建议及自举准备。达到独立验收门禁即停止；不得自行合并 1E、开放真实数据或进入 Phase 2。

每个子阶段默认单独审批、独立提交、三平台 CI 与依赖审计；开发模型可按额度与任务难度更换，以仓库文档和证据交接，不依赖特定聊天历史。禁止未授权扩展、强制推送或为了绿灯弱化测试。

### 11.1 Phase 0 决策记录（ADR）

完整决策与状态总表见 [docs/adr/README.md](docs/adr/README.md)：

- ADR-001：平台矩阵、最低 OS/工具链、原生 runner、分发边界。
- ADR-002：单 Daemon、传输、stdio 代理、认证、WSL 互操作。
- ADR-003：SQLite 驱动、迁移、备份、FTS5 中文/代码检索策略。
- ADR-004：记忆身份、项目范围、修订、验证和删除模型。
- ADR-005：官方插件/Hook/Adapter 的能力矩阵与降级。
- ADR-006：安全威胁模型、凭据、日志、路径/工作区权限。
- ADR-007：依赖许可、Rust MSRV、发布签名与更新策略。

ADR 格式：背景、约束、候选、决定、后果、验证、状态（proposed/accepted/superseded），重大修改追加新 ADR，不暗中改写已定决策。

### 11.2 MVP 端到端验收脚本（人工 + 可自动化部分）

1. 在独立临时 Git 仓库注册项目 A，启动唯一 Daemon；创建隔离项目 B。
2. Codex 官方客户端连接 MCP，写入项目 A 的唯一测试记忆与 checkpoint（包含 Git SHA、已完成项、未完成项）。
3. 关闭 Codex 或新开会话；AGY 官方客户端读取项目 A 并检查来源，追加一条测试结果。
4. 重启 Daemon；Codex 新会话检索 AGY 写入内容并恢复正确下一步。两边使用同一数据目录对应的服务，不导入聊天原文。
5. 两个客户端同时基于同一修订更新，验证一个成功、另一个收到冲突；重试后两条意图均可追溯。
6. 无授权客户端请求记忆、项目 A 的客户端查询 B、恶意路径及注入式记忆均不能导致越权或命令执行。
7. 在备份后执行清理/恢复测试；模拟非正常终止，核对数据库一致性。
8. Windows x64、Linux x64、macOS ARM64 分别跑自动化测试和兼容客户端 smoke test；真实 App 登录依赖人工或授权环境，不在公共 CI 上传用户凭据。

### 11.3 测试策略

- 单元：领域校验、记忆修订、授权、检索排序、状态转换、能力降级。
- 集成：临时 SQLite、迁移前后兼容、并发写入、启动单例、HTTP/stdio 契约、断线与重启、备份恢复。
- 契约：MCP schema、错误码、协议版本、外部 Adapter 使用 fake transport；测试夹具脱敏，不录入真实账户信息。
- 平台：路径/编码/进程树/锁/权限/安装；CI 原生矩阵。跨编译仅作为额外信号。
- E2E：真实 Codex/AGY 以明确版本、系统、客户端形态、认证和传输记录在 `docs/compatibility.md`；没测就标 unknown。
- 性能：以固定数量记忆与并发客户端记录查询延迟、内存和 DB 大小；Phase 0/1 建立实测基线再设预算，不虚构性能数字。

## 12. 主要风险及对应策略

| 风险 | 策略 |
|---|---|
| 官方协议或插件格式变化 | 独立 adapter、版本探测、契约测试、固定已验证依赖 |
| 桌面 App 无自动唤醒接口 | 手动交接 Skill / 主动轮询；独立 worker，不假装原会话同步 |
| WSL/macOS/Windows 进程与网络差异 | PAL、原生 CI、分阶段互操作测试 |
| 中文/代码检索效果不足 | 精确匹配、真实测试集，后续混合检索 |
| 共享记忆污染/失效 | 项目隔离、来源与修订、证据、归档、人工清理 |
| 并发写代码或任务无限委派 | worktree、租约与 fencing、权限、深度/重试/并发上限 |
| NPU 跨平台支持不足 | 可选 provider；FTS/CPU 基线，未支持平台不阻塞 |
| 隐私泄露或本地服务被滥用 | 最小授权、无公网默认、数据分类、审计、负向测试 |
| 项目过度膨胀 | Phase Gate；先共享记忆，再扩展；禁止未授权扩 scope |

## 13. 官方资料与待验证清单

以下链接用于实现前核对（资料核对日期：2026-12-06）；并未实际安装或运行 Codex/AGY 客户端。文档支持某能力不代表每个 App/CLI/OS/账户组合均已支持。不要将下面的候选路线写成已通过验收的功能。

- OpenAI [Plugin architecture](https://developers.openai.com/plugins/concepts/plugins)、[Package your plugin](https://developers.openai.com/plugins/build/plugins)、[Build MCP server](https://developers.openai.com/plugins/build/mcp-server)、[Docs MCP](https://developers.openai.com/resources/docs-mcp)、[Codex as a platform](https://developers.openai.com/blog/codex-as-a-platform)、[Codex 源码](https://github.com/openai/codex)。
- Google [Build plugins](https://antigravity.google/docs/build-plugins)、[Rules](https://antigravity.google/docs/rules-workflows/)、[CLI MCP](https://antigravity.google/docs/cli/mcp/)、[Headless](https://antigravity.google/docs/cli/headless/)、[ACP](https://antigravity.google/docs/ide/extensions/acp/)、[CLI reference](https://antigravity.google/docs/cli/reference/)、[Remote Agents](https://antigravity.google/docs/remote-agents?tab=cli)。
- 标准与 SDK：[MCP](https://modelcontextprotocol.io/)、[Rust SDK](https://github.com/modelcontextprotocol/rust-sdk)、[ACP](https://agentclientprotocol.com/)。

Phase 0 必须记录：各官方客户端真实安装与登录、MCP 传输/认证、插件打包路径、Hook 事件和信任机制、App 与 CLI 会话边界、ACP/Headless 的权限和取消行为、厂商当期服务条款及账户限制。禁止逆向内部接口来填补能力缺失。

## 14. 首次开发任务

项目负责人确认此基线后，开发代理只执行 Phase 0：初始化/检查仓库，创建 ADR 草案和兼容性矩阵，确定工具链与平台 runner，搭建能编译测试的最小 Rust Workspace 和 MCP 探针，并提交实测/未测清单。不要先造向量引擎、GUI、Agent 调度器，也不要在还没跑通双方客户端时设计复杂的 Hook 配置。

以上首次开发任务为历史基线。当前状态见本文开头及第 11 节，后续提案见[产品路线修订稿](docs/product-roadmap.md)。

### 2026-12-26 · 本地 P0 准备分支（不变更阶段准入）
历史文件头观察、合成迁移与两个普通 Windows 原生身份的 stdio 只读探针通过限定验收，详见 [P0 本地准备与剩余门禁](docs/p0-readonly-preparation.md)。本次未放行历史库接入、受管原生双端或真实日用。
