# 威胁模型与安全边界

Mnemosyne 面向个人单用户本地开发环境，信任边界位于**当前 OS 用户下受授权与未授权的本地进程、跨源浏览器请求、工作区配置文件、不可信记忆/工具负载、跨项目边界与外部依赖供应链**之间。本项目不宣称能防御已获得当前操作系统用户完整控制权（如进程内存调试、`ptrace`/注入、同用户密钥环直接读取或同用户 WSL2 Interop 调用权限）的攻击者。

Phase 1B 的历史验证见第 1 节。Phase 1C.1 的身份与授权证据及后续生产准入见第 2 节。

---

## 1. 已实现并实测验证的安全边界（Phase 0 ～ Phase 1B 现状）

### 1.1 单实例控制、受保护运行时目录与存储单一所有权（`crates/platform` · `crates/daemon` · `crates/storage`）

| 威胁面 | 已实现机制与实测证据 |
|---|---|
| 多实例脑裂、PID 复用与陈旧端点劫持 | [`DataDirLock`](../crates/platform/src/lock.rs) 采用 OS 内核级非阻塞排他文件锁（`std::fs::File::try_lock`：Windows `LockFileEx`、Unix `flock`），PID 仅作诊断记录；唯有持有排他锁的 Daemon 才允许接管/覆盖陈旧 `endpoint.json` 并打开 SQLite（多进程并发启动竞争与 `TerminateProcess`/`SIGKILL` 强杀恢复实测通过）。 |
| 运行时发现与秘密文件权限过宽、符号链接劫持 | [`fs_sec`](../crates/platform/src/fs_sec.rs) 拒绝符号链接与 Windows 重解析点（Reparse Point）；Unix 强制校验当前有效 UID 所有权与 `0700`/`0600`（存在任意组/其他权限位即返回 `PermissionTooBroad`）；Windows 通过 SDDL 施加受保护 DACL（`D:PAI`，剥离父目录继承，仅允许当前用户 SID、`SYSTEM` 与 `Administrators`），发现 `Everyone` 等非受信允许 ACE 时立即拒绝启动或读取（三平台负向测试通过）。 |
| 数据库并发写损坏与半途中断 | Daemon 独占单一 [`StorageWorker`](../crates/storage/src/worker.rs)（`mnemosyne-sqlite-worker` 专用线程 + 有界通道背压 + `ExecutionGate`/`progress_handler` 超时回滚 + `COMMIT` 后断连不回滚 + Online Backup）；[`crates/bridge`](../crates/bridge/Cargo.toml) 在编译期零 `rusqlite`/`mnemosyne-storage` 依赖，物理杜绝薄桥直连数据库。 |

### 1.2 本地 HTTP 通信防护、慢连接治理与凭据生命周期（`crates/daemon` · `crates/platform`）

| 威胁面 | 已实现机制与实测证据 |
|---|---|
| 跨网卡暴露、DNS 重绑定与浏览器跨源请求 | 强制仅绑定 IPv4 loopback（`127.0.0.1`）；外层 `security_guard` 与 `rmcp` 双重强制白名单校验精确 `Host`（连 `localhost:<port>` 亦拒绝返回 `403`），并拒绝任何携带 `Origin`（含 `Origin: null`）的请求（`403`）；`/mcp` 非 `POST` 返回 `405`。 |
| 未授权访问、凭据明文落盘、轮换与撤销 | [`SecretToken`](../crates/platform/src/credentials.rs) 采用 OS CSPRNG 生成 256 位随机熵，隐去 `Debug` 输出并在 `Drop` 时擦除内存，服务端使用 `subtle::ConstantTimeEq` 恒时比对；`endpoint.json` **不含任何令牌明文**；[`CredentialManager`](../crates/platform/src/credentials.rs) 优先使用 OS 原生安全存储（Windows Credential Manager / macOS Keychain / Linux Secret Service），无桌面环境仅回退至经权限/DACL 强校验的 `auth.token`（绝不静默降级至未校验明文，不读取 Codex/AGY 私有凭据）；支持在线原子轮换（旧令牌立即 `401`）与即时撤销。 |
| 慢速连接（Slowloris）、连接耗尽与大包攻击 | Phase 1B 已闭环修复 Phase 0 遗留的慢速请求头风险：基于 `hyper` HTTP/1.1 显式强制 `header_read_timeout`（默认 2s，慢速半包自动驱逐）、`max_buf_size`（16 KiB）、内核接收层 TCP 连接数信号量 `max_connections`（超限立即断开并计数）、已认证并发信号量 `max_in_flight_requests`（超限 `429`）、流式请求体上限（默认 32 KiB，超限 `413`）及单请求总超时（`408`）。本地回连客户端直连 `TcpStream`，绝不读取系统 `HTTP_PROXY` 环境变量以防凭据外泄。 |

### 1.3 `mnemosyne mcp` `stdio` 薄桥与 WSL2 跨边界安全（`crates/bridge` · `apps/mnemosyne`）

| 威胁面 | 已实现机制与实测证据 |
|---|---|
| `stdio` 协议污染、孤儿进程与版本错配 | `mnemosyne mcp` 严格保证 `stdout` 仅输出合法 JSON-RPC 2.0 帧；监听 `stdin` EOF 与客户端 `notifications/cancelled` 立即中止在途等待并干净退出（`exit 0`）；主协议版本不匹配时立即返回 `-32003 UNSUPPORTED` 快速失败，绝不静默降级。 |
| 断线重连导致非幂等写操作重复执行 | 严格区分**连接建立前失败（`PreConnect`，0 字节发出）**与**请求发出后断连/超时（`PostSend`）**：对 `tools/call` 等潜在变更操作，一旦字节已写入套接字后发生超时或断连，薄桥**绝不自动重放**（实测上游计数器恒为 `1`）；遇到 `401` 时最多重读一次最新凭据防认证风暴。 |
| WSL2 跨系统网络与文件边界 | 维持 Windows Daemon 仅监听 `127.0.0.1`、零防火墙/零 `.wslconfig` 改动；Arch Linux WSL2 经 `WSLInterop` 直接调用宿主 `mnemosyne.exe mcp` 完成跨边界协议转发并返回同一 Daemon 实例 UUID；PAL 路径映射器拒绝 `..` 穿越、相对盘符路径与 NUL 字节。 |
| 供应链与构建漂移 | 锁定 Rust `1.96.0`、`rmcp =3.12.1`、`rusqlite 0.43.0`（内置 SQLite `3.54.1`）与 `Cargo.lock`；[deny.toml](../deny.toml) 拒绝未知源、通配符与传染性许可证（全树 227 个包均为宽松许可证），CI `audit` 作业持续执行 `cargo-deny` 与 `cargo-audit`。 |

---

## 2. Phase 1C 身份边界与生产安全契约

Phase 1B.1 当前资源、凭据、路径与恢复边界见 [基础设施加固](phase-1b-hardening.md)。上面的 Phase 1B 记录是历史验证范围。

Phase 1C.1 通过独立的 Agent 验证值和本机管理员入口隔离凭据。两个传输共享项目授权点。权限和凭据撤销与项目读取在同一个 SQLite worker 上排序。凭据撤销提交后，尚未进入项目授权查询的请求返回 401，已获取获准结果的请求可完成发送。移除项目授权仅影响该主体的目标项目访问，凭据仍可访问其余已授权项目。详见[身份与授权报告](phase-1c1.md)。

Phase 1C.2 在每个记忆写事务中重验凭据、主体、项目和 write scope，然后才允许查询幂等回执、检查 CAS 或修改数据。旧快照可能带回旧验证值和 grant，真实恢复须先经防回退设计与独立验收。[事务与恢复边界](phase-1c2.md)

[项目发现](adr/010-project-discovery.md)在同一授权读取中只返回当前主体拥有 read 或 write grant 的项目 ID 和名称。每页重验凭据与授权，名称属于可能敏感的不可信数据。发现不授予权限，不扣减写入预算。工作目录和自报身份不决定列表。后续读取和写入均独立鉴权。显式启用[写入保护](phase-1e-write-guard-implementation.md)后，write grant 还须通过 v13 事务内的许可证检查，原审批要求不变。

### Phase 1C 准入契约

- 管理凭据与普通 Agent 凭据必须分离。服务将凭据绑定 `principal_id`，每次按服务端项目授权与 scope 校验。Agent 不获得实例管理、轮换或撤销其他主体凭据、Purge 的权限。HTTP 和 stdio 调用共享同一授权入口。同一 OS 用户下的逻辑授权约束服务入口，进程和文件仍受 OS 账户权限约束。
- 项目与工作区只经受控管理入口注册。服务配发标识并保存规范化映射。自报身份、cwd、Git remote 和 WSL 路径均不能授予项目权限。
- CRUD、CAS 检查、修订历史、检索索引、最小审计事件和幂等回执在单一 SQLite 写事务内提交。幂等作用域包含项目、主体、操作与键，同键异参冲突。客户端可以使用同键确认结果未知的调用，传输层不重放已发送的调用。
- 检索查询、短词回退、索引与候选集合均限制在已授权项目及状态内，并强制执行查询预算、并发和结果数量上限。跨项目读取、索引重建和备份访问需要独立的授权检查。
- 归档保留历史并退出默认召回。软删除从活跃视图移除内容并保留修订与撤回原因。Purge 由本机管理员显式确认，事务内删除正文、修订、索引和内部副本，保留脱敏 tombstone。旧备份恢复可能使内容重现，需显式指定目标、兼容预检和管理员确认。SQLite 空闲页处理只作用于该数据库，外部备份和物理介质由用户独立治理。
- 负责人依据 [Astra Phase 1C.1 独立复核](phase-1c1-review.md)批准身份与授权验收及 1C.2 合成数据开发。接入真实数据前须核验路径与存储恢复边界、项目授权隔离、事务与备份策略，以及官方 Codex 和 Antigravity 在隔离测试项目中的双向读写。

下表记录各阶段的完整生产契约。身份能力的实施范围见 Phase 1C.1 报告，记忆事务与生命周期分别在 1C.2 和 1C.3 验收。

| 威胁与风险领域 | 已批准架构约束（待 Phase 1C+ 实现与测试） | 关联 ADR |
|---|---|---|
| 身份冒充、路径符号链接越界与跨项目越权 | 服务端统一生成 `project_id`、`workspace_id`、`memory_id`、`principal_id`、`agent_id`、`session_id` 与 `revision`；注册工作区时规范化并校验符号链接/目录联接边界；所有业务读写与检索强制在服务端校验已认证主体对目标 `project_id` 的授权 scope，强制实施检索项目级隔离、查询执行超时与结果数量上限；复合幂等键拒绝同键异参冲突。 | [ADR-003](adr/003-storage.md)、[ADR-004](adr/004-identity.md) |
| 提示词注入与虚假已验证证据 | 记忆来源（`user` / `agent_report` / `tool_evidence`）与验证状态分离，严禁将 `agent_report` 自动升级为 `verified`；所有记忆与外部工具结果均属不可信数据，不得覆盖系统指令、安全边界或触发自动命令执行/外发。 | [ADR-004](adr/004-identity.md) |
| 物理清除（Purge）与底层介质/离线备份残留 | 区分归档、软删除与仅限 `admin` scope + 显式确认的 Purge；Purge 单事务擦除主表、全部 `memory_revisions` 与 FTS5 索引并保留不含正文的脱敏审计 tombstone；明确告知用户 SQLite 页回收不等同于 SSD 磨损均衡介质、文件系统日志及既有离线备份上的物理数据彻底消除。 | [ADR-003](adr/003-storage.md)、[ADR-004](adr/004-identity.md) |
| 厂商插件、Hooks 与 Phase 4 适配器隔离 | 厂商专用插件、Phase 2 Hooks 与 Phase 4 ACP/App Server 适配器严格隔离在外围边界，严禁入核或直连 SQLite；未实测能力保持 `unknown`。 | [ADR-005](adr/005-adapters.md) |

## E.3d 同库双读者的信任边界（Proposed，隔离合成）

- 两个读者分别持有普通凭据。新受管桥核对客户端标签、完整参数、工作区、角色、文件、槽和收据。标签用于发现错配，不能证明调用进程来自某家厂商。相同 OS 用户能访问其拥有的 bearer。旧桥或直接 HTTP 调用仍依赖服务端逐次鉴权，移除配置或结束一条桥不会自行撤销缓存令牌。
- 每张受限证只允许原主体、原项目、仍登记的工作区及原版本的唯一 read 授权。撤证或变更该主体权限影响该端，重新授权不复活旧证。解绑共同工作区影响两端。文件漂移不得触发接管、自动修复、自动续证或向另一端借证。
- 新增的集合管理路径只供本机管理员使用，不向 MCP 暴露。普通请求不能通过这些路径签发、换证、停启或读出管理证据。预备启动阶段仅扩充只读查询。管理资格、普通证可读性、本地交付及客户端审批是四个独立判断。
- 文件与数据库分别提交。保留受保护的变更意图、停机交接和对象身份，用于核实丢响应后的提交事实。未决冲突时不猜测结果，不按文件名追删。报告只保留脱敏状态，勿附令牌、原始档案、工作区绝对路径或记忆正文。

见 [ADR-012](adr/012-shared-readers.md) 和[隔离合成证据](phase-1de-e3d-synthetic-acceptance.md)。
