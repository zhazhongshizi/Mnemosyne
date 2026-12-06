# Phase 1B.1 基础设施加固

独立审查基线为 `e73099f8c0a76d87d223369def27cc3b7a7823bb`。[原始独立审查报告](phase-1b-review.md)保留原文。实现与验收进度以本文为准。

## 实例与凭据契约

- 数据目录身份为规范绝对路径原生字节的 SHA-256。它是本机存储身份。改名或迁移目录会改变身份；单例最终仍由数据目录中的 OS 锁裁决。所有运行目录基址（含显式 `--runtime-dir`）都按数据身份划分子目录。发现格式升级至 v2 并校验数据身份，发布和退出清理还核对实例 UUID。启动只有在取得数据目录锁后才能清理同身份的旧记录。不认领旧的未分区发现记录或凭据。升级前需先用旧版正常停止旧实例。
- 代次作用域为 Daemon UUID，从 1 开始。启动创建全新随机凭据后才发布端点；服务不会加载上次进程的随机凭据作为验证器。管理操作至多一个在途，开始前复核代次。越过该检查后，即使调用方超时或断开，已开始的状态转换仍由服务完成。已通过认证的普通请求可完成，凭据撤销不会回滚已经提交的事务。
- 轮换固定使用启动选定的后端，先写入并确认持久后端，再切换内存代次，最后发布端点。持久写入失败时验证器保持原代次。存储 API 的模糊失败可能需要重启恢复；进程重启会用新随机凭据。端点发布失败时，回执明确标识新凭据已持久化并生效；使用同后端的客户端可加载新凭据，下次成功写端点或正常重启会修复发布状态。
- 撤销先关闭内存验证器，再删除当前后端条目并发布撤销状态。删除或发布失败分别返回部分失败；删除失败可能留下旧秘钥副本，验证器与之后的随机启动均拒绝它。文件删除不承诺介质擦除。未选择的后端及旧版布局不会通过 v2 发现项读取。
- `MNEMOSYNE_AUTH_TOKEN` 是调用方管理的启动凭据。Daemon 对该模式的在线轮换、撤销返回 403。调用方须先正常停止、更新或去掉环境覆盖，再启动；重启仍注入同一值时会继续使用该值。发现标注 OS 或文件后端时，客户端的环境值不覆盖该后端。

## 追踪矩阵

| 编号 | 源码核实与触发条件 | 修复与回归 | 状态 |
|---|---|---|---|
| H1 High | `platform::paths` 先前把显式运行基址直接作为实例目录，独立数据目录的 OS 锁无法协调同一发现文件。 | 作用域目录与归属守卫。运行 `shared_runtime_base_keeps_discovery_credentials_and_cleanup_separate` 和 CLI 强杀恢复用例。修复前未取得原生动态证据，首次测试受沙箱临时目录 ACL 拒绝。 | FIXED |
| H2 High | `daemon::handle_rotate_token` 原先在不同状态锁范围内改存储、内存和发现，`CredentialManager::revoke` 忽略钥匙串错误。 | 代次复核、串行管理、固定后端、明确部分失败；测试以坏目标文件触发写入、发布、删除失败，检查撤销后重新启动。未在旧版本注入 OS 钥匙串异常。 | FIXED |
| H3 High | `bridge::run_stdio_bridge_io` 原先读完整行再限长，无限制派生请求，stdout 写入会阻塞调度主循环，重复 ID 可覆盖所有权。 | 分块检查 32 KiB 默认帧预算，16 个作业和 16 个在用 ID，16 帧待输出加一个写入中，慢输出有 2 秒单帧预算。重复 ID 返回空 ID 错误，原 ID 保持归属至输出完成。用例覆盖无换行超长帧、过载与 EOF 回收、重复 ID、阻塞输出。修复前为源码确认。 | FIXED |
| M2 Medium | `bridge::forward_jsonrpc_frame` 原先可缓存未协商的版本，`http_client` future 取消可遗留 HTTP 驱动任务。 | 有效初始化结果与实例绑定，重握手串行，先验证响应 ID/版本再转发。连接驱动以守卫持有，取消释放原 HTTP 连接。仅实例标记匹配的业务前 401 允许重读；变化代次的管理请求 403，已发送后的断连/取消不重放。合成对端观察到取消关闭套接字；官方客户端取消待验。修复前为源码确认。 | FIXED |
| M3 Medium | `daemon::security_guard` 原先只限制消费请求体的路由，响应写入独立于处理器 timeout。 | 所有已认证路由都在分派前完整消费受限请求体，处理器、头、体、连接寿命和关停排水有不同预算。体未完成仍占 permit，并发超限返回 429。现有连接上限与新增控制请求体超时用例通过。连接寿命也限制慢输出，独立的 TCP 写阻塞故障注入待验。 | FIXED |
| H4 High | `StorageWorker::shutdown` 和 `Drop` 先前把关闭命令塞入业务队列；队列满且有发送端副本时，析构可能阻塞。关闭回执和 join 错误被丢弃。 | 独立关闭入口撤销唯一发送端，排空已接受工作与受控备份，显式 TRUNCATE checkpoint 后关闭和 join。数据库活跃时持续持有 OS 锁。测试覆盖满队列、阻塞事务、析构、worker panic、busy checkpoint 和重启后持久性。修复前为源码确认。 | FIXED |
| H5 High | `restore_connection_from_file` 先前只做结构健康和外键检查，`apply_migrations` 原来只检查账本最大版本。 | Daemon v2 和验证库 v3 以迁移写入不同应用身份。只读固定快照比对身份、版本、逐行账本、schema、完整性与外键，随后 Online Backup API 写入。测试覆盖外来身份、未来版本、账本缺行或改名、额外 schema、外键异常、实际写锁阻塞及恢复后重试。修复前为源码确认。 | FIXED |
| M1a Medium | `fs_sec::read_private_file_checked`、`lock::try_acquire` 先前对文件名校验后另行打开。Windows 检查忽略 owner、DACL 保护位和非基本 ACE。 | 对打开的对象核对类型、Unix UID/mode、Windows owner 与 DACL。读和锁定使用同一文件句柄，拒绝叶项链接和重解析，Unix 拒绝受保护文件硬链接。Windows 测试覆盖继承 DACL 和开放 ACL，Unix 用例覆盖祖先写权限与链接。修复前为源码确认。 | FIXED |
| M1b Medium | 按名称检查祖先无法提供整条路径的句柄绑定。异构文件系统的 ACL、重解析与断电语义缺乏证据。 | Unix 核对祖先权限和受信链接目标，Windows 拒绝配置链中的重解析点。使用受信本机默认目录。其他挂载、可被他人改名的目录及任意 ACL 扩展仅用于合成数据。接入真实数据前须验证句柄相对的创建、发布与删除，以及实际文件系统权限。进程异常退出与断电分别验收。 | DEFERRED |
| L1 Low | 令牌固定数组擦除不覆盖 HTTP 及后端副本，控制错误曾可回传非结构化对端正文。未发现主动记录 Bearer 的路径。 | 标记敏感 Header，临时授权字节和后端读取缓冲按作用域擦除，薄桥缓存使用单份令牌，服务分派前移除认证头。控制回退和健康路径返回受控诊断。凭据轮换、撤销、后端往返和脱敏回归见平台和 Daemon 用例。OS、HTTP 库、环境和内核副本仍受各自生命周期约束。 | FIXED |
| L2 Low | `platform::spawn_detached_background` 曾忽略 Windows 继承标志设置失败。未证实有令牌泄漏。 | 核验标志后临时清除父进程标准句柄的继承并恢复，设置失败拒绝启动并报告。CLI 管道输出与并发后台启动测试覆盖成功路径。强制失败注入和 Windows 显式全进程句柄允许列表待另行验证。 | FIXED |

HTTP 连接默认最多 64 个，每连接只处理一次请求。默认头和体各 2 秒，认证后的体读取与业务处理共享 32 个请求 permit，体上限 32 KiB，处理器 5 秒。12 秒连接寿命覆盖响应排水。关停停止接收后另给 2 秒排水，超时关闭剩余连接并报错。客户端在途取消关闭对应连接并抑制尚未返回的响应，已提交的业务保持有效。该行为依靠锁定 `rmcp 3.12.1` 的无会话连接取消语义。[MCP 取消规范](https://modelcontextprotocol.io/specification/2025-11-25/basic/utilities/cancellation)

## 存储关停与恢复契约

- Daemon 停止接收和排水后关闭存储入口。已接受的请求仍按其取消与截止时间契约排空；已进入提交的事务按 SQLite 提交语义完成。备份读者退出后尝试 TRUNCATE checkpoint，再关闭 SQLite 并 join 工作线程。持有数据目录锁直至数据库关闭及停机回执发布。背景线程可能受本机 I/O 或系统 API 阻塞，析构只关闭入口并保留所有权至线程退出。CLI `stop` 的等待时限只决定何时报告结果未知。
- busy checkpoint 表示 WAL 尚未完全 checkpoint，已提交事务仍依赖 SQLite WAL 恢复。收到关闭 HTTP 回执只表示启动了停机。CLI 必须等锁释放并读取同一实例的停机回执才报告成功。
- 仅内部合成数据测试使用恢复接口。既有活库走版本化迁移，旧备份若无识别身份或版本低于当前版本则拒绝，需要在隔离副本执行并验证显式升级后才可再评估。预检失败不会写入目标。SQLite 备份步骤失败会放弃未完成的目标事务。若已提交后验证失败，明确报告可能已替换，后续只允许离线核查和用已验证的备份恢复。[SQLite Online Backup API](https://www.sqlite.org/backup.html)

## 路径与进程边界

Unix 受保护对象须由当前有效 UID 持有且没有组或其他权限，新建文件和目录请求 0600、0700。可接受 root 维护的系统路径别名及 root 所有的共享 sticky 目录。Windows 在打开的句柄上核对 owner、受保护 DACL 和简单允许 ACE，信任当前用户、SYSTEM 和本机 Administrators，锁文件允许继承这些受信 ACE。运行目录以受保护描述符创建。进程启动仅更改和恢复调用者的标准句柄。[GetSecurityInfo](https://learn.microsoft.com/en-us/windows/win32/api/aclapi/nf-aclapi-getsecurityinfo) · [SetHandleInformation](https://learn.microsoft.com/en-us/windows/win32/api/handleapi/nf-handleapi-sethandleinformation)

## 验证结果

| 验证 | 状态 |
|---|---|
| Windows x64 workspace | PASS · Rust 1.96.0，`cargo fmt --all -- --check`、`cargo check --workspace --offline --locked`、`cargo clippy --workspace --all-targets --offline --locked -- -D warnings`、`cargo test --workspace --offline --locked -- --nocapture` · 45 项通过（包含 WSL2） |
| Phase 0 协议与 Phase 1A 基准 | PASS · `node tests/probe.mjs` 验证同一实例及认证和输入边界；`cargo run --release --offline --locked -p mnemosyne-storage --example phase1a_bench` 退出 0，SQLite 3.54.1，混合检索真值 33/33 |
| Windows + Arch Linux WSL2 Interop | PASS · `WSL2 INTEROP REPORT (archlinux)`，内核 `6.18.33.2-microsoft-standard-WSL2`，NAT 隔离下 Windows 薄桥协商 MCP `2025-11-25`，返回宿主同一实例 UUID，stderr 为空，EOF 后退出 0 |
| GitHub 三平台原生与依赖审计 | 待推送后的 Run、Job ID 与代码 SHA |
| 本机 cargo-deny、cargo-audit | NOT RUN · 本机未安装，使用现有 CI 的 audit 作业 |
| 自定义挂载全路径授权、断电、真实客户端取消与真实记忆数据 | NOT RUN / DEFERRED |

没有新依赖或工具链变更。应在原生回归证据和独立复核齐备后，再由负责人评估是否进入 1C 合成数据验证。项目注册、普通 Agent 凭据、记忆 CRUD、真实数据恢复和 Purge 等能力仍须满足 [Phase 1C 准入契约](security.md#phase-1c-准入契约)。
