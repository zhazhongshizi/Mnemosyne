# 平台与客户端兼容性

历史探针核对日期 2026-12-06；Phase 1E 及 E.1–E.3d 固定增量核对见下文（最新核对 2026-12-26）。遵循 [ADR-001](adr/001-platform.md) 与 [ADR-005](adr/005-adapters.md)：`PASS` / `supported` 仅覆盖该行已取得真实运行证据的系统、客户端形态与精确版本；未经目标环境实测的能力一律保持 `unknown`（测试记录标 `NOT RUN`），严禁根据厂商文档或相似客户端推断“已通过”。

## 平台矩阵

Phase 1B.1 的 Windows、Linux、macOS 原生检查和 Windows + Arch Linux WSL2 证据见 [Phase 1B.1 验收记录](phase-1b-hardening.md#验证结果)。以下行保留既有阶段基线；窗口期之后的厂商实测见 Phase 1D 小节，最新核心 CI 见 Phase 1E 小节。

Phase 1C.1 原生身份检查、路径映射与 Agent 传输结果单列于[本阶段验收记录](phase-1c1.md#验证)。官方客户端用普通 Agent 凭据接入保持 `unknown`，纳入 Phase 1D。

Phase 1C.2 的 HTTP 与 stdio 验证使用隔离测试进程。原生 CI 和测试结果见[记忆事务验证](phase-1c2.md#验证)。官方厂商客户端和实际取消语义仍为 `unknown`。

| 平台 | 目标 | 原生构建与协议测试 | 官方客户端/桌面 |
|---|---|---|---|
| Windows x86_64 | Tier 1，MSVC | PASS，本机 25H2 build 26200、`rustc 1.96.0`；托管 `windows-2022`（Phase 0 Run `47618082934`、Phase 1A 存储验证 Run `47620847208` 及 Phase 1B Daemon/PAL/薄桥验证 Run `47640416871` / Job `146053284917`，`x86_64-pc-windows-msvc`）PASS | Codex CLI `0.173.0` + AGY CLI `1.5.25` 本机探针实测 PASS；Windows 双 App 合成主流程见 Phase 1D |
| Linux x86_64 | Tier 1，GNU | PASS，托管 `ubuntu-24.04`（Phase 0 Run `47618082934`、Phase 1A 存储验证 Run `47620847208` 及 Phase 1B Daemon/PAL/薄桥验证 Run `47640416871` / Job `146053284916`，`x86_64-unknown-linux-gnu`；`audit` Job `146053284674` PASS；发行包 glibc 基线另行解耦） | `unknown`（NOT RUN，真机客户端待测） |
| macOS ARM64 | Tier 1，Apple Silicon | PASS，托管 `macos-15`（Phase 0 Run `47618082934`、Phase 1A 存储验证 Run `47620847208` 及 Phase 1B Daemon/PAL/薄桥验证 Run `47640416871` / Job `146053284834`，`macos-15-arm64` / `aarch64-apple-darwin`） | `unknown`（NOT RUN，真机客户端待测） |
| Windows ARM64、Linux ARM64、macOS x86_64 | Tier 2 | NOT RUN（实验性） | `unknown`（NOT RUN） |
| WSL2 | 同环境和 Windows 跨环境分别验证 | **跨环境 Interop 薄桥 PASS**：Windows 11 25H2 + Arch Linux WSL2（`6.18.33.2-microsoft-standard-WSL2`，NAT 隔离已复核）经 `WSLInterop` 调用宿主 `mnemosyne.exe mcp` 返回同一 Daemon UUID 且 PAL 路径映射与 `wslpath -u` 一致（详见 [Phase 1B 报告](phase-1b.md)）；WSL2 内部纯 Linux 原生构建保持 `NOT RUN` | `unknown`（WSL2 内官方客户端实测 NOT RUN） |

## 厂商接入历史探针证据（Phase 1D 前）

下表保留首次工具探针所达到的范围；早期 Desktop `unknown` 不覆盖其后 [Phase 1D Windows 双 App 合成实测](#phase-1d--记忆业务工具合成数据)。

| 形态与实测版本 | 协议、认证和操作 | 验证范围与证据状态 |
|---|---|---|
| Codex CLI `0.173.0` / App Server，Windows x64 | App Server 的 `stdio` 是驱动通道，runtime 到探针使用 Streamable HTTP 和环境变量 bearer（`bearer_token_env_var`）。独立配置，临时只读线程，无模型 turn | PASS（`supported`），发现工具并返回与参考客户端一致的运行实例 UUID |
| Codex Desktop（版本未实测） | 官方 MCP 配置、插件和规则的运行行为须按具体客户端版本独立复验 | `unknown`（桌面界面加载、工具批准、规则、Hooks 和账户登录均 NOT RUN） |
| Antigravity CLI `1.5.25`（ACP 模式），Windows x64 | 安装器校验 SHA-512，Google LLC 可执行文件签名有效。临时隔离配置 `agy mcp list` 与 `agy acp --stdio --process-per-session` 传入 HTTP MCP 端点和短期 bearer；附加独立最小模型回合（`session/prompt` + 标准 ACP `session/request_permission` 审批） | PASS（`supported`），协商 ACP v1 与 `mcpCapabilities.http: true`，创建会话，经标准权限审批后由模型主动调用 `mcp_probe_probe_health` 并返回与 Codex App Server / Wire 客户端完全一致的运行实例 UUID（3 次 200 OK 认证请求：initialize / tools/list / tools/call）。取消（`session/cancel`）与配额边界 `unknown`（NOT RUN） |
| Antigravity CLI `1.5.25`（Headless `-p` 模式 + 工作区定制），Windows x64 | 临时 Git 工作区加载 `.agents/plugins/mnem/`（`plugin.json` + `mcp_config.json` 使用 `url` 键 + `skills/`）、根目录 `AGENTS.md`、`.agents/hooks.json`（`SessionStart`），使用会话级 `--settings` 授权 `mcp(*)`，不修改全局配置、不使用 `--dangerously-skip-permissions` | PASS（`supported`），`agy plugin validate --strict --json` 通过；Headless `-p --output-format stream-json` 下模型主动调用 `probe_health` 并返回与 Wire 一致的实例 UUID；`AGENTS.md`、Skill 按需读取与 `SessionStart` Hook 注入均实测生效。注：独立 `.agents/mcp_config.json` 未被 `agy mcp list` 识别（`unsupported`） |
| Antigravity Desktop `2.38.0.0`，Windows x64 | 已核对 Google LLC 有效签名。与 CLI 共用 `~/.gemini/config/mcp_config.json`、工作区 `.agents/plugins/`、`AGENTS.md` 规则发现与统一本机认证层；当前桌面会话已直接观察到仓库 `AGENTS.md` 自动加载与其他本地/插件 MCP 服务接入 | 根目录 `AGENTS.md` 加载 `supported`；桌面 App 直接接入 `mnemosyne` MCP（需用户授权配置或重载工作区插件）及 UI 审批/账户登录流保持 `unknown`（NOT RUN） |
| 独立协议测试客户端，Windows / Linux / macOS / Arch Linux WSL2 | 各自协商 MCP 2025-11-25，覆盖受认证 Streamable HTTP（`probe_health` / `daemon_health`）与无状态 `mnemosyne mcp` `stdio` 薄桥（含在线令牌轮换、Daemon 重启重握手、取消与 WSL2 Interop） | PASS，三平台原生 CI、Windows 真机与 Arch Linux WSL2 Interop 均返回一致实例 UUID；仅覆盖协议与安全边界路径 |

本项目不读取厂商凭据来判定账户状态。上述两个官方 runtime 的测试按顺序访问同一个存活的 Rust 进程。[复测命令](development.md)

## 客户端能力与降级矩阵（ADR-005，历史探针）

已单独实测并扩大的范围以下方 Phase 1D 业务矩阵为准；账号、自动 Hooks 和应用外接管不因业务主流程通过而得到验证。

| 客户端 / 环境 | MCP 工具调用 | Plugin / Rule / Skill | 自动 Hooks | ACP / App Server / Headless（Phase 4 范围） | 缺失或失败时的标准降级路径 |
|---|---|---|---|---|---|
| Codex CLI `0.173.0`（Windows x64） | `supported`（HTTP + 环境变量 bearer 探针已验证；Phase 1D 的 `stdio` 薄桥见下方实测小节） | `unknown`（打包与规则加载 NOT RUN） | `unknown`（`hooks/hooks.json` NOT RUN） | App Server 基础工具发现/调用 `supported`；完整任务生命周期与 SDK `unknown` | 无 Hook/插件时降级至手动 MCP 配置、Skill 指引或 `mnemosyne` CLI |
| Codex Desktop（全平台） | `unknown`（NOT RUN） | `unknown`（NOT RUN） | `unknown`（NOT RUN） | 桌面既有会话自动唤醒/接管不作假设（`unknown` / 非目标） | 人工在前台会话调用 MCP/Skill，或使用独立 CLI/`mnemosyne` CLI |
| Antigravity CLI `1.5.25`（Windows x64） | `supported`（HTTP 已验证；Phase 1 优先走 `mnemosyne mcp` `stdio` 薄桥防令牌明文落盘） | `supported`（`.agents/plugins/`、`AGENTS.md`、Skill 已验证；工具全名受 64 字符上限约束；旧版 HTTP+SSE 与独立 `.agents/mcp_config.json` `unsupported`） | `SessionStart` `supported`；`PreToolUse` / `PostToolUse` / `Stop` `unknown`（NOT RUN） | ACP v1 会话与单轮审批调用、Headless `-p` `supported`；`session/cancel` 与配额边界 `unknown` | Hook 不可用或受限时降级至 Skill、手动 MCP 调用或 `mnemosyne` CLI |
| Antigravity Desktop `2.38.0.0`（Windows x64） | `unknown`（针对本项目探针的 UI 挂载与审批 NOT RUN） | 根目录 `AGENTS.md` `supported`；插件挂载本项目服务 `unknown`（NOT RUN） | `unknown`（桌面生命周期事件 NOT RUN） | 桌面既有会话外部自动唤醒/接管不作假设（`unknown` / 非目标） | 用户前台会话手动触发 Skill/MCP，或由独立 CLI worker / `mnemosyne` CLI 执行 |
| Linux x64 / macOS ARM64 上的 Codex 与 AGY 客户端 | `unknown`（真机官方客户端 NOT RUN） | `unknown`（NOT RUN） | `unknown`（NOT RUN） | `unknown`（NOT RUN） | 无官方客户端时仍可独立运行本地 Daemon 与 `mnemosyne` CLI |

## 官方接口核验

- **MCP 和 rmcp**。最新规范列出 `stdio` 和 Streamable HTTP，2026-07-28 采用按请求携带协议元数据，并给出早期握手兼容规则。SDK 主线和发布版可存在差异。本轮锁定 crates.io 的 `rmcp 3.12.1`，以运行结果分别记录协议路径。[MCP 规范](https://modelcontextprotocol.io/specification/latest/basic/transports) · [rmcp 3.12.1](https://docs.rs/rmcp/3.12.1/rmcp/)
- **Codex**。CLI 支持 `stdio` 与 Streamable HTTP，URL 服务器可用 `bearer_token_env_var`；App Server 可通过专用方法发现 MCP 并直接调用。SDK 是后期程序化集成候选。运行模型仍依赖官方认证、对应计划及配额；本轮未测试账号授权、恢复、模型取消或远程工作区。禁止共用凭据、绕过限制。[MCP](https://developers.openai.com/codex/mcp) · [App Server](https://learn.chatgpt.com/docs/app-server) · [SDK](https://learn.chatgpt.com/docs/codex-sdk) · [认证](https://learn.chatgpt.com/docs/auth) · [个人条款](https://openai.com/policies/terms-of-use/)
- **插件、规则与 Hook**。Codex 官方打包页列出根目录 `plugin.json`、`mcp.json` 与兼容旧布局，Hook 可通过 `hooks/hooks.json` 声明。AGY 支持根目录 `plugin.json`（或 `.antigravity-plugin/plugin.json`）、`mcp_config.json`、`skills/<name>/SKILL.md`、`rules/AGENTS.md` 与插件根目录 `hooks.json`（原生插件不会自动提升 `hooks/hooks.json`）。AGY 工具全名按 `mcp_<plugin>_<server>_<tool>` 拼接且受 **64 字符上限**约束（经 `agy plugin validate --strict` 实测，超长会导致工具静默跳过）。AGY `PostToolUse` 不提供完整工具输出；`SessionStart` 在 Windows 上通过 `cmd /c`、Unix 上通过 `sh -c` 执行，命令应指向二进制或脚本文件避免 shell 转义差异。仓库根目录 `AGENTS.md` 在 AGY CLI Headless 与 Desktop App 均实测自动生效。Codex 插件/Hook 及 AGY `PreToolUse`/`PostToolUse`/`Stop` 退出语义尚未验收，均保持 `unknown`。[Codex 插件](https://developers.openai.com/plugins/build/plugins) · [Codex Hooks](https://developers.openai.com/codex/hooks) · [AGY 插件](https://antigravity.google/docs/build-plugins/) · [AGY 规则](https://antigravity.google/docs/rules-workflows/)
- **Antigravity MCP**。支持全局 `~/.gemini/config/mcp_config.json` 与插件内 `plugins/<name>/mcp_config.json`；Streamable HTTP 支持 `url`（推荐）和旧键 `serverUrl` 以及 `headers`，不支持旧版 HTTP+SSE（2024-11-05）；本地 `stdio` 支持 `command`/`args`/`env`。实测 `agy mcp list` 不识别独立工作区 `.agents/mcp_config.json`，工作区级 MCP 应通过 `.agents/plugins/<name>/mcp_config.json` 打包或全局配置接入。由于静态 `headers` 会将 bearer 写入 JSON 文件，生产阶段（Phase 1）按 [ADR-002](adr/002-transport.md) 与 [ADR-006](adr/006-security.md) 优先使用无状态 `mnemosyne mcp` `stdio` 薄桥从受保护凭据存储注入令牌，避免凭据落盘或进入项目文件。[Google MCP 指南](https://antigravity.google/docs/mcp/)
- **ACP 与 Headless**。ACP v1 通过 `stdio` 连接编辑器与 runtime；协商 capabilities 后才能向会话传入 HTTP MCP，Google 文档说明相关编辑器路径需 `process-per-session`。取消请求后应等待对应 prompt 的终态。Headless 是单独的程序化路径，也受登录、权限、账户政策约束。当前条款第 6 节描述了受支持的原版 runtime 集成方式与限制，企业协议可能另有约定。未实测登录后的取消、配额、已有桌面会话接管或跨厂商派发；完整程序化调度仍安排在 Phase 4（[ADR-005](adr/005-adapters.md)）。[Google ACP](https://antigravity.google/docs/ide/extensions/acp/) · [Headless](https://antigravity.google/docs/cli/headless/) · [ACP 会话](https://agentclientprotocol.com/protocol/v1/session-setup) · [ACP 取消](https://agentclientprotocol.com/protocol/v1/prompt-turn) · [Google 条款](https://antigravity.google/terms/)

## Phase 1D · 记忆业务工具（合成数据）

| 平台 / 客户端 | 配置、握手与工具发现 | 模型、审批和重连 |
|---|---|---|
| Windows x86_64 · Codex CLI `0.173.0` | `supported`。隔离 TOML → 本地 stdio 薄桥 → 认证环回 MCP。App Server 直接发现并调用 `project_context`、`memory_write`、`memory_get`，跨项目被拒 | `supported`。`exec --ephemeral` 的应用层新会话执行写入、checkpoint 和另一轮修订。使用会话级官方单工具批准。重启后新会话从同一数据目录恢复。桌面审批单列 |
| Windows x86_64 · Antigravity CLI `1.5.25` | `supported`。工作区原生插件静态 strict 检查，ACP v1 独立会话传入 stdio 配置。实际可用工具由模型调用确认。插件全称预算按发现的全部工具计算，最长 32/64 | `supported`。标准 ACP `allow_once`，真实模型完成项目上下文、检索、读取、写入、checkpoint。派发前 ACP 取消及断开后新会话读回 PASS。工作区插件自身的模型运行和同一 ACP 会话断后重连保持 `unknown` |
| Windows x86_64 · Codex App `26.1201.5006.0` | `supported`。受信任合成项目的 .codex/config.toml，stdio 薄桥连接环回 MCP。工具发现和实际调用通过 | `supported`。本地会话首次读取成功，切到人工审批的新会话后成功拒绝。正式写入、手动 checkpoint 和重启后新会话修订通过。App Stop、同会话断后重连及丢回执保持 `unknown` |
| Windows x86_64 · Antigravity App `2.38.0.0` | `supported`。合成工作区插件 .agents/plugins/mnem 加载 mnem_mem，经 stdio 薄桥访问同一环回 MCP | `supported`。人工拒绝只读调用，新会话通过真实模型恢复任务并写入结果及 checkpoint。App Stop、同会话断后重连及丢回执保持 `unknown` |
| Linux x86_64 / macOS ARM64 · Codex CLI／App、Antigravity CLI／App | `unknown` / NOT RUN | 原生 CI 覆盖 Wire 和业务 stdio，官方客户端须另行实测 |

取消、断连、写入对账及三平台 CI 的详细验证范围见 [Phase 1D](phase-1d.md)。

第一批复核增量为 Windows CLI 增加按 call ID 的审批、次数、业务结果及调用参数核对。存档仅使用合成环境中的脱敏别名与验证结果。Windows 双 App 的项目级挂载、人工拒绝及合成模型交接另有[桌面实测证据](phase-1d.md#windows-桌面实测证据)。见[第一批独立复核](phase-1d-review.md)和[增量验收](phase-1d.md#第一批复核增量)。

### 限定范围验收与延期项

Phase 1D 已按上表的 Windows 合成集成范围验收并合并。三平台原生 CI 不是三平台官方客户端实测。Linux/macOS 官方 CLI 与 Desktop App、App Stop、同会话重连、厂商真实丢回执、派发后取消与未实测插件包装组合保持 NOT RUN；完整 Desktop 逐调用轨迹为 PARTIAL（现有 UI 观察与服务端回读不等于结构化轨迹）。恶意路径、不可信记忆、合成备份及异常终止的核心层有效证据保留，剩余缺口进入 Phase 1E。真实数据、实际旧快照及线上恢复维持 NO-GO。见[独立终审](phase-1d-final-review.md)与[主线合并收尾](phase-1d.md#主线合并收尾)。


## Phase 1E · 固定核心证据（2026-12-08）

被测 SHA `7ece556adaf0e97de147146c868616f9b6c43e77`，[CI 47998247492](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47998247492) 为固定代码的 4/4，不是合并 main 或新厂商验收。

| 环境 | 确认的能力 | 未验证或不在范围 |
|---|---|---|
| Windows x86_64 · `windows-2022` | [原生 Job 147246791265](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47998247492/job/147246791265) PASS；工作区、Storage 单包、Wire、合成 stdio | 不复跑厂商 App/CLI；完整祖先和 junction/TOCTOU 不由该检查关闭 |
| Linux x86_64 · `ubuntu-24.04` | [原生 Job 147246790894](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47998247492/job/147246790894) PASS；另有隔离 ext4 见证的专用合成证据 | 官方 CLI/桌面、Secret Service 实际后端、物理断电和真实恢复 NOT RUN |
| macOS ARM64 · `macos-15` | [原生 Job 147246791252](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47998247492/job/147246791252) PASS；合成 Purge 重启夹具已规范化刚创建的本机测试目录，未移除 `NOFOLLOW` | 官方 CLI/桌面、Keychain 实际后端及真实恢复 NOT RUN |
| Windows TUF 定向 ACL | `18971f9` 加精确 E2 单补丁，历史 5/5 PASS，包括长路径、继承 DACL 和三项启动/生命周期用例 | 不是当前 SHA 的 TUF 全量结果；不证明路径祖先或 SQLite 主库/WAL/SHM 绑定 |
| Windows TUF 原生凭据 / Windows↔Arch WSL2 | 历史 `17d1096` 的 `OsKeyringOnly` 合成凭据隔离、显式 Arch 跨环境 Interop 分别 PASS | 不等同于当前 SHA 实测、WSL 内 Linux 原生构建、同期普通 Agent 互操作或厂商客户端 |

[审计 Job 147246791356](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47998247492/job/147246791356) 的 `cargo-deny`、`cargo-audit` 均 PASS。Phase 1D 的真机兼容性及延期口径保持不变。历史[Phase 1E 独立终审](phase-1e-final-review.md)覆盖 `7ece556`；实际受管恢复拒绝和各证据的范围见[阶段记录](phase-1e.md)。

## Phase 1E · 主线更新与首次 Windows 受控真实试用（2026-12-08～2026-12-09）

- **主线合并基线**：`308d789`（Phase 1E 限定合成加固，[CI 48005649839](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48005649839) 4/4 PASS）与 `0927352dfb9636dbd8a5330cfb18fa9805926c85`（普通 Agent 凭据签发对账，[CI 48025480964](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48025480964) 4/4 PASS）。
- **Windows x86_64 单项目受控真实试用（无模型 MCP 协议层）**：**CONDITIONAL SCOPE PASS**（见[脱敏试用报告](phase-1e-controlled-real-trial.md)）。在私有 NTFS 目录、单本地账户、`127.0.0.1` 回环与 `os-keyring` 下，使用冻结 `1.2.0-r6` 试用助手（由负责人接受有限风险后经 Developer 定向验证，未获得新的 Astra 独立验收，未合入主线）于单条连续 PowerShell 会话 `10.755s` 内完成真实记忆写入、检索、checkpoint、独立只读身份接收及全部凭据核销停机。
- **已记录宿主约束（`HOST-WIN-JOB-OBJECT-01`）**：Windows 上 Antigravity `run_command` 绑定的 Windows Job Object 会在命令退出时终止派生子进程树（包含分离启动的 Daemon 与 Watchdog），导致跨 `run_command` 调用无法维持常驻 Daemon（Attempt 1 中断验证了 0 业务写入与残留凭据精确核销）。后续常驻服务与桌面客户端集成设计须在独立宿主终端、官方受控启动入口或经审定的服务管理边界内承载，不绕过宿主 Job Object 隔离。
- **兼容性边界保持不变**：上述 PASS 仅限无模型 MCP 协议层单项目受控路径，**不等同于** Antigravity / Codex 原生客户端真实数据接入、正式自举或长期无人值守运行；Linux/macOS 真实试用、macOS Keychain / Linux Secret Service 实测及 Phase 1D 全部延期组合仍为 `NOT RUN` / `PARTIAL` / `unknown`。

## Phase 1E · Windows Antigravity App `2.39.0.0` 原生实测与受控真实记忆试用（2026-12-10）

- **固定主线基线**：`d968b36fe167297ee3f2a6ae5e531bbbdd76008f`（含 `serde/serde_core/serde_derive 1.0.229 -> 1.0.230` 维护，[CI 48468073718](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48468073718) 4/4 PASS；二进制 SHA-256 `388a3293...`）。
- **Windows x86_64 · Antigravity App `2.39.0.0`（`agy` CLI `1.5.25` 静态校验）**：
  - **独立外部 PowerShell 托管 Daemon**：三轮实测全程稳定存活、核验原实例 `token revoke` 停机，确认可避开 `HOST-WIN-JOB-OBJECT-01`。
  - **合成预检 Round 1（PARTIAL）→ Round 2（PASS）**：实证确认同窗口跨工作区使用同名项目级插件/服务键（`mnem_mem`）会复用已启动的 `language_server.exe` stdio 桥进程；改用严格 kebab-case 独立插件与服务键（`mnem-w`/`mem-w` vs `mnem-r`/`mem-r`）且不忽略 `.agents/` 后，确认拉起独立只读桥进程并完成跨会话盲读恢复。
  - **受控原生真实记忆试用（CONDITIONAL SCOPE PASS）**：单项目、单条非敏感 `experience` 记忆 + 单条绑定 `d968b36` 的 checkpoint，`Request Review` 逐次人工审批（展开 `Tool arguments` 可核对完整参数），独立 `mnem-rw_mem-rw` / `mnem-rr_mem-rr` 双桥与 `os-keyring` `<780s` 凭据，约 7 分钟完成写入、服务端 SHA-256 回读、撤权、盲读与中文 FTS 命中 `1/1`、停机及 `3/3 CredReadW = 1168`、0 残留进程。见[原生真实试用报告](phase-1e-native-real-trial.md)。
- **实测客户端行为约束（`HOST-AGY-APP-239-MCP-01`）**：
  - 工作区 `.gitignore` 不得忽略 `.agents/`；插件名须严格 kebab-case（通过 `agy plugin validate --strict`）。
  - 新打开工作区异步初始化插件，需等待约 3–5 秒再发会话。
  - 同窗口多身份须拆分插件名与 MCP server 键以防桥进程复用；移除工作区后 `language_server.exe` 不会自动结束空闲 stdio 桥子进程，受控清场需显式核验释放。
- **当轮覆盖**。此段覆盖 Windows Antigravity App。后续跨厂商证据见下文。App Stop、同会话重连、厂商真实丢回执、Linux/macOS 真机官方客户端与系统钥匙串仍为 `NOT RUN` / `unknown`。

## Phase 1E · Windows Codex App 原生合成预检（2026-12-10）

- **限定范围 PASS**。Windows Codex App 安装包 `26.1201.5006.0`（内置 CLI `0.174.0-alpha.17`）通过项目 TOML、stdio 和认证回环接入 `os-keyring` 合成实例。人工拒绝写入后服务端零记录，随后两次逐次批准写入各成功一次。撤权后独立只读聊天与新桥读回同一实例并命中中文检索。只读调用的逐次人工点击未独立确认。
- **工作区信任**。App 要求对新工作区确认。确认后在用户级配置留下该工作区的精确信任项。最终禁用项目 MCP，停机并定点核销三个凭据槽，本轮无残留进程。[阶段报告](phase-1e-codex-native-precheck.md)

## Phase 1E · Windows 跨厂商原生真实交接（2026-12-10）

| 方向与形态 | 结果和证据 |
| --- | --- |
| Codex App `26.1201.5006.0` 写 → Antigravity App `2.39.0.0` 读 | 限定范围 PASS。项目 TOML 与工作区插件各自通过 stdio 桥接到同一认证回环服务。逐次人工审批、撤掉写方后盲读、两条检索匹配和三套凭据核销有证据。 |
| Antigravity App 写 → Codex App 读 | 原生真实记忆 NOT RUN。历史 Windows 双向合成交接另见 [Phase 1D](phase-1d.md)。 |
| 官方 CLI、Linux/macOS 真实交接 | 本轮 NOT RUN。 |

本轮 Codex 用户级配置摘要有变化。复用的工作区信任原已登记，全局 MCP 名称集合一致，未确认发生变化的具体字段或写入方。[交接报告](phase-1e-cross-vendor-handoff.md)

## Phase 1E · Windows 合成持久化跨启动与隔夜只读验证（2026-12-10～2026-12-11）

| 场景与环境 | 结果和证据 |
| --- | --- |
| Windows x86_64 · Antigravity App `2.39.0`（`agy` `1.5.25`）· 同日原位重启（`37.02s`）与跨日隔夜只读补验（`26.46h`） | 限定范围 PASS（合成数据、正常停机）。复用 `d968b36` 构建的固定二进制（SHA-256 `388a3293...`，Stage 1/2 对应 `1f023c1`，Stage 3 对应 `main` @ `a2b717c`）与同一受保护私有 NTFS 持久化目录，经外部 PowerShell 顺序运行三代不同实例（`boot_seq = 1, 2, 3`）。验证旧凭据持续被拒、新独立插件/服务键（`mnem-pr`/`mem-pr`、`mnem-po`/`mem-po`）与新短期 `os-keyring` 只读凭据（`< 780s`）盲读恢复 2/2 合成记录精确一致、只读零业务写入、4/4 凭据槽 `CredReadW = 1168` 与 0 残留进程。Stage 3 再次复现 `HOST-AGY-APP-239-MCP-01` 移除工作区后空闲 stdio 桥残留并已精确释放。[持久化验证报告](phase-1e-persistence-verification.md) |
| 异常断电/崩溃后持久化恢复、正式受管恢复（决策 A）、Linux/macOS 真机持久化 | 本轮 NOT RUN / 关闭，不由正常停机合成只读补验外推。 |

## Phase 1E · Windows 首次有限真实自举与跨停机只读恢复（2026-12-11）

| 场景与环境 | 结果和证据 |
| --- | --- |
| Windows x86_64 · Antigravity App `2.39.0`（`agy` `1.5.25`）· 全新私有 NTFS 真实库写入与清场 | **`PASS WITH PROCEDURAL DEVIATION`**（历史写入结论原样保留）。`main` @ `91acc0d`（复用 `d968b36` 固定二进制 SHA-256 `388a3293...`），新建受保护持久化真实库并登记正式仓库工作区，经外部 PowerShell 托管 Daemon（~5.9 分钟）写入 1 条经负责人预审的非敏感项目基线记忆（`2,093 B`）与 1 个手动 checkpoint（`1,126 B`）。独立只读回读与停机后 `immutable` 校验确认 SHA-256 逐字节一致、中文 FTS5 命中准确、3/3 凭据槽 `CredReadW = 1168` 与 0 残留进程（再次释放 `HOST-AGY-APP-239-MCP-01` 空闲测试桥）。**明确记录的流程偏离**：写入会话实际运行于 Turbo 而非原定 `Request Review`，不按完全符合逐次人工审批记账。[自举报告](phase-1e-limited-bootstrap.md) |
| Windows x86_64 · Antigravity App `2.39.0`（`agy` `1.5.25`）· 保留真实库跨停机新会话只读恢复（`29m 27.88s` 间隔） | **限定范围 `PASS`**（不覆盖首次写入偏离，不扩大至写入或异常断电场景）。`main` @ `d9c92b5`（复用同二进制），正常停机后原位复用保留真实库（`boot_seq = 2`，总运行 `9m 10.68s`），独立短期只读凭据（`< 780s`）与隔离插件 `mnem-bsr` / `mem-bsr`（`agy plugin validate --strict --json` 通过），全新会话**全程 `Request Review` 逐次审批**完成盲读（0 写入、0 本地仓库读取；未授权 UUID 返回 `HTTP 403`）。停机后 `immutable` 校验确认业务表与 2 条记录 SHA-256 100% 不变（仅生命周期与身份审计元数据正常更新）、Win32 `CredEnumerateW = 0 (1168)`、再次精确释放 `HOST-AGY-APP-239-MCP-01` 残留空闲只读桥后 `0` 存活进程。实证暴露纯 MCP 缺少 `project_id` 发现机制（已登记为 `REQ-CAND-04` 后续集成设计候选）。[只读恢复报告](phase-1e-real-db-readonly-recovery.md) |

整体 Phase 1D/1E 仍为 PARTIAL。开放真实写入、正式自举、长期无人值守、异常断电与受管恢复（决策 A 关闭）及 Phase 2 维持原有门禁。

## Phase 1E 合并基线与项目发现

[PR #11](https://github.com/zhazhongshizi/Mnemosyne/pull/11) 合并了限定合成范围的写入许可证（SQLite v13、控制 1.4）。[PR #12](https://github.com/zhazhongshizi/Mnemosyne/pull/12) 仅加固 CLI 测试就绪判定。[合并记录](phase-1e.md#写入许可证与测试就绪判定)保留失败与修复边界。三平台 CI 使用真实 v12 程序和合成 v13 数据验证旧程序拒绝启动。实际保留库迁移未执行。[项目发现](adr/010-project-discovery.md)通过 `tools/list` 判断支持情况，不根据控制版本推断。A 批当时未测官方客户端。Windows 后续实测见下列各批。

## Phase 1D/1E B · 工作区配置（合成验证）

[本地交付与 Windows 验收清单](phase-1de-workspace-config.md)：Codex 仅新建已精确排除的项目 TOML。Antigravity 仅预览与仓外私有导出。B 批限定合成验收通过。Windows Codex CLI／Desktop 加载生成配置通过，桌面逐次审批及拒绝通过；Antigravity 仅通过仓外导出、校验、直连和独立无秘密探针，生成插件 App 全链路仍未验证。Antigravity 自动安装关闭；Linux/macOS 官方客户端 NOT RUN。 [Windows 证据](phase-1de-b-windows-local-acceptance.md)。ACP 登录会话 NOT RUN；未开放真实接入。

## Phase 1D/1E C 批 · stdio 桥主动退出

[生命周期合同](phase-1de-bridge-lifecycle.md) · [Windows 官方客户端验收](phase-1de-c-windows-local-acceptance.md)。C 批在 Windows 三款官方客户端的限定合成验收通过：Codex CLI 需手动重载 MCP，Codex Desktop 需同工作区新开会话；Antigravity App 在硬截止后可由原会话下一次调用按需拉桥，空闲组的新桥触发动作未确认。三个参数仍默认关闭。 合成鉴权四类定向检查通过；App 鉴权端到端、真实休眠、OS 钥匙串异常与 Linux/macOS 官方客户端均 NOT RUN。Antigravity 自动安装仍关闭。

## Phase 1D/1E B.1 · Antigravity 工作区显式安装

[安装合同](phase-1de-b1-antigravity-install.md) · [Windows 读方验收](phase-1de-b1-windows-local-acceptance.md)。B.1 验证完整插件显式安装、逐次批准、拒绝、回读和权限隔离。工作区插件槽独占，仓外导出保留，启动时自动安装关闭。写方由 D3 补验。

## Phase 1D/1E D 批 · Windows 双官方 App 合成交接

[Windows 11 x64 26200.9974，固定 `926ab4a`，D1–D4 限定 PASS](phase-1de-d-windows-local-acceptance.md)。单实例回环 Daemon、受保护文件凭据、stdio 薄桥。四次显式安装，三个生命周期选项均默认关闭。

| 客户端 | 写入 | 新会话盲读 | 审批与退出 |
|---|---|---|---|
| Codex Desktop 26.1209.5187.0 | D1 `mnemosyne_w` 提交记忆与检查点 | D4 `mnemosyne_r` 恢复四段正文，摘要 4/4 一致 | 逐次批准，D4 另有 4 次模型问答。两轮离开后各余一个桥，均定点回收 |
| Antigravity App 2.40.0.0 | D3 `mnem-w` 恢复样例、计算并提交两笔 | D2 `mnem-r` 恢复规则、阻塞及下一步 | Request Review、Turbo 关闭，人工拒绝一次搜索。两轮桥自行退出，插件均零手工复制 |

两端均以 `project_list` 发现唯一授权项目。同身份独立 stdio 验证对照访问和写权限检查返回 403。此轮未覆盖同目录热切换、其他平台官方客户端、agy CLI/ACP、真实库迁移、开放真实写入、异常断电或实际受管恢复。

## Phase 1D/1E E.1–E.3c · 受控运维、集中只读与只读生命周期（合成验证）

- **非 `main` 历史独立实测（`efea3bf`，2026-12-14）**：经核验，不在 `main` 的本地历史提交 `efea3bf` 记录了 E.1 期间在 `v13/1.4` 受保护新库、独立前台 `os-keyring` 下，经两个独立空白 Git 根完成的单向受控真实交接（已撤权撤凭、无活动配置、非 `daily` 交接），与 2026-12-11 首次有限真实自举库（v12）分开记账，不外推为 `daily` 或同工作区双端实测。
- **E.1a / E.1b（受控启停与重启复核）**：`status --summary`、`stop --expect-instance`、`start --checked` 与端点发布锁（`file`-only 隔离合成）；[E.1b 合同](phase-1de-e1b-checked-start.md)与[Windows 重启定向验证](phase-1de-e1-restart-validation.md)限定 CONDITIONAL GO，覆盖 Windows 显式句柄清单及 `KILL_ON_JOB_CLOSE` Job 行为边界；跨宿主常驻与非 Windows 真机 `NOT RUN`。
- **E.3a / E.3b（含未决启动对账）**：`daily remember / status / park / parked / resume / reconcile`（`file` 单端合成）。[Windows E.3b 合成验收](phase-1de-e3b-windows.md)与[未决启动对账验收](phase-1de-pending-validation.md) PASS（覆盖 PREPARED→ACTIVATE、丢回执补完、离线核销与 `offline_progressed` 阻断）；双 Desktop 实操在该批为 `PARTIAL` / `NOT RUN`。
- **E.3c（只读凭据生命周期与 v14 升级）**：[ADR-011](adr/011-readonly-credential-lifecycle.md)（Proposed），SQLite `v14`、控制 `1.5`、`scoped_reader` 与 `identity_open_by_expiry` 部分索引（10,000 条历史 818 步不变，解耦 E.2 32 行限制）。[Windows 合成验收](phase-1de-e3c-synthetic-acceptance.md) A–G 组与首轮 5 项阻断修复复核 PASS；该批真实 Desktop、真实系统钥匙串与真实库升级为 `NOT RUN`。

### E.2 合成记录原文（远端状态仅指该记录形成时）

[集中只读状态合同记录](phase-1de-e2-overview.md)。基线 `6cd4cb88476602511fc20abf8ee1a597baed6296`，保持控制协议 `1.4`（新增可选能力位 `overview_v1` 与专用管理只读路由 `POST /control/v1/overview`）、端点 `v2`（非撤销 `os-keyring` 发布沿用排他发布锁）及 SQLite `v13`。

| 环境 / 范围 | 验证状态与证据边界 |
|---|---|
| Windows x86_64 本机隔离合成（`file` 端到端 + `os_keyring` 受控 provider 边界） | `PASS`（仅合成数据与测试凭据）。验证 `mnemosyne [--json] overview --stdin` 参数与 32 KiB/1s stdin 约束、5s 总时限、普通 Agent bearer 认证前 `403`（持久时钟零推进）、`min(max_request_body_bytes, 2048)` 请求体限制、`LIMIT 33` 索引有界凭据统计、单 worker `DEFERRED` 只读事务零持久变更、Codex 单文件与 Antigravity 双文件/仓外导出只读观察及全路径哨兵零回显；E.1 `file`-only 命令限制保持不变 |
| 本机真实 OS 钥匙串（Windows Credential Manager / macOS Keychain / Linux Secret Service）、真实数据库、官方 Codex / Antigravity 客户端加载与桥存活探测 | `NOT RUN` / 设计性 `unknown`（严禁将受控 provider 或配置布局匹配外推为真实钥匙串可用、客户端已加载、工具已启用或旧桥已退出） |
| Linux x86_64、macOS ARM64 托管原生 CI 与远端依赖审计（针对 E.2 变更集） | `NOT RUN`（待独立代码审查与负责人授权后按实际运行 SHA 记录） |

## Phase 1D/1E E.3d · 同库双读者（截至 2026-12-26）

| 边界 | 支持范围与证据分级 |
| --- | --- |
| 本机数据和协议 | 原生私有 `file`、SQLite `v14`、控制 `1.5`、端点 schema `2`，沿用既有 14 个 MCP 工具。新增管理路径 `/control/v1/daily-readers` 与 `/control/v1/daily-readers/manage` 须单独探测（旧 `1.5` 服务可能缺少该能力）。旧 `v13` 显式升级仍走单端路径。 |
| 安装与旧版 | v1 单端继续走原路径。显式添加第二端后档案和收据升为 v2，移除一端后保持 v2。须使用配套新版 CLI、桥与服务；旧版交叉操作及防误用见 A14。 |
| Windows 合成自动化（PASS，2026-12-24） | [合成验收矩阵](phase-1de-e3d-synthetic-acceptance.md)（冻结基线 `012b6da` + `codex/e3d-app`，288 通过 / 0 失败 / 8 忽略、双端 11/11、单端内容链 2/2）。用 Node 24 双桥驱动验证了部分场景，A1–A14 逐项保留已测和未测组合。已测包括并发双桥请求、单端换证、跨代停启、局部漂移、移除/重入与中断对账，**不代表**官方客户端发现或 UI 审批。 |
| Windows 双端 Desktop 人工验收（PASS，2026-12-25） | [脱敏人工报告](phase-1de-e3d-desktop-windows.md)（PR #26 合并 `fd18bcf` / 头 `139be00`，调试构建 `fb4c4f68...`）。Codex Desktop `26.1218.6710.0` + Antigravity Desktop `2.43.0.0` 在同一普通 Git 根、隔离合成库与 `file` 后端下完成三项场景（盲读、人工拒绝 `memory_list`、拒绝后批准 `project_context`）均 PASS，停机等摘要副本核账业务表零变动、授权/活证/许可/槽归零。**证据限制**：截图与本地核账不等于厂商内部调度轨迹、逐请求服务端日志或双 Desktop 服务端并发重叠测量；恢复轮未返回 Agent/Session 字段，不据此断言桥或会话标识始终不变。另实测确认关闭工作区后残留 1 个 Codex stdio 桥且空目录被宿主/工具进程持有，勿以关闭会话推断桥退出或目录释放。 |
| PR #26 远端 CI | 头提交 `139be00`，[Run 51545955447](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51545955447) 整体 `failure`：Windows (`windows-2022`) `success`、Linux (`ubuntu-24.04`) `success`、依赖审计 `success`；macOS ARM64 (`macos-15`) 因 runner 容量不足 `cancelled`。负责人仅对 #26 给予**单次豁免**，原生 macOS ARM64 实测仍缺（不计为通过）。 |
| 仍为 `NOT RUN` / `unknown` | Linux/macOS 真机官方客户端、WSL2 E.3d 互操作、真实系统钥匙串（Windows Credential Manager / macOS Keychain / Linux Secret Service）在 E.3d 路径下的实测、真实用户项目双端落地、实际电脑重启/断电及写入能力。 |

`os-keyring` 受管双读者当前不支持。旧版 Windows 前台单向实测和 E.2 受控提供者均不能替代这一能力。两端 Desktop 的自动交接 Hook 未验，官方接口与降级方式见[架构预研](memory-collaboration-research.md)。

参见 [ADR-012](adr/012-shared-readers.md)、[维护说明](development.md)与[产品路线修订稿](product-roadmap.md)。

### 2026-12-26 · Windows 原生普通读者补充证据
同一合成库、同一 Windows 账户，普通 os-keyring 读者通过双桥读取、单端撤换及两次启动；两份 v1 工作区配置不能同时受管安装。原生 scoped_reader、多端自然跨日及实际 Desktop 仍 NOT RUN。见 [探针边界](p0-native-readonly-probe.md)。
