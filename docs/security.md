# 威胁模型与安全边界

Mnemosyne 面向个人单用户本地开发环境，信任边界位于**当前 OS 用户下受授权与未授权的本地进程、跨源浏览器请求、工作区配置文件、不可信记忆/工具负载、跨项目边界与外部依赖供应链**之间。本项目不宣称能防御已获得当前操作系统用户完整控制权（如进程内存调试、`ptrace`/注入或同用户密钥环直接读取权限）的攻击者。

本文严格区分 **Phase 0 探针已实现并实测验证的边界** 与 **经 [ADR-001～007](adr/README.md) 批准、待后续阶段落地验收的生产安全契约**，不将规划能力宣称为已实现功能。

## 1. Phase 0 探针已实现并验证的边界（`crates/probe` 现状）

Phase 0 的受保护资产仅包含短生命周期本机 Bearer 令牌、进程实例 UUID 与随机环回监听端点；探针不含 SQLite、文件系统读写、外部命令执行、遥测或云端调用。

| 威胁面 | Phase 0 实现与实测证据 |
|---|---|
| 未授权本地进程访问 | 启动时强制要求 64 位十六进制字符串（由调用方 CSPRNG 生成 32 字节秘密）；每次请求对单一 `Authorization` 头执行恒时字节比较（`subtle::ConstantTimeEq`），缺失、错误或重复 `Authorization` 头均返回 `401`（`tests/probe.mjs` 实测通过）。 |
| 浏览器跨源请求或 DNS 重绑定 | 仅绑定 IPv4 loopback（`127.0.0.1:0`），严格白名单校验绑定 `Host`（连 `localhost:<port>` 亦拒绝），并拒绝任何携带 `Origin`（含 `Origin: null`）的请求；非法 `Host`/`Origin` 返回 `403`，非 `POST` 返回 `405`（实测通过）。 |
| 大请求与并发拥塞 | 请求体流式读取上限 16 KiB，超限返回 `413`；已认证请求最多并发 16 个（超出返回 `429`），单请求超时 5 秒（`408`）。注：当前尚未配置底层 HTTP/1.1 header 读取超时与内核 TCP 连接数上限，列为 Phase 1 必补项。 |
| 越权访问文件、命令或项目 | 探针仅暴露只读 `probe_health` 并返回当前进程实例 UUID，无路径参数、工作区注册、任意命令执行或厂商私有会话读取接口。 |
| 凭据落盘或进入模型上下文 | 探针仅从进程环境变量读取秘密，`stdout` 仅输出端点 URL，`stderr` 可选回执仅输出固定文本（不含请求体、请求头或令牌）。测试脚本使用隔离临时目录并在退出时销毁，不向模型发送项目源码。 |
| 供应链与构建漂移 | 锁定 Rust `1.96.0`、`rmcp =3.12.1` 与 `Cargo.lock`；[deny.toml](../deny.toml) 强制许可证/注册表源/通配符检查，CI `audit` 作业实跑 `cargo-deny` 与 `cargo-audit`，第三方 GitHub Actions 全量 40 位 Commit SHA 锁定（[ADR-007](adr/007-release.md)）。 |

## 2. 已批准 ADR 锁定的生产安全契约（Phase 1+ 准入与验收边界）

以下边界已由项目负责人在 [ADR-002](adr/002-transport.md) 至 [ADR-006](adr/006-security.md) 中正式批准，将在对应阶段实现并通过负向安全测试验收：

| 威胁与风险领域 | 已批准架构约束（待对应阶段实现与测试） | 关联 ADR |
|---|---|---|
| 多实例脑裂、PID 复用与端点劫持 | 每个数据目录仅允许一个持有 OS 内核级排他文件锁的 Daemon（**禁止仅靠 PID 文件**）；端点发现元数据（不含明文令牌）必须存于受保护运行时目录（Unix `0700`/`0600`、Windows 当前用户独占 ACL）并原子更新；非正常退出后仅允许取得单例锁的新 Daemon 接管失效端点；默认严格维持 `127.0.0.1` 监听，不扩大网络暴露面。 | [ADR-002](adr/002-transport.md) |
| 客户端配置明文泄密、令牌轮换与 WSL2 跨界 | `mnemosyne mcp` `stdio` 薄桥无业务状态、不直连数据库，从 OS 安全凭据存储（Windows Credential Manager / macOS Keychain / Linux Secret Service）或无桌面 Linux `0600` 受保护秘密文件注入凭据，彻底消除 `mcp_config.json` 静态令牌明文落盘；支持令牌轮换与单次重读防风暴；WSL2 跨界优先经 Interop 调用宿主 `mnemosyne.exe mcp`，禁止跨 OS 直接共用 SQLite WAL 文件。 | [ADR-002](adr/002-transport.md)、[ADR-006](adr/006-security.md) |
| 存储队列耗尽、半途中断与不一致备份 | 专用数据库线程前设固定容量有界通道，满载立即背压拒绝（`UNAVAILABLE`/`RATE_LIMITED`）；超时/取消未提交语句原子 `ROLLBACK`；`COMMIT` 成功后即便客户端断连仍保持已提交状态并靠幂等键去重；备份强制使用 SQLite 在线备份机制，禁止直接拷贝活跃 WAL 主库。 | [ADR-003](adr/003-storage.md) |
| 身份冒充、路径穿越与跨项目越权 | 服务端统一生成 `project_id`、`workspace_id`、`memory_id`、`principal_id`、`agent_id`、`session_id` 与 `revision`，禁止将路径、目录名、Git remote 或厂商会话 ID 作为全局项目身份；工作区路径经 PAL 规范化并校验符号链接/目录联接；跨项目访问完全由服务端认证与分项目授权表独立控制；幂等键按 `(project_id, principal_id, operation, key)` 隔离并拒绝同键异参冲突。 | [ADR-004](adr/004-identity.md) |
| 提示词注入与虚假已验证证据 | 记忆来源（`user` / `agent_report` / `tool_evidence`）与验证状态分离，**严禁将 `agent_report` 直接视为 `verified`**；所有记忆与外部工具结果均属**不可信数据**，不得覆盖系统权限、安全边界或 `AGENTS.md` 规范，亦不得触发自动命令执行或数据外发。 | [ADR-004](adr/004-identity.md) |
| 物理清除不彻底与索引/日志/备份残留 | 区分归档、软删除与仅限管理权限（`admin` scope + 确认）的彻底清除（Purge）；Purge 单事务物理擦除主记录、全部 `memory_revisions` 及 FTS5/向量索引并回收残留页；运行日志绝不记录正文，`events` 审计表仅保留不含正文的脱敏擦除记录（tombstone）；明确提示用户按需轮换或销毁既有离线备份包。 | [ADR-004](adr/004-identity.md) |
| 厂商适配器耦合与未验证能力误信 | 厂商私有插件、Hooks 与 Phase 4 ACP/App Server 适配器严格隔离在外围边界，严禁侵入核心层或绕过 Daemon 直连 SQLite；未实测能力一律标 `unknown`；Hook 失败或缺失时安全降级至 Skill/手动 MCP/CLI，服务端始终独立鉴权。 | [ADR-005](adr/005-adapters.md) |
