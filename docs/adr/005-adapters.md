# ADR-005 · 客户端能力及降级

- **状态**：`accepted`（2026-12-06 负责人批准）

## 背景与约束

OpenAI Codex 与 Google Antigravity（AGY）在 CLI、桌面 App、插件打包格式、规则加载、生命周期 Hooks 以及程序化控制接口（Codex App Server / SDK、AGY ACP / Headless）上具有不同的能力边界、命名限制与演进节奏。若将特定厂商的私有配置、实验性接口或未实测的文档声明直接耦合进核心业务层，一旦上游客户端升级或某项机制在特定 OS/桌面形态下不可用，整个共享记忆系统将随之失效。

## 候选方案

1. 在核心服务中内嵌厂商特定会话解析、强依赖自动 Hooks 捕获对话，并根据文档对桌面端/其他系统做乐观支持假设（违反解耦与证据先于声明原则）。
2. 保持原有分层架构：明确分离 MCP、Plugin、Hooks 与 ACP/App Server 职责，将厂商差异严格隔离在外围适配器/插件边界，坚持按版本实测记录能力矩阵（未测标 `unknown`），并为缺失能力提供确定性降级路径（推荐）。

## 决定

1. **保持四类接入机制的独立职责**：
   - **MCP（核心共享记忆通道）**：提供跨厂商一致的结构化工具契约（Phase 1 核心闭环依赖客户端主动或受引导调用同一本地 Daemon 的 MCP 工具）。
   - **Plugin / Rule / Skill（原生包装与引导层）**：按各厂商当期官方规范独立打包配置入口与工作流指引（不人为强造统一的插件 manifest，也不将本仓库研发专用的 `AGENTS.md` 注入普通用户项目）。
   - **Hooks（生命周期辅助层，Phase 2）**：仅在客户端版本实测支持且用户启用时，辅助触发会话恢复提示或检查点提醒；Hooks 不持有权威状态，服务端仍独立执行全部认证、项目授权与输入校验。
   - **ACP / Headless / Codex App Server / SDK（程序化执行层，Phase 4）**：面向受控的独立子进程或编辑器协议会话执行委派任务，**严禁将独立 CLI/ACP 会话伪称为对既有桌面 App 前台会话的自动唤醒或双向聊天接管**。
2. **严格的厂商适配器隔离边界**：
   - 所有厂商专用配置格式、Hook stdin/stdout JSON 结构、SDK 类型、实验性 RPC 字段（如 Codex App Server 特定方法）与插件工具名映射，必须严格限制在外围 `plugins/` 或 `adapters/` 边界内。
   - **严禁厂商专用适配器侵入核心领域层（`crates/core` / `crates/memory` / `crates/storage`），严禁任何插件脚本、Hook 或适配器绕过 Daemon 直接读写 SQLite 数据库**。
3. **能力矩阵实证记录与 `unknown` 铁律**：
   - [平台与客户端兼容性矩阵](../compatibility.md) 必须记录**实际测试的操作系统、客户端形态（CLI vs Desktop App）、精确版本号、传输层、认证方式与具体操作证据**（严格区分：配置识别、连接握手、工具发现、模型实际调用与 UI 权限审批）。
   - 能力状态仅使用 `supported`、`unsupported`、`unknown`：**未经目标平台与对应客户端版本实际运行验证的能力一律保持 `unknown`（测试记录标 `NOT RUN`），严禁根据官方文档描述、CLI 实测结果或相似客户端行为推断桌面 UI 或其他操作系统“已通过”**。
   - Phase 0 已实测的客户端硬约束直接纳入后续插件实现规范：包括 Antigravity 插件工具全名 `mcp_<plugin>_<server>_<tool>` **64 字符硬上限**、原生插件 `hooks.json` 须置于插件根目录、Hook 命令应指向独立二进制/脚本以避免跨平台 shell 引号转义破坏，以及独立 `.agents/mcp_config.json` 不被 `agy mcp list` 识别等边界。
4. **确定性降级策略**：
   - 当目标客户端不支持自动 Hooks、特定 Hook 事件受限（如 AGY `PostToolUse` 不含完整工具输出）、Hook 执行失败或用户禁用自动化时，工作流必须无损降级至 **Skill 显式引导、Agent/用户手动调用 MCP 工具或直接执行 `mnemosyne` CLI**，确保共享记忆读写与检查点恢复核心能力始终可用。
   - 当客户端仅支持 `stdio` 或其 HTTP MCP 配置会导致静态令牌明文落盘时，统一采用 `mnemosyne mcp` `stdio` 薄桥接入同一本地 Daemon（见 [ADR-002](002-transport.md) 与 [ADR-006](006-security.md)）。
5. **阶段节奏保持不变**：
   - Phase 1 聚焦单 Daemon 共享记忆 MVP 与双端基础 MCP/插件接入；Phase 2 引入可用 Hooks 与交接 Skill；**完整的程序化多 Agent 任务调度、租约/fencing 状态机、隔离 Git Worktree 执行以及 ACP / Codex App Server / Headless 适配器仍严格安排在 Phase 4**，不在 Phase 1 提前实现。

## 待验证条件与后果

- **Phase 0 已验证范围**：已在 Windows x86_64 真机实测 Codex CLI `0.173.0`（App Server）与 Antigravity CLI `1.5.25`（ACP v1 及 Headless `-p` + 工作区插件/`AGENTS.md`/Skill/`SessionStart` Hook）访问同一本地 Rust 探针并返回一致实例 UUID（详见 [兼容性矩阵](../compatibility.md)）。
- **后续阶段仍需实测验证的条件**：
  1. Codex Desktop App 与 Antigravity Desktop App 在用户授权下的 UI 挂载、工具审批与会话隔离实测（当前保持 `unknown` / `NOT RUN`）。
  2. Linux x86_64 与 macOS ARM64 真机上的 Codex / Antigravity 官方客户端实测（托管 CI 仅覆盖原生构建与 Wire 协议 smoke test）。
  3. Phase 2 中 Codex 官方插件/Hooks 以及 Antigravity `PreToolUse`、`PostToolUse`、`Stop` 事件的精确退出码、超时与失败回退行为。
  4. Phase 4 中 ACP `session/cancel` 取消终态收敛、Codex App Server 演进兼容性及配额/速率限制错误映射。
