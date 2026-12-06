# Phase 1B 守护进程、跨平台生命周期与安全通信层验收报告

> 报告日期：2026-12-06  
> 前置门禁：[Phase 0 收尾报告](phase-0-final.md)（Run `47618082934`） · [Phase 1A 存储与检索验证报告](phase-1a.md)（提交 `f4393ca` / `e500836` · Run `47620847208` / `47621683830` 4/4 通过，选型已由项目负责人正式批准锁定）  
> Phase 1B 代码实测基线提交：`ae6c04c64772f4f34c9e156ff75793ac1189f180` · GitHub Actions Run `47640416871`（4/4 作业全部通过）  
> 关联架构记录：[ADR-002 本地传输、单例与客户端附着](adr/002-transport.md) · [ADR-003 SQLite 驱动、恢复和检索](adr/003-storage.md) · [ADR-005 厂商适配器](adr/005-adapters.md) · [ADR-006 安全存储与脱敏](adr/006-security.md)

---

## 1. 阶段目标、架构分层与模块变更说明

### 1.1 前置门禁核验与架构同步

在进入 Phase 1B 开发前，已核实 Phase 1A 远端提交（代码提交 `f4393ca88955e742cdc788365b5055a3a5edcb31` 对应 Run `47620847208`、报告提交 `e5008364d213a590f8920f85e45473160db1cebc` 对应 Run `47621683830`）三平台原生 CI 与安全审计均已通过，并将项目负责人正式批准的存储与全文检索选型同步锁定至 [`docs/adr/003-storage.md`](adr/003-storage.md)、[`docs/adr/README.md`](adr/README.md)、[`PLAN.md`](../PLAN.md) 及 [`docs/phase-1a.md`](phase-1a.md)：

- `rusqlite 0.43.0` + `bundled` SQLite `3.54.1`（不切换至 `sqlx`）；
- 专用数据库线程、有界请求通道、背压、`ExecutionGate` + `progress_handler` 超时/取消门控；
- WAL、外键强制、单版本显式事务迁移、SQLite Online Backup API 与强杀崩溃恢复；
- `FTS5 trigram` 主索引 + 参数化转义短关键词（`< 3` Unicode 字符）精确子串回退；
- 生产检索必须强制实施项目级隔离、查询执行时间上限与结果数量上限（保留至 Phase 1C 记忆引擎落地验收）。

### 1.2 Phase 1B 分层架构与新增模块

本阶段严格遵守边界，构建了最小生产级单实例 Daemon、跨平台抽象层（PAL）、受认证本地 HTTP 控制与 MCP 端点，以及零数据库依赖的无状态 `mnemosyne mcp` `stdio` 薄桥，**未提前实现**项目/记忆 CRUD、修订与证据模型、向量检索/NPU、自动 Hooks、多 Agent 调度或 GUI：

```text
+-----------------------+      stdio (pure JSON-RPC 2.0)      +------------------------+
| Official Agent Client | <---------------------------------> |  mnemosyne mcp         |
| (Host or WSL2 Guest)  |                                     |  (crates/bridge)       |
+-----------------------+                                     |  - zero rusqlite dep   |
                                                              |  - zero business state |
+-----------------------+                                     +-----------+------------+
| mnemosyne CLI         |                                                 |
| start/stop/status/... | -------------------+                            | 127.0.0.1 HTTP/1.1
+-----------------------+                    |                            | Bearer <256-bit>
                                             v                            v
                             +--------------------------------------------------------+
                             |              Mnemosyne Singleton Daemon                |
                             |                   (crates/daemon)                      |
                             |  - OS kernel exclusive DataDirLock (crates/platform)   |
                             |  - Host/Origin/Bearer/Slowloris/Conn/InFlight guards   |
                             |  - /mcp (rmcp 3.12.1: daemon_health) & /control/v1/*   |
                             |  - Sole owner of StorageWorker (crates/storage)        |
                             +--------------------------------------------------------+
```

| 模块 / 路径 | 职责与边界约束 |
|---|---|
| [`crates/protocol`](../crates/protocol/src/lib.rs) | 零平台依赖协议契约：`EndpointMetadata`（`schema_version = 1`，**严禁包含任何凭据明文**）、`CONTROL_PROTOCOL_VERSION = "1.0"`、`check_version_compatibility`（同主版本容忍次版本差异，跨主版本快速失败返回 `UNSUPPORTED`）、统一 `ErrorCode` 与控制面响应 DTO（显式声明 `project_memory_crud: false`）。 |
| [`crates/platform`](../crates/platform/src/lib.rs) | 平台抽象层（PAL）：集中隔离全部 `cfg(unix)` / `cfg(windows)` 系统差异，提供 [`DataDirLock`](../crates/platform/src/lock.rs) 内核文件锁、[`fs_sec`](../crates/platform/src/fs_sec.rs) 目录/文件权限与 Windows SDDL DACL 校验、[`credentials`](../crates/platform/src/credentials.rs) 跨平台安全凭据抽象、[`endpoint`](../crates/platform/src/endpoint.rs) 原子端点读写、[`process`](../crates/platform/src/process.rs) 无句柄泄漏后台拉起，以及 [`wsl`](../crates/platform/src/wsl.rs) Windows ↔ WSL2 工作区路径映射。 |
| [`crates/daemon`](../crates/daemon/src/lib.rs) | 单实例本地守护进程：按严格顺序执行私有目录校验 → OS 排他锁获取 → 陈旧端点检测接管 → `StorageWorker` 启动与迁移 → 安全凭据初始化 → `127.0.0.1` 绑定 → 原子发布 `endpoint.json`；内置 Slowloris 请求头超时、TCP 连接数信号量、并发信号量、请求体上限、恒时 Bearer 校验、`daemon_health` MCP 工具及 `/control/v1/{status,token/rotate,token/revoke,shutdown}`。 |
| [`crates/bridge`](../crates/bridge/src/lib.rs) | 控制面客户端与无状态 `mnemosyne mcp` `stdio` 薄桥：**编译期零 `rusqlite` / `mnemosyne-storage` 依赖**，直连 `TcpStream`（绕过系统 `HTTP_PROXY`），严格区分 `PreConnect`（0 字节发出）与 `PostSend`（字节已发出），支持 401 单次凭据重读、Daemon 重启自动重握手、`notifications/cancelled` 与 `stdin` EOF 干净退出。 |
| [`apps/mnemosyne`](../apps/mnemosyne/src/main.rs) | 跨平台统一 CLI 入口（`daemon`、`start`、`stop`、`status`、`doctor`、`token rotate`、`token revoke`、`mcp`、`wsl-path`），提供 `--data-dir`、`--runtime-dir`、`--credential-backend` 与 `--json` 结构化输出。 |
| [`crates/probe`](../crates/probe/src/main.rs) | 原封不动保留 Phase 0 连接探针，`tests/probe.mjs` 持续回归通过。 |

### 1.3 对 Phase 1A `crates/storage` 的最小扩展说明与完整回归验证

为使 `crates/daemon` 在**不直接引入 `rusqlite` 依赖**（保持存储封装边界）的前提下管理数据库生命周期并持久化记录实例启动与异常恢复审计信息，对 [`crates/storage`](../crates/storage/src/lib.rs) 仅做了 **46 行纯增量扩展**（未修改任何既有 Phase 1A 核心机制）：

1. 在 [`crates/storage/src/migration.rs`](../crates/storage/src/migration.rs) 新增最小引导迁移常量 `DAEMON_BOOTSTRAP_MIGRATIONS`（v1 `daemon_boot_log` 表，记录 `instance_id`、`protocol_version`、`recovered_stale_instance` 与 `started_at_unix_ms`）。
2. 在 [`crates/storage/src/worker.rs`](../crates/storage/src/worker.rs) 为 `StorageHandle` 新增类型化异步方法 `record_daemon_boot(...)`，复用既有的 `write_tx`（`BEGIN IMMEDIATE` + `ExecutionGate`）写入引导记录。

**回归验证**：Phase 1A 原有的全部 14 项单元/集成测试（`sqlite_validation` 10 项、`crash_recovery` 2 项、`fts_validation` 2 项）及 `--release` `phase1a_bench` 基准测试在 Windows 11 本机与三平台原生 CI 上 **100% 原样回归通过**。

### 1.4 新增依赖与供应链审计

[`Cargo.lock`](../Cargo.lock) 由 Phase 1A 的 126 个锁包增至 227 个锁包（含新增的 5 个内部 Workspace 包）：

| 直接新增外部包 | 用途说明 | 平台范围 | SPDX 许可证 |
|---|---|---|---|
| `clap 4.6.10` | `mnemosyne` CLI 子命令与 `OsString` 参数解析 | 全平台纯 Rust | `MIT OR Apache-2.0` |
| `keyring 4.2.0` | 统一封装 Windows Credential Manager、macOS Keychain 与 Linux Secret Service | 隔离于 `crates/platform` | `MIT OR Apache-2.0` |
| `getrandom 0.4`、`sha2 0.11` | OS CSPRNG 256 位令牌生成、规范路径 SHA-256 账户名派生 | 全平台 | `MIT OR Apache-2.0` |
| `windows-sys 0.101.0` | Win32 SDDL/DACL 安全描述符与 `SetHandleInformation` | 仅 `cfg(windows)` | `MIT OR Apache-2.0` |
| `libc 0.2` | POSIX `geteuid()` 有效用户校验 | 仅 `cfg(unix)` | `MIT OR Apache-2.0` |
| `hyper 1`、`hyper-util 0.1`、`http 1`、`http-body-util 0.1`、`bytes 1`、`tokio-util 0.7` | 显式控制 HTTP/1.1 `header_read_timeout` 与零代理直连客户端（Phase 0 已作为 `axum`/`rmcp` 传递依赖存在） | 全平台 | `MIT` / `MIT OR Apache-2.0` |

- **淘汰传染性许可证依赖说明**：初期评估目录库 `directories` 时发现其传递引入 `MPL-2.0` 许可证的 `option-ext`，违反 [`deny.toml`](../deny.toml) 策略；遂在 [`crates/platform/src/paths.rs`](../crates/platform/src/paths.rs) 中使用纯标准库实现了三平台规范用户目录解析（Windows `%LOCALAPPDATA%`、macOS `~/Library/Application Support`、Linux `$XDG_DATA_HOME` / `$XDG_RUNTIME_DIR`），保持全树 100% 宽松许可证。
- **CI 审计实测（Run `47640416871` / Job `146053284674`）**：
  - `cargo deny check`：`advisories ok, bans ok, licenses ok, sources ok`（同时启用了内部路径依赖显式版本声明，满足 `wildcards = "deny"`）。
  - `cargo audit`：对照 1,617 条 RustSec 通告扫描全部 227 个锁包，**0 安全漏洞**；存在 3 条来自 `keyring 4.2.0` Linux D-Bus 传递依赖（`zvariant 5.15.1`、`zbus_names 4.3.5`、`zvariant_derive 5.15.1`，`RUSTSEC-2026-0370/0371/0372`）的 `unmaintained` 维护状态提示（当前上游尚无替代升级版，已在第 8 节列入后续跟踪项）。

---

## 2. 平台专用实现、PAL 抽象边界与 `unsafe` 审查

核心业务包（`crates/protocol`、`crates/storage`、`crates/bridge`）及 CLI 入口（`apps/mnemosyne`）**不含任何 OS 专有 API 调用**；`crates/daemon` 仅在退出信号监听处包含 1 处 `cfg(unix)` `SIGTERM` 分支，其余平台差异 100% 收敛于 [`crates/platform`](../crates/platform/src/lib.rs)：

| 平台能力 | Windows (`x86_64-pc-windows-msvc`) | Linux (`x86_64-unknown-linux-gnu`) | macOS (`aarch64-apple-darwin`) |
|---|---|---|---|
| **每数据目录排他锁**（[`lock.rs`](../crates/platform/src/lock.rs)） | Rust 1.96 标准库 `File::try_lock()`（底层 `LockFileEx` 非阻塞排他锁），进程强杀后由 NT 内核自动释放 | `File::try_lock()`（底层 `flock(LOCK_EX \| LOCK_NB)`），`SIGKILL` 后由内核自动释放文件描述符锁 | 与 Linux 一致（`flock`） |
| **私有目录与秘密文件保护**（[`fs_sec.rs`](../crates/platform/src/fs_sec.rs)） | 拒绝符号链接与重解析点（`FILE_ATTRIBUTE_REPARSE_POINT`，防 NTFS Junction 劫持）；施加受保护 SDDL DACL `D:PAI`（剥离继承，仅允许当前用户 SID、`SYSTEM`、`Administrators`），校验拒绝 `Everyone` 等任意额外允许 ACE | 拒绝符号链接；校验 `meta.uid() == geteuid()` 且 `(mode & 0o077) == 0`（目录 `0700`、文件 `0600`）；对已存在但权限过宽的目录直接报 `PermissionTooBroad`，绝不静默篡改 | 与 Linux 一致（UID + `0700`/`0600` + 拒绝符号链接） |
| **安全凭据存储与无桌面降级**（[`credentials.rs`](../crates/platform/src/credentials.rs)） | 优先 Windows Credential Manager（含写后回读校验）；受控策略或不可用时仅回退至通过 SDDL DACL 强校验的 `auth.token` | 优先 D-Bus Secret Service（含写后回读校验）；无桌面/锁死密钥环环境自动降级至经 `0700`/`0600` + UID 强校验的 `auth.token`；若文件系统（如 `0777` 挂载盘）无法满足 `0600` 则立即失败阻断 | 优先 macOS Keychain；无交互会话（如托管 CI）安全回退至 `0700`/`0600` `auth.token` |
| **无管道继承的后台守护拉起**（[`process.rs`](../crates/platform/src/process.rs)） | 纯 `argv` 启动，`CREATE_NO_WINDOW \| CREATE_NEW_PROCESS_GROUP`，并在 `spawn` 前对父进程标准流调用 `SetHandleInformation(..., HANDLE_FLAG_INHERIT, 0)`，防止 `CreateProcessW(bInheritHandles=TRUE)` 继承 `Command::output()` 管道导致父进程阻塞挂起 | 纯 `argv` 启动，`CommandExt::process_group(0)` + `Stdio::null()` | 与 Linux 一致 |
| **WSL2 路径映射与探测**（[`wsl.rs`](../crates/platform/src/wsl.rs)） | 双向纯函数转换 `D:\Apps\Mnemosyne` ↔ `/mnt/d/Apps/Mnemosyne` 及 `\\wsl.localhost\<distro>\...` ↔ Linux 根路径，拒绝 `..` 穿越与盘符相对路径 | 自动检测 `WSL_DISTRO_NAME`、`WSL_INTEROP` 与 `/proc/sys/fs/binfmt_misc/WSLInterop` | 返回非 WSL 状态，纯函数路径映射单测照常运行 |

**`unsafe` 代码最小化与不变量审计**（全仓仅存在于 `crates/platform` 的 3 个受控模块内，`crates/daemon`、`crates/bridge`、`crates/storage`、`crates/protocol`、`apps/mnemosyne` 均为 **0 `unsafe`**）：
1. [`crates/platform/src/credentials.rs`](../crates/platform/src/credentials.rs)：仅对栈/结构体自有的固定数组 `[u8; 32]` / `[u8; 64]` 元素执行 `std::ptr::write_volatile(slot, 0)` 擦除内存秘密。
2. [`crates/platform/src/fs_sec.rs`](../crates/platform/src/fs_sec.rs)：Unix 调用无指针参数的纯线程安全系统调用 `libc::geteuid()`；Windows 调用 Win32 安全描述符与令牌查询 API，所有 UTF-16 路径以 `0` 结尾并在调用期保活，所有 `LocalAlloc` 缓冲区与 `HANDLE` 均由 RAII 守卫（`LocalFreeGuard` / `HandleGuard`）在全部分支确定性释放。
3. [`crates/platform/src/process.rs`](../crates/platform/src/process.rs)：Windows 对非空标准流句柄调用 `SetHandleInformation` 清除 `HANDLE_FLAG_INHERIT` 标志位。

---

## 3. 安全机制与威胁模型更新

Phase 1B 已同步更新 [`docs/security.md`](security.md)，完成了以下关键安全闭环：

1. **零明文令牌端点发现**：`<runtime_dir>/endpoint.json` 仅记录实例 UUID、诊断 PID、`127.0.0.1:<port>`、协议版本、凭据后端枚举（`os_keyring` / `protected_secret_file` / `env_override`）与轮换代数 `credential_generation`，经集成测试逐字节断言不含令牌字符。
2. **闭环修复 Phase 0 遗留的 HTTP 慢连接与资源耗尽风险**：
   - 使用 `hyper::server::conn::http1::Builder` 显式启用 `header_read_timeout`（默认 `2000 ms`）与 `max_buf_size`（`16 KiB`），自动驱逐只发半截 HTTP 头的 Slowloris 连接；
   - 在 `TcpListener::accept` 层施加 `max_connections` 信号量（默认 `64`），超限连接立即丢弃并递增原子计数器 `rejected_connections`；
   - 在外层 `security_guard` 施加精确 `Host == 127.0.0.1:<port>` 白名单（拒绝 `localhost:<port>` 返回 `403`）、零容忍 `Origin` 拦截（含 `Origin: null` 返回 `403`）、恒时 256 位 `Bearer` 校验（`401`）、`max_in_flight_requests` 并发信号量（超限返回 `429 RATE_LIMITED`）、`DefaultBodyLimit` 请求体上限（默认 `32 KiB`，超限返回 `413`）、`/mcp` 仅允许 `POST`（`405`）及单请求总超时（`408`）。
3. **凭据在线轮换与即时撤销（[ADR-002 §4.4](adr/002-transport.md)）**：
   - `mnemosyne token rotate` 先将新 256 位随机令牌写入安全凭据存储并回读校验，再原子切换内存校验器与递增 `credential_generation`，旧令牌在同一毫秒立即失效返回 `401`；
   - `mnemosyne token revoke` 擦除凭据存储并将内存活动令牌置为 `None`，所有后续请求立即返回 `401 UNAUTHENTICATED`；
   - 严守红线：**不读取、不探测、不转存 Codex 或 Antigravity 的任何私有 OAuth / 会话凭据**。
4. **防代理泄漏与防重复写入重放的 `stdio` 薄桥**：
   - 本地回连 HTTP 客户端直接建立 `TcpStream::connect(127.0.0.1:<port>)`，绝不读取环境变量 `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY`，杜绝本地 Bearer 令牌被系统代理截获；
   - `stdout` 仅输出单行 JSON-RPC 2.0 报文，任何错误诊断仅输出至 `stderr`；
   - 严格区分连接建立前失败（`UpstreamCallError::PreConnect`）与请求发出后断连/超时（`UpstreamCallError::PostSend`）：对于 `tools/call`，一旦进入 `PostSend` 阶段发生超时或断连，薄桥立即返回 `-32002 UNAVAILABLE (... request not auto-replayed)`，**绝不自动重放**。

---

## 4. 故障注入、负向安全与并发测试证据

全部新增测试均在三平台原生 CI（`windows-2022`、`ubuntu-24.04`、`macos-15`）与 Windows 11 本机实跑通过：

| 测试套件与用例 | 注入故障 / 攻击向量 | 实测验证结果 |
|---|---|---|
| [`platform_security.rs`](../crates/platform/tests/platform_security.rs) · `multi_process_singleton_lock_contention_and_forcible_kill_recovery` | ① 预置伪造未加锁 `daemon.lock` PID 文件；② 独立子进程持锁期间 4 线程并发抢锁；③ 对持锁子进程执行 `TerminateProcess` / `SIGKILL` 强杀 | ① 伪造 PID 文件不阻塞正常获锁；② 4 个竞争者全部立即返回 `AlreadyLocked`；③ 子进程被强杀后 OS 内核立即释放锁，新实例毫秒级恢复接管 |
| [`platform_security.rs`](../crates/platform/tests/platform_security.rs) · `credential_file_and_runtime_dir_permission_and_acl_negative_tests` | 将 `auth.token` 与 `runtime_dir` 放宽为 Unix `0644`/`0755` 或在 Windows 上注入 `Everyone` (`S-1-1-0`) 读取 ACE | `CredentialManager::load`、`read_endpoint_checked` 与 `ensure_private_dir` 全部立即拒绝并返回 `PermissionTooBroad`；验证 `endpoint.json` 不含令牌明文 |
| [`platform_security.rs`](../crates/platform/tests/platform_security.rs) · `credential_rotation_revocation_and_optional_os_keyring_roundtrip` | 验证 `SecretToken` `Debug` 脱敏、恒时比对、文件后端轮换/撤销，以及 `AutoSafe` 策略往返并自动清理 | `format!("{tok:?}") == "SecretToken([REDACTED])"`；Windows 本机走 Credential Manager、无桌面 CI 自动走受保护文件均往返一致且测试后 0 残留 |
| [`daemon_security_and_lifecycle.rs`](../crates/daemon/tests/daemon_security_and_lifecycle.rs) · `stale_endpoint_takeover_singleton_enforcement_and_multi_datadir_isolation` | 预置崩溃残留 `endpoint.json`（死端口 + 旧 UUID）；同目录二次启动竞争；双独立 `data_dir` 并发运行 | 新 Daemon 获锁后自动清理陈旧端点并在状态中报告 `recovered_stale_instance`；同目录二次启动报 `AlreadyLocked` 且不影响存活实例；不同 `data_dir` 独立运行互不干扰；优雅退出删除 `endpoint.json` |
| [`daemon_security_and_lifecycle.rs`](../crates/daemon/tests/daemon_security_and_lifecycle.rs) · `daemon_refuses_startup_when_runtime_dir_has_insecure_permissions_or_acl` | 启动前破坏 `runtime_dir` 权限 / Windows DACL | `RunningDaemon::start` 在触碰数据库前直接拒绝启动并返回 `PermissionTooBroad` |
| [`daemon_security_and_lifecycle.rs`](../crates/daemon/tests/daemon_security_and_lifecycle.rs) · `http_guards_token_rotation_and_revocation_enforced` | 错误令牌、`GET /mcp`、超限包体（8 KiB > 4 KiB）、`Host: localhost:<port>`、`Origin: null`、在线轮换后重用旧令牌、撤销后访问 | 依次精确返回 `401`、`405`、`413`、`403`、`403`；轮换后旧令牌立即 `401`、控制客户端自动重载 v2 令牌成功；撤销后全部请求 `401` |
| [`daemon_security_and_lifecycle.rs`](../crates/daemon/tests/daemon_security_and_lifecycle.rs) · `slow_http_header_timeout_and_tcp_connection_limit_enforced` | 配置 `max_connections = 3`、`header_read_timeout = 150ms`，并发打入 7 条只发半截请求头的 Slowloris 连接 | 超出上限的连接立即被拒（`rejected_connections >= 1`）；150ms 后 3 条慢速半开连接被自动驱逐，正常客户端无需重启服务即恢复 `200 OK` |
| [`cli_and_stdio_bridge.rs`](../apps/mnemosyne/tests/cli_and_stdio_bridge.rs) · `cli_concurrent_startup_race_forcible_kill_stale_endpoint_and_recovery` | 4 个并发 `mnemosyne start` 子进程同时冷启动同一空目录；`stop`（等待 `endpoint.json` 移除且 OS 锁彻底释放）后拉起前台 `daemon` 并强杀；验证 `status` 与再次 `start` | 4 个并发 `start` 全部退出码 `0` 且收敛至同一个获胜 `instance_id`；强杀后 `status` 准确报告 `stale_endpoint`（退出码 `6`）；再次 `start` 自动接管并记录 `recovered_stale_instance` |
| [`cli_and_stdio_bridge.rs`](../apps/mnemosyne/tests/cli_and_stdio_bridge.rs) · `stdio_thin_bridge_protocol_integrity_token_rotation_daemon_restart_and_eof` | 保持单个 `mnemosyne mcp` 子进程常驻期间：① 在线执行 `token rotate`；② 执行 `stop` + `start` 将 Daemon 重启至全新端口与新 UUID；③ 注入 `control_protocol_version = "2.0"` 端点；④ 关闭 `stdin` | ① `stdout` 全程 100% 纯 JSON-RPC 2.0；令牌轮换后薄桥捕获一次 `401` 自动重读新凭据成功（`generation: 2`）；② Daemon 重启后薄桥自动重新发现新端口、后台重放 `initialize` 握手并返回新 `instance_id`；③ 遇到主版本 `2.0` 立即返回 `-32003 UNSUPPORTED`；④ `stdin` EOF 后薄桥干净退出（`exit 0`） |
| [`cli_and_stdio_bridge.rs`](../apps/mnemosyne/tests/cli_and_stdio_bridge.rs) · `stdio_bridge_never_replays_in_flight_tools_call_and_supports_cancellation` | ① 模拟上游收到 `tools/call` 字节后断连；② 模拟慢调用期间客户端发送 `notifications/cancelled` 后继续发 `ping` | ① 上游 `tools/call` 命中计数严格等于 `1`（零自动重放）；② 被取消请求立即释放，后续 `ping` 在 1s 内返回响应，不阻塞管道 |

---

## 5. Arch Linux WSL2 Interop 实测结果

在 Windows 11 25H2（build 26200）宿主机与本机已安装的 **Arch Linux WSL2**（`Linux 6.18.33.2-microsoft-standard-WSL2`）上，通过自动化集成测试 [`apps/mnemosyne/tests/wsl2_interop.rs`](../apps/mnemosyne/tests/wsl2_interop.rs) 完成了真实跨环境验证（未修改任何 Windows 防火墙规则、未修改 `.wslconfig` 网络模式、Daemon 严格保持仅监听宿主 `127.0.0.1`）：

1. **实测输出证据**：
   ```json
   {
     "child_exit_code": 0,
     "daemon_instance_id": "722e0edb-ecc9-47d9-a15f-4418c784e7e7",
     "distro_nat_isolated": true,
     "protocol_version": "2025-11-25",
     "sqlite_version": "3.54.1",
     "stderr_empty": true,
     "tools": ["daemon_health"]
   }
   ```
2. **五项重点检查结论**：
   - **网络隔离与同一 Daemon 实例 UUID**：确认 Arch Linux WSL2 处于默认 NAT 隔离模式（`distro_nat_isolated: true`，WSL2 内部直接连 Linux `127.0.0.1:<host_port>` 被拒绝）；而在 Arch Linux 内经 `WSLInterop`（`/proc/sys/fs/binfmt_misc/WSLInterop`）调用宿主原生 `mnemosyne.exe mcp` 时，子进程在 Windows NT 内核命名空间运行，直连宿主 `127.0.0.1` 守护进程，返回的 `daemon_instance_id` 与 Windows 侧 CLI 查询到的实例 UUID **100% 一致**。
   - **`stdin`/`stdout` 协议完整性**：通过 `wsl -d archlinux --exec python3 -c ...`（使用 `--exec` 直接 `execve`，避免默认登录 shell 吞噬 Windows 路径反斜杠）驱动完整 MCP 2025-11-25 握手、`tools/list` 与 `tools/call(daemon_health)`，跨边界管道无半包损坏、无 CRLF 污染、`stderr_empty: true`。
   - **Windows 子进程生命周期**：WSL2 侧 Python 客户端调用 `proc.stdin.close()` 关闭管道后，宿主侧 `mnemosyne.exe mcp` 子进程立即感知 EOF 并以退出码 `0` 干净终止，零残留孤儿进程。
   - **Windows / WSL2 工作区路径映射**：PAL `windows_path_to_wsl` 与 `wsl_path_to_windows` 在真实可执行文件与临时数据目录路径上与 Arch Linux 内置 `/usr/sbin/wslpath -u` 输出逐字符完全一致，且双向往返无损。
   - **跨环境权限边界**：实测确认 Arch Linux 下 `/mnt/c` 与 `/mnt/d` 通过默认 9P DrvFs 挂载（`uid=0, gid=0, mode=0777`，未启用 POSIX metadata），若在 WSL2 内直接对 `/mnt/*` 运行 Linux 原生守护进程会被 Unix `verify_private_dir` 因 `0777` / UID 不匹配安全拦截，从而天然在技术上防止了跨 OS 双进程直接共写同一 SQLite 文件；而通过 `WSLInterop` 调用 `mnemosyne.exe mcp` 则完整运行在当前 Windows 用户令牌与 NTFS SDDL 受保护 DACL 边界之下。

---

## 6. 三平台原生 CI 与被测提交记录

- **Phase 1B 代码实测基线提交 SHA**：`ae6c04c64772f4f34c9e156ff75793ac1189f180`
- **GitHub Actions 工作流**：[`Native validation and audit`](../.github/workflows/native.yml) · **Run ID `47640416871`**（4/4 作业全部 `success`）

| CI 作业名称 | GitHub Job ID | 运行器环境 / 目标三元组 | 执行内容与结果 |
|---|---:|---|---|
| `audit` | `146053284674` | `ubuntu-24.04` | **PASS**（22s）· `cargo deny check` 四项全绿；`cargo audit` 扫描 227 个包 **0 漏洞** |
| `probe (windows-2022, x86_64-pc-windows-msvc)` | `146053284917` | Windows Server 2022 · `x86_64-pc-windows-msvc` | **PASS**（5m44s）· `fmt` + `check` + `clippy -D warnings` + 全量单元/集成测试 + `probe.mjs` + `phase1a_bench` |
| `probe (ubuntu-24.04, x86_64-unknown-linux-gnu)` | `146053284916` | Ubuntu 24.04 · `x86_64-unknown-linux-gnu` | **PASS**（4m15s）· `fmt` + `check` + `clippy -D warnings` + 全量单元/集成测试 + `probe.mjs` + `phase1a_bench` |
| `probe (macos-15, aarch64-apple-darwin)` | `146053284834` | macOS 15 ARM64 · `aarch64-apple-darwin` | **PASS**（1m15s）· `fmt` + `check` + `clippy -D warnings` + 全量单元/集成测试 + `probe.mjs` + `phase1a_bench` |

*(注：本轮首次推送 `4f36d8f` 触发的 Run `47639465311` 暴露了内部路径依赖未显式写 `version = "0.1.0"` 触发 `cargo-deny` 通配符拦截，以及 Windows 下 `mnemosyne stop` 仅等待 `endpoint.json` 删除而未等待 WAL checkpoint 释放 `DataDirLock` 的竞态；已在 `ae6c04c` 中通过补齐内部依赖版本与新增 `DataDirLock::is_unlocked` 等待彻底修复并通过 Run `47640416871` 验证。)*

---

## 7. 验证状态汇总（PASS / FAIL / NOT RUN / DEFERRED）

| 类别 | 项目 | 状态 | 证据说明 |
|---|---|---|---|
| Daemon 与生命周期 | 跨平台 Daemon/CLI、OS 排他锁单例、受保护无密端点发现、并发启动竞争、强杀恢复与陈旧端点安全接管、协议版本兼容校验、`StorageWorker` 独占生命周期 | **PASS** | Windows 11 本机 + 三平台原生 CI Run `47640416871` 全部集成测试通过 |
| 安全通信层 | 严格绑定 `127.0.0.1`、`Host`/`Origin`/方法/包体限制、HTTP Header 读取超时（防 Slowloris）、TCP 连接数与并发请求限制、256 位凭据生成/轮换/撤销、零 `HTTP_PROXY` 本地客户端 | **PASS** | `daemon_security_and_lifecycle.rs` 4 项正负向集成测试在三平台全部通过 |
| 跨平台凭据管理 | `CredentialManager` 抽象、Windows Credential Manager 真机往返、无桌面/锁死密钥环环境受保护文件（Unix `0700`/`0600`、Windows SDDL `D:PAI`）降级及权限篡改拒绝 | **PASS** | `platform_security.rs` 在三平台全部通过；绝不静默降级至未校验明文、未读取任何厂商凭据 |
| `stdio` 薄桥 | `mnemosyne mcp` 零数据库依赖、零非协议 `stdout` 输出、401 单次重读、Daemon 重启重连重握手、`stdin` EOF 退出、`notifications/cancelled` 取消、已发出 `tools/call` 零自动重放 | **PASS** | `cli_and_stdio_bridge.rs` 3 项端到端测试在三平台全部通过 |
| WSL2 Interop | Arch Linux WSL2 经 `WSLInterop` 调用宿主 `mnemosyne.exe mcp`、`stdio` 完整性、子进程 EOF 退出、PAL `wslpath` 双向映射、同一 Daemon UUID 与跨系统权限边界 | **PASS** | Windows 11 25H2 + Arch Linux WSL2 (`6.18.33.2-microsoft-standard-WSL2`) 实测通过 |
| 回归测试与审计 | Phase 0 `probe` + `tests/probe.mjs`、Phase 1A 全部 14 项存储/崩溃/FTS5 测试与 `phase1a_bench`、`cargo-deny`、`cargo-audit` | **PASS** | Run `47640416871` 4/4 作业全部通过 |
| 失败项 | 本阶段验收范围内功能或测试失败 | **NONE (0 FAIL)** | 无失败项 |
| 未运行项 | ① Linux / macOS 桌面交互态下已解锁 GNOME Keyring / KWallet / macOS 登录钥匙串的 GUI 弹窗交互；② Linux / macOS 真机官方 Codex / AGY 客户端接入；③ Codex / AGY 桌面 GUI 挂载 `mnemosyne mcp`；④ WSL2 内部安装独立 Rust 工具链编译纯 Linux 版二进制；⑤ Tier 2 架构（Windows ARM64、Linux ARM64、macOS x86_64） | **NOT RUN** | 托管 Linux/macOS CI 为无头环境（已实测安全回退至 `0700`/`0600` 文件）；本机 Arch Linux WSL2 未预装独立 Linux `cargo`；其余客户端与桌面 UI 按规范保持 `unknown` / `NOT RUN` |
| 延期项 | 生产级项目/工作区注册、记忆 CRUD、乐观并发修订与证据等级、`FTS5 trigram` + 短词回退业务引擎、项目级认证授权与检索隔离、物理 Purge、Phase 2+ Hooks / 向量 / 调度 / GUI | **DEFERRED** | 按阶段边界严格归属 Phase 1C 及后续阶段；`DaemonStatusPayload.capabilities.project_memory_crud` 诚实返回 `false` |

---

## 8. 已知局限与 Phase 1C 准入建议

### 8.1 已知局限与持续跟踪事项

1. **当前令牌为实例级本地管理凭据**：Phase 1B 的 256 位 Bearer 令牌认证了“当前 OS 用户下的受信任本地客户端/薄桥”，尚未绑定细粒度 `principal_id` 与项目级授权 scope（`read` / `write` / `admin`）。项目级会话绑定、服务端生成业务 ID 与跨项目越权拦截将在 Phase 1C 落地。
2. **在途 `PostSend` 故障与幂等恢复衔接**：Phase 1B 已在传输层确保 `mnemosyne mcp` 绝不对已发出的 `tools/call` 自动重放；当进入 Phase 1C 引入真实记忆写入工具后，需将该传输语义与 Phase 1A 已验证的服务端复合幂等键 `(scope_id, operation, idempotency_key)` 贯通，使上层调用方可在收到不确定断连错误后显式携带同一 `idempotency_key` 安全重试。
3. **Linux D-Bus 传递依赖维护状态跟踪**：`keyring 4.2.0` 在 Linux 目标下传递依赖 `zbus` 生态中的 `zvariant 5.15.1` / `zbus_names 4.3.5`（当前存在 `unmaintained` 提示，0 安全漏洞）。后续版本若 `keyring` 发布更新的 `zbus` 依赖链，应在锁定验证后升级；同时 `CredentialPolicy::ProtectedFileOnly`（`--credential-backend file`）已提供不经过 D-Bus 的完整安全运行路径。
4. **跨请求薄桥连接模式**：当前 `crates/bridge` 对每次转发使用短连接本地 loopback HTTP/1.1（本机延迟亚毫秒级，且简化了 Daemon 重启与连接隔离逻辑）；若后续高频批量检索需要，可在不改变外部契约的前提下增加受界连接复用。

### 8.2 Phase 1C 准入建议

Phase 1B 的全部功能、跨平台 PAL 边界、慢连接/并发防护、凭据轮换/撤销、`mnemosyne mcp` 无状态薄桥、Arch Linux WSL2 Interop 及三平台原生 CI 均已取得可复现通过证据，且完整保持了 Phase 0 与 Phase 1A 基线稳定。**建议项目负责人批准进入 Phase 1C（生产级项目注册、记忆领域模型、乐观并发修订、证据分离、项目级授权及 `FTS5 trigram` + 短词回退检索引擎实现）。**

当前已完成 Phase 1B 交付并按规范停止，等待项目负责人审阅批准。
