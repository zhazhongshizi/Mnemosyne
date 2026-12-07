# ADR-006 · 本地通信、凭据管理与输入边界

- **状态**：`accepted`（2026-12-06 负责人批准）

## 背景与约束

本机其他进程、浏览器跨源/DNS 重绑定、恶意工作区配置文件以及注入式记忆内容均构成真实威胁。Phase 0 实测进一步表明：Codex 支持通过 `bearer_token_env_var` 从环境变量注入 HTTP Bearer，但 Antigravity 的 `mcp_config.json` 若直接配置 HTTP 静态 `headers`，会导致长期令牌以明文形式落盘；同时 WSL2 默认 NAT 模式下无法直接访问 Windows 宿主 `127.0.0.1`。

## 候选方案

1. 仅保留本机 HTTP 端点，要求各客户端在 JSON 配置文件中写入静态 Bearer 令牌（存在凭据明文落盘及项目文件泄露风险）。
2. 保留受认证的本机 HTTP 服务，同时确立 `mnemosyne mcp` stdio 薄桥作为标准接入路径，统一由 OS 安全存储/受控无桌面回退机制管理凭据，并在 WSL2 下优先经 Interop 调用宿主原生薄桥（推荐）。

## 决定

1. **双标准接入与单写入者**：
   - 保留受认证的本机 IPv4 loopback（`127.0.0.1`）Streamable HTTP 服务，强制恒时 Bearer 校验、严格 `Host` 白名单、拒绝任意 `Origin`、限制请求体大小/并发数/处理超时。
   - 将 **`mnemosyne mcp` stdio 薄桥**确立为标准接入方式之一（适用于仅支持 stdio 或避免在 JSON 配置中保存静态令牌的客户端，包括 Antigravity）。薄桥仅负责本地协议转发与凭据注入，**Daemon 始终保持 SQLite 数据库的唯一业务写入所有权**。
2. **操作系统凭据存储与无桌面 Linux 替代策略**：
   - 优先使用 OS 原生安全凭据存储（Windows Credential Manager、macOS Keychain、Linux Secret Service / `libsecret`）。
   - 针对**无桌面 Linux 环境**（无头服务器、SSH、容器、纯 WSL2 等无 D-Bus Secret Service 场景），明确采用分级替代策略：优先将令牌存放在用户独占权限的运行时/数据目录文件（目录 `0700`、文件 `0600`，优先 `$XDG_RUNTIME_DIR/mnemosyne/`，不可用时回退至 `$XDG_DATA_HOME/mnemosyne/`），或由调用方通过受控进程环境变量注入；必要时可作为后续可选增强评估 Linux 内核 keyring（`keyutils`）。**严禁**将凭据写入项目配置文件、命令行参数（`argv`）或日志。
3. **WSL2 跨边界策略**：
   - 同环境运行优先（纯 Windows 或纯 WSL2 独立 Daemon）。
   - 需要从 WSL2 访问 Windows 宿主 Daemon 时，优先通过 **WSL2 Interop 直接调用 Windows 原生薄桥（`mnemosyne.exe mcp`）**，利用宿主网络命名空间与 Windows 凭据存储直连宿主 `127.0.0.1`；**禁止**自动监听 `0.0.0.0`/非环回网卡、修改 Windows 防火墙或改写用户 `.wslconfig`，**禁止**跨 OS 直接共用同一 SQLite WAL 文件。
4. **阶段边界**：
   - Phase 0 仅确定本设计契约并以探针验证本机 HTTP 安全边界（缺失/错误/重复 `Authorization` → `401`，非法 `Host`/`Origin` → `403`，非 `POST` → `405`，超限请求体 → `413`）。
   - 生产级 `mnemosyne mcp` 薄桥、OS 凭据存储集成、分项目授权撤销与路径规范化留待 Phase 1 实现，不在 Phase 0 提前开发。

## 后果与验证

- [Phase 1C.1 凭据契约](../phase-1c1.md)分别定义实例管理员和普通 Agent 的 Bearer 格式、OS 安全存储条目、SQLite 验证值与重启语义。stdio 必须显式指定 Agent 凭据选择器。历史管理探针需要显式的 `--admin-probe`。
- Antigravity 等客户端在 Phase 1 可通过 `mnemosyne mcp` 接入，彻底消除 `mcp_config.json` 明文静态令牌风险，同时保留 HTTP 直连能力供支持环境变量注入的客户端使用。
- 生产 Daemon 在 Phase 1 仍需补齐 HTTP/1.1 header 读取超时、TCP 连接上限及结构化脱敏审计日志（见 [威胁模型](../security.md)）。
- 详细传输协议、每数据目录单例锁、受保护端点发现、断线重连与凭据轮换机制见已批准的 [ADR-002](002-transport.md)。
