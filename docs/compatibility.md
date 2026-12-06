# 平台与客户端兼容性

核对日期 2026-12-06。PASS 仅覆盖该行列出的操作。NOT RUN 表示尚无运行证据；文档声明只用于选路。

| 平台 | 目标 | 原生构建与协议测试 | 官方客户端/桌面 |
|---|---|---|---|
| Windows x86_64 | Tier 1，MSVC | PASS，本机 25H2 build 26200、rustc 1.96.0；托管 `windows-2022`（Run `47615585272` / Job `145974865145`，`x86_64-pc-windows-msvc`）PASS | Codex CLI `0.173.0` + AGY CLI `1.5.25` 本机实测 PASS；桌面 UI NOT RUN |
| Linux x86_64 | Tier 1，GNU | PASS，托管 `ubuntu-24.04`（Run `47615585272` / Job `145974865120`，`x86_64-unknown-linux-gnu`；`audit` Job `145974864963` PASS；发行包 glibc 基线另行解耦） | NOT RUN（真机客户端待测） |
| macOS ARM64 | Tier 1，Apple Silicon | PASS，托管 `macos-15`（Run `47615585272` / Job `145974865205`，`macos-15-arm64` / `aarch64-apple-darwin`） | NOT RUN（真机客户端待测） |
| Windows ARM64、Linux ARM64、macOS x86_64 | Tier 2 | NOT RUN | NOT RUN |
| WSL2 | 同环境和 Windows 跨环境分别验证 | 专项不计入原生 Linux runner；详见[验收报告](phase-0.md) | NOT RUN |

## 厂商接入证据

| 形态 | 协议、认证和操作 | 验证范围 |
|---|---|---|
| Codex CLI 0.173.0 / App Server，Windows x64 | App Server 的 stdio 是驱动通道，runtime 到探针使用 Streamable HTTP 和环境变量 bearer。独立配置，临时只读线程，无模型 turn | PASS，发现工具并返回与参考客户端一致的运行实例 UUID |
| Codex Desktop | 官方 MCP 配置、插件和规则的运行行为按客户端与版本复验 | 桌面界面加载、工具批准、规则和账户登录 NOT RUN |
| Antigravity CLI 1.5.25（ACP 模式），Windows x64 | 安装器校验 SHA-512，Google LLC 可执行文件签名有效。临时隔离配置 `agy mcp list` 与 `agy acp --stdio --process-per-session` 传入 HTTP MCP 端点和短期 bearer；附加独立最小模型回合（`session/prompt` + 标准 ACP `session/request_permission` 审批） | PASS，协商 ACP v1 与 `mcpCapabilities.http: true`，创建会话，经标准权限审批后由模型主动调用 `mcp_probe_probe_health` 并返回与 Codex App Server / Wire 客户端完全一致的运行实例 UUID（3 次 200 OK 认证请求：initialize / tools/list / tools/call）。取消（`session/cancel`）与配额边界 NOT RUN |
| Antigravity CLI 1.5.25（Headless `-p` 模式 + 工作区定制），Windows x64 | 临时 Git 工作区加载 `.agents/plugins/mnem/`（`plugin.json` + `mcp_config.json` 使用 `url` 键 + `skills/`）、根目录 `AGENTS.md`、`.agents/hooks.json`（`SessionStart`），使用会话级 `--settings` 授权 `mcp(*)`，不修改全局配置、不使用 `--dangerously-skip-permissions` | PASS，`agy plugin validate --strict --json` 通过；Headless `-p --output-format stream-json` 下模型主动调用 `probe_health` 并返回与 Wire 一致的实例 UUID；`AGENTS.md`、Skill 按需读取与 `SessionStart` Hook 注入均实测生效。注：独立 `.agents/mcp_config.json` 未被 `agy mcp list` 识别 |
| Antigravity Desktop 2.38.0.0，Windows x64 | 已核对 Google LLC 有效签名。与 CLI 共用 `~/.gemini/config/mcp_config.json`、工作区 `.agents/plugins/`、`AGENTS.md` 规则发现与统一本机认证层；当前桌面会话已直接观察到仓库 `AGENTS.md` 自动加载与其他本地/插件 MCP 服务接入 | 桌面 App 直接接入 `mnemosyne-probe`（需修改全局配置或重载工作区插件，需用户授权）及 UI 审批/账户登录流 NOT RUN |
| 两个独立协议测试客户端，Windows x64 | 各自协商 MCP 2025-11-25，发送 initialized、tools/list、tools/call，传同一短期 bearer | PASS，返回相同实例 UUID；只为该旧版协议路径提供证据 |

本项目不读取厂商凭据来判定账户状态。上述两个官方 runtime 的测试按顺序访问同一个存活的 Rust 进程。[复测命令](development.md)

## 官方接口核验

- **MCP 和 rmcp**。最新规范列出 stdio 和 Streamable HTTP，2026-07-28 采用按请求携带协议元数据，并给出早期握手兼容规则。SDK 主线和发布版可存在差异。本轮锁定 crates.io 的 rmcp 3.12.1，以运行结果分别记录协议路径。[MCP 规范](https://modelcontextprotocol.io/specification/latest/basic/transports) · [rmcp 3.12.1](https://docs.rs/rmcp/3.12.1/rmcp/)
- **Codex**。CLI 支持 stdio 与 Streamable HTTP，URL 服务器可用 bearer_token_env_var；App Server 可通过专用方法发现 MCP 并直接调用。SDK 是后期程序化集成候选。运行模型仍依赖官方认证、对应计划及配额；本轮未测试账号授权、恢复、模型取消或远程工作区。禁止共用凭据、绕过限制。[MCP](https://developers.openai.com/codex/mcp) · [App Server](https://learn.chatgpt.com/docs/app-server) · [SDK](https://learn.chatgpt.com/docs/codex-sdk) · [认证](https://learn.chatgpt.com/docs/auth) · [个人条款](https://openai.com/policies/terms-of-use/)
- **插件、规则与 Hook**。Codex 官方打包页列出根目录 `plugin.json`、`mcp.json` 与兼容旧布局，Hook 可通过 `hooks/hooks.json` 声明。AGY 支持根目录 `plugin.json`（或 `.antigravity-plugin/plugin.json`）、`mcp_config.json`、`skills/<name>/SKILL.md`、`rules/AGENTS.md` 与插件根目录 `hooks.json`（原生插件不会自动提升 `hooks/hooks.json`）。AGY 工具全名按 `mcp_<plugin>_<server>_<tool>` 拼接且受 **64 字符上限**约束（经 `agy plugin validate --strict` 实测，超长会导致工具静默跳过）。AGY `PostToolUse` 不提供完整工具输出；`SessionStart` 在 Windows 上通过 `cmd /c`、Unix 上通过 `sh -c` 执行，命令应指向二进制或脚本文件避免 shell 转义差异。仓库根目录 `AGENTS.md` 在 AGY CLI Headless 与 Desktop App 均实测自动生效。Codex 插件/Hook 及 AGY `PreToolUse`/`PostToolUse`/`Stop` 退出语义尚未验收。[Codex 插件](https://developers.openai.com/plugins/build/plugins) · [Codex Hooks](https://developers.openai.com/codex/hooks) · [AGY 插件](https://antigravity.google/docs/build-plugins/) · [AGY 规则](https://antigravity.google/docs/rules-workflows/)
- **Antigravity MCP**。支持全局 `~/.gemini/config/mcp_config.json` 与插件内 `plugins/<name>/mcp_config.json`；Streamable HTTP 支持 `url`（推荐）和旧键 `serverUrl` 以及 `headers`，不支持旧版 HTTP+SSE（2024-11-05）；本地 stdio 支持 `command`/`args`/`env`。实测 `agy mcp list` 不识别独立工作区 `.agents/mcp_config.json`，工作区级 MCP 应通过 `.agents/plugins/<name>/mcp_config.json` 打包或全局配置接入。由于静态 `headers` 会将 bearer 写入 JSON 文件，生产阶段（Phase 1）应优先使用薄 stdio 桥（`mnemosyne mcp`）从 OS 凭据存储注入令牌，避免凭据落盘或进入项目文件。[Google MCP 指南](https://antigravity.google/docs/mcp/)
- **ACP 与 Headless**。ACP v1 通过 stdio 连接编辑器与 runtime；协商 capabilities 后才能向会话传入 HTTP MCP，Google 文档说明相关编辑器路径需 process-per-session。取消请求后应等待对应 prompt 的终态。Headless 是单独的程序化路径，也受登录、权限、账户政策约束。当前条款第 6 节描述了受支持的原版 runtime 集成方式与限制，企业协议可能另有约定。未实测登录后的权限、取消、配额、已有桌面会话接管或跨厂商派发。[Google ACP](https://antigravity.google/docs/ide/extensions/acp/) · [Headless](https://antigravity.google/docs/cli/headless/) · [ACP 会话](https://agentclientprotocol.com/protocol/v1/session-setup) · [ACP 取消](https://agentclientprotocol.com/protocol/v1/prompt-turn) · [Google 条款](https://antigravity.google/terms/)
