# 平台与客户端兼容性

核对日期 2026-12-06。PASS 仅覆盖该行列出的操作。NOT RUN 表示尚无运行证据；文档声明只用于选路。

| 平台 | 目标 | 原生构建与协议测试 | 官方客户端/桌面 |
|---|---|---|---|
| Windows x86_64 | Tier 1，MSVC | PASS，本机 25H2 build 26200、rustc 1.96.0。托管 windows-2022 尚未运行 | Codex App Server 已调用；见下表 |
| Linux x86_64 | Tier 1，GNU | ubuntu-22.04 托管作业 NOT RUN | NOT RUN |
| macOS ARM64 | Tier 1，Apple Silicon | macos-15 托管作业 NOT RUN | NOT RUN |
| Windows ARM64、Linux ARM64、macOS x86_64 | Tier 2 | NOT RUN | NOT RUN |
| WSL2 | 同环境和 Windows 跨环境分别验证 | 专项不计入原生 Linux runner；详见[验收报告](phase-0.md) | NOT RUN |

## 厂商接入证据

| 形态 | 协议、认证和操作 | 验证范围 |
|---|---|---|
| Codex CLI 0.173.0 / App Server，Windows x64 | App Server 的 stdio 是驱动通道，runtime 到探针使用 Streamable HTTP 和环境变量 bearer。独立配置，临时只读线程，无模型 turn | PASS，发现工具并返回与参考客户端一致的运行实例 UUID |
| Codex Desktop | 官方 MCP 配置、插件和规则的运行行为按客户端与版本复验 | 桌面界面加载、工具批准、规则和账户登录 NOT RUN |
| Antigravity CLI 1.5.25，Windows x64 | 安装器校验 SHA-512，Google LLC 可执行文件签名有效。临时 agy 配置及 ACP v1 传入 HTTP 端点、短期 bearer 和专属回执头 | PASS，列出端点、协商 HTTP MCP、创建会话；同一 Rust 进程收到该客户端已认证的成功请求。模型调用 probe_health、返回 UUID、账户登录与工具审批 NOT RUN |
| Antigravity Desktop 2.38.0.0，Windows x64 | 已核对 Google LLC 有效签名。官方入口为 Customizations → Installed → MCP Servers | 桌面界面连接、规则和账户登录 NOT RUN |
| 两个独立协议测试客户端，Windows x64 | 各自协商 MCP 2025-11-25，发送 initialized、tools/list、tools/call，传同一短期 bearer | PASS，返回相同实例 UUID；只为该旧版协议路径提供证据 |

本项目不读取厂商凭据来判定账户状态。上述两个官方 runtime 的测试按顺序访问同一个存活的 Rust 进程。[复测命令](development.md)

## 官方接口核验

- **MCP 和 rmcp**。最新规范列出 stdio 和 Streamable HTTP，2026-07-28 采用按请求携带协议元数据，并给出早期握手兼容规则。SDK 主线和发布版可存在差异。本轮锁定 crates.io 的 rmcp 3.12.1，以运行结果分别记录协议路径。[MCP 规范](https://modelcontextprotocol.io/specification/latest/basic/transports) · [rmcp 3.12.1](https://docs.rs/rmcp/3.12.1/rmcp/)
- **Codex**。CLI 支持 stdio 与 Streamable HTTP，URL 服务器可用 bearer_token_env_var；App Server 可通过专用方法发现 MCP 并直接调用。SDK 是后期程序化集成候选。运行模型仍依赖官方认证、对应计划及配额；本轮未测试账号授权、恢复、模型取消或远程工作区。禁止共用凭据、绕过限制。[MCP](https://developers.openai.com/codex/mcp) · [App Server](https://learn.chatgpt.com/docs/app-server) · [SDK](https://learn.chatgpt.com/docs/codex-sdk) · [认证](https://learn.chatgpt.com/docs/auth) · [个人条款](https://openai.com/policies/terms-of-use/)
- **插件、规则与 Hook**。Codex 官方打包页列出根目录 plugin.json、mcp.json 与兼容旧布局，Hook 可通过 hooks/hooks.json 声明。AGY 支持 plugin.json 或 .antigravity-plugin/plugin.json、mcp_config.json、skills、rules 与 hooks.json。AGY PostToolUse 不提供完整工具输出。两端的安装信任、工作区信任、SessionStart/PostToolUse 等事件能否触发以及规则加载均需按安装版本实测。正式插件和 Hook 退出语义尚未验收。[Codex 插件](https://developers.openai.com/plugins/build/plugins) · [Codex Hooks](https://developers.openai.com/codex/hooks) · [AGY 插件](https://antigravity.google/docs/build-plugins/) · [AGY 规则](https://antigravity.google/docs/rules-workflows/)
- **Antigravity MCP**。CLI 文档支持工作区 .agents/mcp_config.json、serverUrl 与 headers，或 stdio 的 command/args。agy mcp list 可以列出配置；完成握手、发现工具和调用成功各需独立证据。工具授权继续使用官方 runtime 的审批。生产凭据需另选受保护的注入方式，不能提交到项目文件。[Google MCP 指南](https://antigravity.google/docs/mcp/)
- **ACP 与 Headless**。ACP v1 通过 stdio 连接编辑器与 runtime；协商 capabilities 后才能向会话传入 HTTP MCP，Google 文档说明相关编辑器路径需 process-per-session。取消请求后应等待对应 prompt 的终态。Headless 是单独的程序化路径，也受登录、权限、账户政策约束。当前条款第 6 节描述了受支持的原版 runtime 集成方式与限制，企业协议可能另有约定。未实测登录后的权限、取消、配额、已有桌面会话接管或跨厂商派发。[Google ACP](https://antigravity.google/docs/ide/extensions/acp/) · [Headless](https://antigravity.google/docs/cli/headless/) · [ACP 会话](https://agentclientprotocol.com/protocol/v1/session-setup) · [ACP 取消](https://agentclientprotocol.com/protocol/v1/prompt-turn) · [Google 条款](https://antigravity.google/terms/)
