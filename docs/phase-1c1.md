# Phase 1C.1 · 身份与授权

负责人认可 [Astra 独立权限边界复核](phase-1c1-review.md)，批准本阶段验收和已审查分支合并，并另行批准 Phase 1C.2 合成数据开发。真实数据接入和线上恢复仍为 **NO-GO**。

## 前置基线

- Phase 1B.1 验收 SHA 为 `5d0f8e89112ac5911ec1acb139a70fa06bd90c48`。GitHub `main` 与本地起点均为 `c1fd551b8ebfd431984627ba31f5807e09da2320`，两者之间的增量仅修改 `PLAN.md`。
- GitHub 重新核对基线 [Run 47652103014](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47652103014) 为 **PASS**。Windows Job `146090273055`、Linux Job `146090272992`、macOS Job `146090273098`、审计 Job `146090272735` 均成功。
- [Astra 最终独立增量复核原文](phase-1b-hardening-review.md)从工作区原样纳入 Git。原文 SHA-256 为 `b76a6385420012b4fc5d3717b8eb6b117d48f3d16357e37829c2dbd0cd1bf00f`。

## 身份与作用域

| 标识 | 生成和生命周期 | 作用域 |
|---|---|---|
| `project_id` | 管理员创建时由服务生成，存于数据库 | 逻辑项目；项目名称可重复，目录和 Git remote 可变 |
| `workspace_id` | 显式注册时生成，重复注册返回原 ID，解绑结束关联 | 本数据库中单个原生目录或显式 WSL 挂载映射 |
| `principal_id` | 数据库生成一个稳定的实例管理员主体。每次显式创建 Agent 生成独立主体 | 认证和审计，管理员主体跨管理令牌轮换与重启保留 |
| `agent_id` | 由服务器与 Agent 主体一起发放，签发多个凭据时保留 | 每个已注册 Agent 运行身份。不从厂商名称、连接元数据或自报 ID 构造 |
| `session_id` | 首次授予主体对项目的访问时发放。scope 改变、凭据轮换与重启保留。移除 grant 后重授产生新 ID | Agent 主体与项目间的逻辑会话。当前不接收厂商会话字段 |
| `memory_id`、`revision` | 领域类型预留；修订自 1 起随提交单调递增 | 项目下单条记忆。Phase 1C.2 实现存储和事务 |

只有已验证的凭据选择主体。Agent ID、会话 ID 及工作区均无独立授权效力。在接收过认证的 MCP 请求后，项目工具在同一 SQLite 语句确认凭据仍有效、读取该主体在指定项目上的 grant，并校验工具固定的 scope。身份、会话及 scope 来自服务端。其他项目和不存在的项目返回同样的 403。无效、过期和撤销的凭据返回 401。未获 grant 的有效 Agent 可初始化、发现工具和检查最小健康信息。

## 管理与 Agent 接口

`POST /control/v1/identity` 使用带 `operation` 的类型化 JSON 请求（控制协议 1.1）。CLI 提供同一受认证入口：

| 命令 | 用法 |
|---|---|
| 创建与查询项目 | `identity create-project <name>`、`identity get-project <project-id>` |
| 工作区管理 | `identity register-workspace <project-id> <absolute-path>`、`identity lookup-workspace <absolute-path>`、`identity unbind-workspace <workspace-id>` |
| Agent 管理 | `identity create-agent`、`identity issue-credential <principal-id> [--ttl-seconds N]`、`identity revoke-credential <credential-id>` |
| 授权管理 | `identity grant <principal-id> <project-id> <read\|write>`、`identity remove-grant <principal-id> <project-id>` |

命令沿用全局 `--data-dir`、`--runtime-dir` 和 `--json`。Windows 宿主注册 WSL 驱动器挂载时传入 WSL 路径，并显式给出 `--wsl-distro <distro> --wsl-mount-root <root>`。PAL 解析至 Windows 目录，检查绝对路径、目录类型、可接受的祖先链和原生目录对象标识。Windows 使用卷序列号及文件 ID，Unix 使用设备号与 inode。目录别名不会静默分配给另一项目。原生和显式 WSL 关联可有各自的工作区 ID，但同一物理目录只能归一个项目。Git Worktree 各自注册。同名项目和目录保持独立。WSL 原生 Linux 文件系统由该环境自己的 Daemon 注册，Windows 端本阶段仅验证本地盘挂载。

Agent 的普通 MCP 配置使用 `mnemosyne mcp --agent-credential <credential-id>`。可调用 `project_context`（需要 `read`）与 `project_check_write`（需要 `write`，仅检查权限）。工具参数仅有 `project_id`。有 `write` 的 Agent 同时有读权限。Agent 无实例管理、授权编辑或清除入口；`daemon_health` 仅返回实例 ID 和协议版本。可信管理员可用显式 `--admin-probe` 复测原 Phase 1B 健康探针，项目 MCP 工具仍需普通 Agent grant。HTTP 返回状态及 JSON-RPC 结果，stdio 转发相同服务端决策，并将 HTTP 拒绝映射为 JSON-RPC 错误。实际厂商客户端的错误展示仍待 Phase 1D 验证。

## 凭据生命周期与信任边界

- 管理员沿用实例令牌、代次检查及受保护的存储。管理员撤销继续走停止监听、排水、WAL checkpoint、停机回执和锁释放。普通 Agent 使用独立的 `Bearer mna1_<hex>` 形式和每凭据专属存储槽。
- 签发生成 256 位 CSPRNG 凭据。Daemon 把凭据交付至操作系统安全存储。Linux 无桌面场景可使用经过校验的私有目录与文件。显式 `--credential-backend file` 用于合成测试，Windows 对文件执行 DACL 校验。SQLite 仅保存带域分隔的 SHA-256 验证值，凭据选择器取验证值的前 128 位。认证使用索引定位并恒时比较完整验证值。管理回执只有选择器、所属主体、后端及到期时间。HTTP 直连的受控调用方以本机安全存储送入 Agent Bearer，薄桥代为读取同一槽位。Agent 明文不会出现在日志、端点发现、数据库、命令行参数或 Git。
- TTL 由管理员指定，默认一天，范围为 1 秒至 30 天。凭据和授权随数据库重启保留。新增凭据不会替换已发放凭据，撤销单个凭据在 SQLite 中留痕，对同主体其他凭据无影响。安全存储交付和数据库使用独立提交边界。先提交撤销再清理本地副本。清理失败报告部分失败，SQLite 的撤销仍生效。签发在登记失败时尝试清理已交付副本。两次持久化之间进程中止可留下无法认证的孤立副本。到期判断依赖可信本机时钟。
- 薄桥固定选择器并检查加载后的密钥与选择器匹配。重连或收到带实例标记的分派前 401 时只重读同一 Agent 选择器。缺失、替换或撤销返回拒绝，管理员环境变量不参与 Agent 取凭据。未知提交结果仍由调用方核查，薄桥不重放已发送的请求。
- 凭据撤销、grant 变化和项目授权读取由同一工作线程排序。入站已过认证、正文仍在传输时，若随后撤销凭据，项目请求在查询时返回 401 且无重试标记。若仅移除 grant 或降级 scope，返回 403。授权查询已读出的结果可发送完毕。管理请求持有现有管理锁，确认代次后执行，冲突的并行管理请求可收到 409。管理请求断开后结果可能未知，调用方应先查询状态再采取下一步。
- 同一 OS 用户下，Agent 凭据只约束服务入口。拥有该 OS 用户权限的进程仍可能读取或操纵同用户进程、文件和密钥环。路径登记只记录管理员批准的绑定，当前不提供文件内容读取。网络保持 IPv4 loopback，防火墙和 WSL 网络模式沿用既有设置。

## 迁移与备份

Daemon schema v3 使用原有 `StorageWorker`、WAL 与版本化迁移。保留应用标识 `0x4d4e454d`、v1/v2 迁移账本及旧启动记录。项目、工作区、主体、Agent、凭据、项目 grant 与管理审计使用 STRICT 表及外键。单管理员、每主体单 Agent、凭据选择器和验证值、每主体项目 grant、会话及环境内路径和对象映射有唯一性约束。跨环境的同一目录归属检查在注册事务内执行。管理事件与业务变更共同提交。事件记录时间、管理员 ID、操作类型、目标 ID 与项目 ID。记忆正文、令牌和本机路径不进入审计事件。

v3 检查继续使用已验收的应用身份、版本、账本、schema、完整性与外键预检。v2 活库按迁移升级。v2 备份直接恢复至 v3 被拒绝。v3 备份可能包含早期凭据状态，恢复旧快照可能恢复此前的资格，因此线上恢复和真实数据恢复仍受独立门禁。此阶段的备份验证限内部合成夹具。Storage 直接引用内部协议类型和已锁定的 `subtle 2.6.1`（BSD-3-Clause）作恒时比较，锁文件中的外部版本保持原样。

## 验证

| 验证 | 结果 |
|---|---|
| Windows x86_64 workspace 全量测试 | **PASS** · 原生 Rust 1.96.0，`cargo test --workspace --offline --locked -- --nocapture`，53 项通过 |
| Windows 构建与静态检查 | **PASS** · `cargo fmt --all -- --check`、`cargo check --workspace --offline --locked`、`cargo check --offline --locked -p mnemosyne-storage`、`cargo clippy --workspace --all-targets --offline --locked -- -D warnings` |
| Phase 0 与 Phase 1A 回归 | **PASS** · `node tests/probe.mjs` 通过双 Wire 客户端与认证/输入边界；`cargo run --release --offline --locked -p mnemosyne-storage --example phase1a_bench` 退出 0，SQLite 3.54.1，混合检索 33/33 |
| HTTP 权限、过期与在途变更 | **PASS** · `project_scope_uses_authenticated_subject_and_revocation_survives_restart` 覆盖跨项目和跨主体、无 grant、读写、伪造、阻止普通 Agent 管理、到期、撤销和重启。100 Continue 确认请求已受理后再降级或撤销 |
| CLI / stdio 拒绝、重连和凭据槽替换 | **PASS** · `agent_stdio_pins_credential_across_reconnect_revocation_and_slot_replacement`。已绑定项目 B 的 cwd 不授予 A 访问 B。用 B 的秘密替换 A 的槽位仍无法绕过 401 |
| 工作区与 Git Worktree | **PASS** · Windows 实际 Git Worktree、同名目录、路径拼写/大小写别名、WSL 挂载映射重复与冲突、解绑 |
| WSL2 Interop | **PASS** · 本机 Arch Linux WSL2 的 Phase 1B 管理诊断桥通过。另用 `wslpath -u` 得到真实挂载路径，注册和查询返回同一映射。合成 Agent 经宿主 `mnemosyne.exe mcp --agent-credential` 连到同一实例，读取 A、拒绝 B，EOF 退出 0。两次均使用本机测试进程 |
| SQLite 迁移、原子审计和恢复预检 | **PASS** · `daemon_v2_upgrade_preserves_ledger_and_identity_writes_are_atomic`，覆盖升级、外键触发整笔回滚、授权状态、旧备份拒绝、v3 合成备份和重启 |
| Phase 1B.1 窄边界 | **PASS** · 在修复前加入 `99.0` 加损坏 `instance_id` 的夹具，Daemon 继续运行，等待拒绝退出的回归失败。修复后返回不兼容错误并原样保留文件。普通损坏继续隔离，独立邻居保持可用 |
| 三平台 CI、Storage 独立构建和审计 | **PASS** · 四个作业均通过，见下表 |
| OS 钥匙串 Agent 专项、非默认文件系统、完整路径 M1b TOCTOU、真实客户端取消、断电恢复、真实记忆 | **NOT RUN / DEFERRED** |

提交前曾遇到沙箱临时目录的 Windows Win32 路径及 DACL 检查失败。改用仓库内隔离临时目录并在原生权限下运行后，取得上表运行证据。无需调整产品权限规则或网络配置。

### 三平台原生 CI

被测提交为 `3cfa43091cf90875bf56a30c0d0196fe1d600fd7`，私有分支 `codex/phase-1c1-identity` 推送触发 [Run 47751488656](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47751488656)。该提交的原生作业均通过 fmt、workspace check、Storage 独立 check、Clippy、workspace tests、Phase 0 Wire 探针和 Phase 1A 基准。托管 WSL2 缺少对应运行环境时使用原有跳过逻辑，WSL2 实跑单列于上表。

| 平台或审计 | Job ID | 结果 |
|---|---|---|
| Windows x86_64 · `windows-2022` | [146405092053](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47751488656/job/146405092053) | **PASS** |
| Linux x86_64 · `ubuntu-24.04` | [146405092099](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47751488656/job/146405092099) | **PASS** |
| macOS ARM64 · `macos-15` | [146405091612](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47751488656/job/146405091612) | **PASS** |
| 依赖审计 · `ubuntu-24.04` | [146405092123](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47751488656/job/146405092123) | **PASS** · `cargo deny check` 与 `cargo audit` 均通过，扫描 227 个锁定依赖 |

本机未安装 `cargo-deny` 和 `cargo-audit`，本机单独运行记为 **NOT RUN**。审计结论来自上表的 CI 作业。

Phase 1C.2 准入以本阶段的原生 CI、独立权限复核与负责人批准为条件。复核应关注凭据验证与变更排序、跨项目拒绝、受保护的交付与薄桥选择器绑定，并确认后续记忆写事务将授权检查纳入提交边界。完整路径 M1b、实际断电、官方客户端取消和真实数据门禁保持开放。
