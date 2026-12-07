# Mnemosyne Phase 1C.1 独立身份与授权复核

**结论：1C.1 在可信本机目录、隔离数据库与合成凭据范围内通过，建议负责人合并。1C.2：CONDITIONAL GO，仅限经负责人批准后的合成数据开发。真实记忆数据和线上恢复：NO-GO。** 未发现当前入口绕过主体、项目、scope 或管理权限的证据。本轮不代替负责人合并、提交、推送或启动 1C.2。

## 基线与证据

- GPT-6.2 Astra High 仅审 `codex/phase-1c1-identity` 的两个提交。基线 `c1fd551b8ebfd431984627ba31f5807e09da2320` 是远端 main；审查头 `b1d73e16fa23d7c1b2b0924ecacd6ec7110972c9` 与远端分支及本机 HEAD 一致。实施提交 `3cfa43091cf90875bf56a30c0d0196fe1d600fd7` 实际触发 CI；头提交仅更新 `docs/phase-1c1.md`，标记 `[skip ci]`，没有新运行。行号均以分支头为准。
- 核对实际 [Git Diff](https://github.com/zhazhongshizi/Mnemosyne/compare/c1fd551b8ebfd431984627ba31f5807e09da2320...b1d73e16fa23d7c1b2b0924ecacd6ec7110972c9)、PLAN、AGENTS、相关 ADR、security、[阶段报告](phase-1c1.md) 和 [1B.1 最终复核](phase-1b-hardening-review.md)；复用未改基础设施结论。证据来自静态源码、已有测试断言和 CI 日志；未另跑测试，未进行漏洞复现。
- [Run 47751488656](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47751488656) 四个作业均成功。Windows x64 `146405092053`、Linux x64 `146405092099`、macOS ARM64 `146405091612` 均执行独立 Storage `cargo check`、全工作区检查和测试；审计 `146405092123` 的 cargo-deny 与 cargo-audit 实际通过。三项重点权限测试及损坏端点 CLI 回归在三个原生作业均有 `ok`。本机 Windows 53 项及 Arch WSL2 属于既有阶段报告证据，不是本轮复跑。WSL 报告使用测试进程驱动 Windows 薄桥，不代表厂商原生客户端已验收。

## 已确认的正确实现

### 身份、权限与并发

- 项目和工作区 ID 由服务发放，单一管理员主体跨重启稳定，每次创建 Agent 分配独立主体与 Agent ID。逻辑 `session_id` 绑定主体和项目 grant；修改 scope 保留，移除后重授生成新 ID。cwd、工作区、Git remote、客户端自报身份和厂商会话不授予权限。（`crates/storage/src/identity.rs:106–146,168–195,226–245,305–348`；`crates/storage/src/identity_v3.sql:1–63`）
- HTTP 中间件移除认证头再分派；普通 Agent 不可使用控制面，管理员实例凭据也不能直接调用普通项目工具。项目 MCP 只接受项目 ID 并拒绝未知参数，工具固定所需 read/write，stdio 走同一服务端判定。（`crates/daemon/src/lib.rs:267–318,352–380`；`crates/daemon/src/mcp_server.rs:17–28,46–118`）
- `authorized_project()` 在同一 SQLite 查询重验有效期、撤销状态、主体、grant、项目和 scope；查询和管理变更经同一 worker 排序。有效凭据无权访问时，不存在项目与未授权项目同样返回 403；失效凭据返回 401。已经入站认证但还没到查询点的请求，可被先提交的撤销或降权拒绝；已经授权读取的结果可完成发送。**这是读取的一致性边界，不是未来写事务的授权许可。**（`crates/storage/src/identity.rs:280–302,351–408`；`crates/daemon/src/lib.rs:352–380`）

### 凭据与薄桥

- Agent 随机秘密与管理员 Bearer 格式分离；SQLite 存域分隔 SHA-256 验证值而非明文。128 位选择器用于索引和交付槽，命中后仍对完整验证值做恒时比较；这不等于整条 HTTP 路径恒时。签发回执不含秘密。（`crates/platform/src/credentials.rs:44–69,86–159`；`crates/storage/src/identity.rs:249–277,351–374`；`crates/daemon/src/identity.rs:175–228`）
- Agent 模式显式选择凭据，薄桥重连时只读原槽并核对选择器，不回退管理员凭据。带对应实例标记的业务分派前 401 才可能触发一次重读，项目复核返回的 401 无重试标记；发送后断连或超时不自动重放。检查到的正常回执、命令行、数据库与端点不输出明文；不把这写成所有 OS 与内存副本都已审计。（`apps/mnemosyne/src/main.rs:248–274`；`crates/platform/src/credentials.rs:218–247`；`crates/bridge/src/stdio_bridge.rs:238–243,388–413,596–618`）
- Agent 撤销先提交 SQLite，再清本地交付槽；清理失败不恢复当前数据库资格，不关停 Daemon，不改其他主体。管理员实例撤销留在 1B.1 独立优雅停机路径。服务授权不等于同 OS 用户进程之间的隔离。（`crates/daemon/src/identity.rs:230–247`；`crates/storage/src/identity.rs:280–302`；`crates/daemon/tests/daemon_security_and_lifecycle.rs:306–343`）

### 工作区、迁移与端点

- PAL 规范化目录、检查链接和重解析点与祖先约束，Windows 取卷与文件 ID，Unix 取设备号和 inode。按路径与物理对象限制归属；Worktree 分别登记，支持受控 WSL 挂载映射和管理员解绑。登记不作为权限来源，WSL 字符串映射也不等于真实挂载证明。（`crates/platform/src/workspace.rs:19–134`；`crates/storage/src/identity.rs:86–103,168–223`）
- v2→v3 保留应用身份、迁移账本及启动记录。身份表使用 STRICT、唯一性及外键，管理变更与审计同事务；失败一同回滚。（`crates/storage/src/identity_v3.sql:1–63`；`crates/storage/tests/identity_migration.rs:12–42,77–171`）
- 1B.1 PARTIAL 已收口：可识别的不兼容控制协议主版本在完整反序列化前就拒绝，保留原记录；相关 CLI 回归三平台通过。不表示完整路径 TOCTOU 已消除。（`crates/platform/src/endpoint.rs:82–157`；`apps/mnemosyne/tests/cli_and_stdio_bridge.rs:544–613`）

## 发现

### Critical

无已证实项。没有发现普通 Agent 提升到管理员或越过项目边界的当前实现路径；这不是任意部署的安全证明。

### High：旧 v3 快照可回滚身份状态，阻断真实恢复

结构、版本、账本、健康校验不是授权防回退。内部恢复会恢复身份表；旧快照可能带回早期有效的验证值与 grant，删除本机交付槽不能消除外部保留的旧凭据副本。测试覆盖撤销之后留底的 v3 快照，并未证明撤销之前的快照可安全直接恢复。**这是源码确认的设计边界，不是本阶段公开接口上的已复现漏洞。**（`crates/storage/src/backup.rs:240–309`；`crates/storage/src/identity_v3.sql:35–53`；`crates/storage/tests/identity_migration.rs:116–143`）

真实恢复前，在隔离环境验收防回退策略，例如默认停用恢复来的 Agent 凭据、复核恢复来的 grant，再由管理员重新授权及签发；不能只靠确认弹窗、钥匙串清理或同版本兼容性检查。

### Medium：管理签发回执丢失没有可用的状态对账

签发先存交付槽、再提交 SQLite、最后返回选择器。若仅存交付槽而数据库未提交，孤立副本不能认证；若 SQLite 已提交而回执丢失，槽与有效凭据都已存在，但管理员没有列举、状态查询或关联操作键；重试可能额外签发。没有证据表明秘密因此泄漏。管理操作可能在调用方失联后继续，是有意设计；问题是文档所说的「先查询状态」在这个操作上没有实用接口。（`crates/daemon/src/identity.rs:76–105,175–228`；`crates/protocol/src/identity.rs:55–87`；`docs/phase-1c1.md:43–45`）

使用真实凭据之前补管理员仅元数据查询、可关联的操作键与回执、结果未知语义和到期槽回收。不能在查询中暴露秘密。当前合成凭据可保留此项并限制寿命。

### Medium：目录对象移动后可能仍返回旧登记路径

重复登记或查询可以按对象标识匹配原记录，但返回持久化的旧 `canonical_path`，移动后的路径刷新语义未定义。当前仅管理员登记界面使用，普通项目工具不读取文件，并非当前跨项目访问路径。（`crates/storage/src/identity.rs:86–103,168–195`）

明确区分登记时路径与当前绑定；需要时做受控重绑，未来文件访问必须验证当次打开对象，不沿用历史路径授权。

### Low：限制安全和平台声明

TTL 依赖本机墙钟；未验证时钟回拨、真实钥匙串故障、断电及崩溃间隙。恒时摘要比较不等于端到端响应不可区分。M1b 全路径 TOCTOU、非默认文件系统和真实客户端取消均未验收。

## 重点回归覆盖

| 用例 | 已核实覆盖 | 不代表 |
|---|---|---|
| `project_scope_uses_authenticated_subject_and_revocation_survives_restart`（`daemon_security_and_lifecycle.rs:88–363`） | 主体与项目隔离、统一 403、伪造字段拒绝、Agent 控制面拒绝、已认证在途请求遇到降权或撤销、到期与重启 | 尚未实现的 1C.2 写事务 |
| `agent_stdio_pins_credential_across_reconnect_revocation_and_slot_replacement`（`cli_and_stdio_bridge.rs:287–437`） | 真实薄桥进程选定槽、重连不切主体、撤销拒绝、cwd 无独立权限 | 所有钥匙串后端、实际厂商客户端 |
| `daemon_v2_upgrade_preserves_ledger_and_identity_writes_are_atomic`（`storage/tests/identity_migration.rs:12–177`） | 迁移、失败一并回滚、审计和启动账本、会话/grant 生命周期、当前 v3 合成恢复 | 旧快照授权防回退或断电 |
| 损坏端点 CLI（`cli_and_stdio_bridge.rs:544–613`） | 可识别的不兼容版本拒绝、保留原件，以及邻居不受影响 | 完整路径 TOCTOU |

## Phase 1C.2 事务门禁与阶段处置

1. **1C.1：建议负责人合并，限合成数据范围。** 未发现必须在此合并前修复的实质性阻塞。本轮停止，不扩大审查。
2. **1C.2 合成数据：CONDITIONAL GO，另待负责人批准。** 不缓存 `authorized_project()` 的读结果来批准写入。SQLite **同一写事务**内，从已认证请求重新核对有效凭据、主体、项目、scope 与目标归属；把授权、CAS、正文、修订、索引、审计和幂等回执一起提交或回滚。幂等键按 `(project_id, principal_id, operation, key)` 作用域区分并校验规范化请求摘要；同键异参拒绝，返回已有回执前也要做当次授权。撤销、移除 grant 或降权先提交，则后续写入不得通过；业务先提交则取消不会回滚，发送后失败仍是结果未知，调用方通过同键对账而非传输重放。
3. **真实数据和线上恢复：NO-GO。** 除上述并发、回滚、隔离和未知结果闭环，还要解决恢复防回退与签发对账，验收工作区对象边界、实际 Codex/Antigravity 双端项目隔离与取消、M1b/非默认文件系统、断电、归档删除和 Purge。不要因这轮 CI 绿而放行真实数据。

