# Phase 1E · 安全验收与自举准备（E4 独立终审）

历史 E4 独立终审对象为 `7ece556`，结论为限定合成范围 **CONDITIONAL GO**，整体 **PARTIAL**。后续主线已陆续合入限定合成加固、普通 Agent 凭据签发对账、写入许可证（v13）、项目发现（A 批）、工作区配置与桥生命周期（B/B.1/C/D）以及 **E.1–E.3d**（SQLite `v14`、控制 `1.5`、同库双读者，PR #26 合并 `fd18bcf` / 头 `139be00`）。Windows 历史受控真实试用与自举记录原样保留，包括[无模型 MCP](phase-1e-controlled-real-trial.md)、[单厂商 Antigravity App](phase-1e-native-real-trial.md)、[Codex App 合成预检](phase-1e-codex-native-precheck.md)、[Codex 写入 → Antigravity 只读恢复](phase-1e-cross-vendor-handoff.md)（`1f023c1` 限定 PASS，反向未执行）、[跨启动与 26.46h 隔夜只读验证](phase-1e-persistence-verification.md)（合成、正常停机）、`91acc0d` [首次有限真实自举](phase-1e-limited-bootstrap.md)（v12，写入保留 `PASS WITH PROCEDURAL DEVIATION`）、`d9c92b5` [真实库跨停机只读恢复](phase-1e-real-db-readonly-recovery.md)（限定 PASS，不覆盖首次写入偏离），以及独立记账的非 `main` 本地历史提交 `efea3bf`（2026-12-14 `v13/1.4` 单向受控真实交接）。E.3d 另取得 [Windows 双端 Desktop 同工作区只读人工验收](phase-1de-e3d-desktop-windows.md)三项 PASS；PR #26 远端 CI [Run 51545955447](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51545955447) Windows/Linux/审计通过、macOS ARM64 因 runner 容量取消仅获单次豁免（原生仍缺）。[独立终审](phase-1e-final-review.md) · [风险登记](phase-1e-risk-register.md)

整体 Phase 1E 仍为 **PARTIAL**，实际受管恢复按[决策 A](phase-1e-recovery-decision.md) 保持关闭，**Phase 2–5 未批准**（无实现授权）。异常断电恢复、Linux/macOS 真实试用、开放真实写入、正式自举、长期无人值守、既有快照/线上恢复维持原有门禁。演进路线见[产品路线修订稿](product-roadmap.md)。

## 写入许可证与测试就绪判定

[PR #11](https://github.com/zhazhongshizi/Mnemosyne/pull/11) 合并了限定合成范围的写入许可证（SQLite v13、控制 1.4）。[PR #12](https://github.com/zhazhongshizi/Mnemosyne/pull/12) 仅加固 CLI 测试就绪判定。项目保护须由管理员显式启用，未启用项目保留原有写入规则。受保护写入还须满足原有 grant、确切凭据、授权版本、实例、代次、操作、时间及预算要求。详见[实现记录](phase-1e-write-guard-implementation.md)。既有真实库恢复证据来自旧版本，不证明 v13 真实迁移或真实写入已获批准。

| 被测提交 | CI 与审查结论 |
| --- | --- |
| #11 分支 `09c07cf` | [48778370929](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48778370929) 4/4 PASS。PR 记录针对修复后的独立增量复审 GO，保留 `5d480b3` 原 NO-GO。 |
| #11 合并 `5a6cfdb` | [48781706717](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48781706717) 3/4，[Windows 149971535895](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48781706717/job/149971535895) 在 workspace 测试失败。当时仅有通用超时，具体触发原因仍未知。 |
| #12 审查头 `1c3cb09` → 合并 `0ec0629` | [48928022751](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48928022751) 4/4 PASS。Windows 150483164733、Linux 150483164812、macOS 150483164745、审计 150483164459。四个测试文件改为核验同实例认证 status、统一 5 秒截止并保留脱敏诊断，生产启动与 CI 配置均未改。 |

### Phase 1D/1E A 批

[项目发现合同](adr/010-project-discovery.md)仅为已认证普通主体提供有界的可读项目列表。HTTP 与 stdio 经同一服务授权。真实工作区接入、客户端重载和空闲桥清理另行验收。本批不改变受管恢复决策 A 或其他阶段门禁。

## E1 已验证的有限合成流程

在 Linux x86_64 云端、原生 ext4 隔离锚点、Rust/Cargo 1.96.0，用当前源码和锁定依赖执行：

```sh
bash tests/native-ext4-recovery.sh <绝对路径的隔离-ext4-锚点>
```

脚本只接受显式目录路径；从同一源码树用 Cargo 构建 Storage 测试产物，按 Cargo 的 JSON 构建产物记录取出唯一匹配的测试二进制，再运行 Platform 的专用原生测试。只在锚点下创建随机合成夹具目录，并检查原生 Linux 内核报告的挂载类型和已打开文件描述符对应的挂载 ID。锚点与夹具不能指向真实应用数据；测试不扫描、读取、启动或修改既有真实数据库。若缺缓存，先按仓库原流程准备锁定的依赖；若挂载不支持，保留 NOT RUN，不能改用模拟替代。

- 两个独立合成项目生成保留内容、手动 checkpoint 引用、另一项目的已清除记忆、旧权限和凭据。关闭 Storage 后核对没有遗留 WAL/SHM/listed journal；精确摘要封存，模拟丢失的只有测试造出的活动文件。原始封存件字节不变。
- Storage 子进程校验封存摘要，生成隔离候选；候选事务将代次和权限前推、重建 FTS、保留有界无正文结果及防重放状态。
- 两次实际 Linux 子进程退出均释放同一把本机 OS 排他锁（不展开析构）：先持锁持久化 pending 后退出（77），再由另一个进程同目录发布候选并同步、尚未写 Open 即退出（78）。两次重启均先看到 pending，夹具仍拒绝启动，即使后一个窗口已出现健康的新活动文件。在切换前的候选与切换后的活动文件都用绑定确切 SHA 的只读 SQLite 检查实际准备收据、操作 ID、代次及安全时间下界；两份证据一致才完成见证。随后 Storage 子进程重新打开，验证保留内容、checkpoint、旧凭据、grant、废弃代次及仍在窗口的旧请求均未错误生效。
- Purge 的独立合成回归验证：恢复的无正文结果随修订清除，仍有效的作用域 HMAC 在同一事务内保留并从清除时计算防重放期限。越过旧恢复窗口后，保留期内仍拒绝该旧键。旧请求从未被实际执行或变成新写入。
- 本轮本机结果：完整 ext4 子进程夹具 **PASS**；独立的 ext4 同锁和状态机探针 **PASS**；受影响两包 Clippy（`--offline --locked --all-targets -- -D warnings`）与对应 Rustfmt **PASS**。三平台编译、常规回归和依赖审计以各固定提交的 CI 核对为准，不能替代专用 ext4 证据。

## 仍不具备的能力

夹具中的待处理拒绝不是 `RunningDaemon::start` 的实际启动门禁，分支没有真实恢复入口。Linux ext4 结论仅限该定义明确的原生夹具；实际文件系统掉电、宿主 VFS 与祖先路径端到端绑定、生产时钟来源、受审管理权限与单例启动连接、Windows/macOS/WSL2 恢复仍 NOT RUN / 未启用。合成子进程退出不等同模拟 I/O 故障、虚拟机断电或真实物理断电。

剩余 E2/E3/E4 见[风险登记](phase-1e-risk-register.md)。Phase 1D 延期的厂商模型项目未重跑。

### 实际启动的临时拒绝门禁

当前版本在 Daemon 持有对应排他锁后、处理端点及建立 SQLite worker 前，识别本机恢复见证或 SQLite 文件中的受管应用标记。存在任一信号即拒绝走普通启动，StorageWorker 独立拒绝直接打开受管标记库；通用备份恢复仍只接受合成验证库。持久标记用于区分格式，不单独证明安装身份，也不宣告恢复支持。

故障路径通过 Linux x86_64 / Rust 1.96.0 的 `cargo test --offline --locked -p mnemosyne-daemon --test managed_startup_boundary`：无见证的测试受管库搬移后仍安全拒绝，原 DB 字节不变、不产生新 SQLite sidecar；单独见证既无法让 Daemon 新建数据库、端点或凭据，也无法让直接 StorageWorker 从已知 Daemon 库路径创建新库；普通未受管 Daemon 启停重开不受影响。当前尚无真实受管入组或打开流程。未来只允许新建隔离合成目录，安装 UUID 须同时绑定 SQLite 与独立见证，并核验稳定管理员、读出的时间下界和代次。旧版本可能在拒绝陌生 application ID 之前尝试打开 SQLite/WAL，不能在受管路径使用旧程序或其他执行器；不声称对已安装旧版本可补上门禁。若受管标记、目录见证及其他可信状态同时毁损，不能仅靠现存路径认出是哪次安装。

### E2 操作说明

工作区正常搬移后的管理查找/登记由当前 HTTP 控制层返回通用 409。管理员需保存原工作区 ID，确认确实搬移后，用原 ID 显式解绑，再把新路径绑定到预期项目；不依路径或新目录推断权限。对已搬移的同一对象不自动改库，也不允许另一项目覆盖原登记。此次证据来自 Linux 原生目录搬移、PAL 规范化与 Storage 契约回归；实际 HTTP/CLI 演练、Windows 联接和 WSL 映射实机及完整路径 TOCTOU 仍 NOT RUN。
拒绝可能仍会创建普通目录或更新锁诊断；不承诺完全零文件系统写入。官方备份文件输出仍须在未来启用受管流程前清点并禁用写入受管命名空间。

[E1 运行入口未决设计](phase-1e-recovery-decision.md) · [E4 合成自举筹备](phase-1e-synthetic-bootstrap.md)

在目录存在受管见证时，直接 StorageWorker 对 `mnemosyne.db` 的常见 ASCII 大小写形式同样先拒绝；Linux 合成普通拼写变体未创建文件。此范围不等于全部文件系统别名或 VFS 同对象保护，实际受管启动按负责人已批准的 A 继续关闭。

**E4 历史模型无关合成协议演练 PASS**。从演练实现版本构建实际 CLI，以 `--rehearse-1e` 执行明确手动 checkpoint 交接、独立观察和隔离清理；模型调用 0。不报告人均节省人工或用量，未涉及正式客户端、真实自举或任何恢复。复现命令、操作计数和界限见[演练记录](phase-1e-synthetic-bootstrap.md)。

### E3 · 合成 Purge 提交后进程中断

Linux x86_64 / Rust 1.96.0：`cargo test --offline --locked -p mnemosyne-storage --test crash_recovery committed_purge_remains_reconcilable_after_process_exit -- --exact` PASS。在独立合成子进程内，正常 SQLite 只读快照使已提交 Purge 的 WAL TRUNCATE 返回 BUSY，随后进程在保持两个句柄且未返回业务结果的情况下直接退出。父进程重开前确认 WAL 有未截断帧；重开后，墓碑只读核对、删除后的正文/修订/索引/回执缺失、唯一 Purge 审计、旧键拒绝、同项目对照记忆及再次截断均得到验证，没有重做 Purge。该 Linux 开发证据补充已验收的优雅停机版本。固定提交的三平台工作区测试后来分别运行通过；这不代表物理断电、文件系统故障、HTTP/客户端实际丢回执、真实快照恢复或设备擦除。


## 固定提交与 CI 证据

保留早期私有阶段冻结复核：例如同为 `18971f9` 的 [47986717244](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47986717244) 各作业无可核验的测试步骤。当时未获得测试证据；下表公开后重新跑出的基线不能倒填为早期私有运行 PASS。

| 被测提交 | 原生运行证据 | 范围 |
|---|---|---|
| `18971f9d7995a0e3d9e7941704f2f073482d5345` | [47994305463](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47994305463) 4/4 PASS | 本批 E2/E3 联合增量前的基线；不替代后续代码验收 |
| `684154f9ba1c652da734884fefff33dada1e95f5` | [47995311552](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47995311552) Windows、Linux、审计通过；macOS [Job 147237119639](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47995311552/job/147237119639) FAIL | 新的合成 Purge 重启测试在 macOS 临时路径别名的只读打开收到 SQLite 1550，未达到进程中断场景 |
| `7ece556adaf0e97de147146c868616f9b6c43e77` | [47998247492](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47998247492) 4/4 PASS | 只规范化刚创建的合成夹具路径，保留 `NOFOLLOW`、进程退出、维护与重启断言，未改生产代码 |
| `308d789932951f2a959d3749a82bcf0e15ad4707` | [48005649839](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48005649839) 4/4 PASS | 负责人批准合并 Phase 1E 限定合成安全加固至 `main` |
| `0927352dfb9636dbd8a5330cfb18fa9805926c85` | [48025480964](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48025480964) 4/4 PASS | 合并普通 Agent 凭据签发对账（SQLite v12，见[对账说明](windows-credential-reconciliation.md)）；首次 Windows 单项目无模型 MCP 受控真实试用固定基线 |
| `821f5bc` / `d968b36fe167297ee3f2a6ae5e531bbbdd76008f` | [48467212582](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48467212582) / [48468073718](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48468073718) 4/4 PASS | 定向更新被 yank 的 `serde/serde_core/serde_derive 1.0.229 -> 1.0.230`（仅 `Cargo.lock`）并同步无模型受控真实试用文档；Windows Antigravity App `2.39.0.0` 原生合成预检与首次受控原生真实记忆试用固定基线 |

最终原生 Jobs：[Linux x86_64 147246790894](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47998247492/job/147246790894)、[macOS ARM64 147246791252](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47998247492/job/147246791252)、[Windows x86_64 147246791265](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47998247492/job/147246791265)。格式、工作区/Storage 单包检查、Clippy、Rust 工作区测试、Wire/轨迹测试、普通合成 stdio 工作流和存储基准均通过。[审计 147246791356](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47998247492/job/147246791356) 的 `cargo-deny`、`cargo-audit` 均通过。标准 CI 的普通合成 stdio 工作流不是 `--rehearse-1e` 演练或真实厂商客户端。[独立日志复核](phase-1e-final-review.md#2-可追溯证据)核对 Windows 94、Linux 96、macOS 93 项 Rust 测试通过，并在 macOS 实际确认合成 Purge 重启用例通过。

## E2 · 补充本机证据

- Windows TUF 以 `18971f9` 加精确 E2 单补丁（SHA-256 `9fc9e94491715e251f65e0bcc86016239204101bbf84f0e212a0f03648fa166f`）验证 5/5：普通长路径写替换、非受保护的继承 DACL 拒绝，以及三个相关启动/生命周期回归。设置 ACL 与写入指向同一个临时文件句柄；关闭后，普通路径复验/重命名仍不证明整个祖先链或 SQLite 主库与日志的对象绑定。
- 另一轮历史 TUF `17d10962bd35c6d70fdebe371ab2f946d94a78ea` 的真实 Windows Credential Manager `OsKeyringOnly` 与显式 Arch WSL2 跨环境 Interop 合成专项分别 PASS。这是对应历史源码和夹具的证据，不是当前 SHA 的后端验证、二次清理标记验证或任意 Windows/WSL 配置支持；macOS Keychain、Linux Secret Service 实际后端未执行。专项范围见[原生复测说明](phase-1e-native-probes.md)。
- 真实路径支持、完整 M1b、未验文件系统组合、实际受管恢复均未因此放行。E1 的[关闭决策 A](phase-1e-recovery-decision.md)不变。


### 终审后续边界与首次 Windows 受控真实试用（2026-12-09）

- **首次 Windows 单项目受控真实试用 PASS（限定范围）**：在 `main` @ `0927352dfb9636dbd8a5330cfb18fa9805926c85`（0 Rust 生产代码修改，`mnemosyne.exe` SHA-256 `a0452d73eea8468c2b6e44da394b830cdcf7b5a872701dadc1fbf416d2975149`）上，使用冻结的 `1.2.0-r6` 试用助手完成受控真实数据试用（单本地账户、私有 NTFS 目录、单项目、`127.0.0.1` 回环、`os-keyring`）。`r6` 助手由负责人接受有限风险后通过 Developer 定向验证（`7/7 PASS`）并冻结，**未获得新的 Astra 独立验收**，不合并入主线。完整脱敏记录见[受控真实试用报告](phase-1e-controlled-real-trial.md)与[结构化脱敏证据](evidence/phase-1e-controlled-real-trial-evidence.sanitized.json)。
  - **Attempt 1（异常中断与精确核销）**：`Start` 命令退出时，Antigravity `run_command` 的 Windows Job Object 回收了子进程树（`HOST-WIN-JOB-OBJECT-01`），导致 Daemon 与 Watchdog 同步退出。写入前健康检查立即拦截，**未发生业务记忆写入**（`writes_used=0`，`checkpoints_used=0`）。经负责人授权，在原目录使用原二进制临时执行受控清理，精确核销全部 3 个残留凭据（`CredReadW: 0 -> 1168`）并确认停机、无残留进程。
  - **Attempt 2（单会话连续执行 PASS）**：采用单条连续 PowerShell 会话在 **`10.755s`** 内依次完成 `Start -> Write -> Search -> Checkpoint -> Receive（独立只读身份） -> Budget/Reconcile -> Shutdown`，写入 1 条经负责人确认的非敏感真实记忆（正文已脱敏，278 B）与 1 条交接 checkpoint，完成精确检索、只读身份回读及全部 3 个凭据核销（`CredReadW = 1168`），确认服务停止且无残留进程。
- **宿主约束 `HOST-WIN-JOB-OBJECT-01`**：Windows 上 Antigravity `run_command` 绑定的 Job Object 会在命令退出时终止派生子进程树，阻止跨命令维持常驻 Daemon。后续常驻服务与原生客户端集成设计不得寄宿于短暂工具子 shell，亦不绕过宿主 Job Object 隔离，而应采用独立宿主终端、官方受控启动入口或经独立审定的服务管理方式。
- **保留原有 PARTIAL 项与未放行边界**：
  - 本轮通过的是**无模型 MCP 协议层真实数据试用**，**不等同于**厂商客户端（Antigravity / Codex）原生真实数据接入或正式自举。
  - E2 的文件句柄仍仅绑定 Windows 普通临时叶的 ACL/写入，不绑定受控运行根到最终叶，亦不绑定 SQLite 主库、WAL、SHM 与锁的实际生命周期。E1 继续 **PARTIAL，A 保持关闭**。
  - E3 的 8192 行为每项目保留修订软门槛，并非字节、主体、全库、索引或紧急维护空间配额；共享 FTS5 BM25 与时序不隔离，不同信任域暂不共库。
  - Linux/macOS 真实试用、正式恢复、真实旧快照恢复、线上恢复、长期无人值守运行、正式真实项目自举及 Phase 2 继续 **NO-GO / 未批准**。

### Windows Antigravity App 原生合成预检与首次受控原生真实记忆试用（2026-12-10）

- **固定基线与外部终端托管**：基于 `main` @ `d968b36fe167297ee3f2a6ae5e531bbbdd76008f`（CI `48468073718` 4/4 PASS，二进制 SHA-256 `388a3293...`，0 Rust 源码与全局配置改动），由负责人在外部独立 PowerShell 终端启动、巡检与停机 Daemon，完整避开 `HOST-WIN-JOB-OBJECT-01` 约束。
- **两轮原生合成预检（Antigravity App `2.39.0.0`）**：
  - Round 1（PARTIAL）：确认 `Request Review` 逐次审批写入、服务端回读与 Writer 撤权；但 Reader 阶段因共用插件/服务名 `mnem_mem` 导致 `language_server.exe` 复用已撤权的 Writer stdio 桥进程（叠加 `<780s` 凭据到期）而失败。到 15 分钟截止线后立即安全停机核销（5/5 `CredReadW=1168`），并登记 `HOST-AGY-APP-239-MCP-01` 行为约束（`.gitignore` 不得忽略 `.agents/`、新工作区插件异步初始化、同名桥进程复用、移除工作区后桥进程残留）。
  - Round 2（PASS，约 8.5 分钟）：拆分严格 kebab-case 插件与服务键（`mnem-w`/`mem-w` vs `mnem-r`/`mem-r`），系统进程表证实拉起独立只读新桥进程并仅通过 MCP 盲读恢复合成交接内容与原 Daemon 实例；3/3 `CredReadW=1168`，0 残留进程。
- **首次受控原生真实记忆试用（CONDITIONAL SCOPE PASS，约 7 分钟）**：复用独立 `mnem-rw`/`mem-rw` 与 `mnem-rr`/`mem-rr` 插件，在 `Request Review` 逐次审批下写入 1 条经负责人批准的非敏感 `experience` 记忆（`444` B，服务端 SHA-256 精确匹配，正文与标题脱敏）与 1 条绑定 `d968b36` 的 checkpoint 后撤销 Writer；独立 Reader 新桥进程盲读同一原实例 `26c15b15-...`，经中文 FTS 检索命中 `1/1`，完整恢复全部要点与 `agent_report`/`unverified` 来源；WAL `1.21 MiB`、数据+运行 `1.25 MiB`、3/3 `CredReadW=1168`、0 残留进程。脱敏详情见[原生真实试用报告](phase-1e-native-real-trial.md)与[结构化脱敏证据](evidence/phase-1e-native-real-trial-windows.sanitized.json)。
- 当轮证据覆盖 Windows 上的 Antigravity App。E1/E2/E3/1D 的既有缺口继续登记，后续 Codex 接入证据见下节。Daemon 长期托管、真实恢复、自举及 Phase 2 维持门禁。

### Windows Codex App 原生合成预检与跨厂商真实交接（2026-12-10）

- **限定范围 PASS，负责人已接受**。`1f023c1` 上复用已核验的 Windows 二进制。Codex App `26.1201.5006.0` 经项目 TOML 和独立外部 PowerShell 托管的合成服务，完成拒绝后零记录、逐次批准两次写入、撤权后的独立只读盲读和三套凭据核销。App 的工作区信任确认在用户级配置登记精确路径。只读逐次人工点击未独立确认。见[预检报告](phase-1e-codex-native-precheck.md)及[脱敏证据](evidence/phase-1e-codex-native-precheck-windows.sanitized.json)。
- **单向原生真实交接限定范围 PASS，负责人已接受**。`1f023c1` 上由 Codex App 写入一条真实经验和一个 checkpoint，撤权后由 Antigravity App 的新 Gemini 聊天独立只读恢复。同一私有 Daemon，逐次人工审批，命中两条，三个槽位已核销且无残留桥。反向原生真实交接未执行。用户级配置摘要差异的写入来源未确认。[交接报告](phase-1e-cross-vendor-handoff.md) · [脱敏证据](evidence/phase-1e-cross-vendor-handoff-windows.sanitized.json) · [操作口径](phase-1e-cross-vendor-handoff-plan.md)

### Windows 合成持久化跨启动与 26.46h 隔夜只读验证（2026-12-10～2026-12-11）

- **限定范围 PASS（合成数据、正常停机）**。复用 `d968b36` 构建的固定 Windows 二进制（SHA-256 `388a3293...`，Stage 1/2 对应 `1f023c1`，Stage 3 对应 `main` @ `a2b717c`，0 生产代码、0 `Cargo.lock` 与 0 全局配置改动），在外部独立 PowerShell 与同一受保护私有 NTFS 持久化目录上完成三代不同 Daemon 实例（`boot_seq = 1, 2, 3`，`recovered_stale_instance = null`）的顺序验证：
  - **Stage 1 → Stage 2（短时原位重启，`37.02s` 间隔）**：Stage 1 写入 1 条合成 `experience` 记忆与 1 条 `working` checkpoint 并撤权停机；Stage 2 原位重启后确认旧写方凭据被拒（`UNAUTHENTICATED`），新独立只读插件 `mnem-pr` / `mem-pr` 盲读恢复精确一致且只读负向写 0 落库，停机核销 3/3 凭据槽。
  - **Stage 3（跨日隔夜只读补验，`26.46` 小时 / `95,258.48s` 间隔）**：预检确认原库字节与 SHA-256 跨日零漂移；未新建库、未导入/恢复快照、零业务写入；由第三代实例、新短期 `os-keyring` 只读凭据（`TTL = 684s`，硬失效 `+749.36s < 780s`）及全新隔离工作区插件 `mnem-po` / `mem-po`（`agy plugin validate --strict --json` 通过），在全新 Antigravity App `2.39.0` 会话经 `Request Review` 逐次审批完成盲读，完整恢复 2 条记录、原文、随机标记、算术和、检查点 `git_sha`、写方来源与检索命中 `2/2`。约 5 分钟内完成撤权、外部 `token revoke` 停机、`shutdown.json` 核验（`failures = []`）、4/4 Windows 凭据槽 `CredReadW = 1168`（枚举 `0`）、精确释放 `language_server.exe` 残留的 1 个空闲测试桥（`remaining_mnemosyne_procs = 0`）及停机后 `immutable` SQLite 核对（业务表零变更、正文与标题 SHA-256 与 Stage 1/2 一致）。
- **边界声明**：本轮仅证明 Windows 正常停机后的本地合成持久化只读恢复，**不代表**异常断电恢复、正式受管恢复（决策 A 保持关闭）、Linux/macOS 真实验证、长期无人值守或有限/正式自举通过。详见[持久化验证报告](phase-1e-persistence-verification.md)与[脱敏证据](evidence/phase-1e-persistence-verification-windows.sanitized.json)。

### Windows 首次有限真实自举与需求候选（2026-12-11）

- **结论：`PASS WITH PROCEDURAL DEVIATION`**。在 `main` @ `91acc0d844e59cb987306d388a223aca4bbdf4e2`（CI Run `48748813978` 4/4 PASS；复用 `d968b36` 固定二进制 SHA-256 `388a3293...`，0 代码/依赖/全局配置改动）上，经负责人批准新建独立受保护私有 NTFS 持久化真实目录（不复用任何合成或历史试用库），在外部独立 PowerShell 托管 Daemon（存活约 `5.9` 分钟）上创建项目 `Mnemosyne` 并登记正式仓库工作区，写入 1 条经负责人预先确认的非敏感项目基线记忆（`2,093 B < 4 KiB`）与 1 个绑定 `91acc0d` 的手动 checkpoint（`1,126 B`）。独立服务端只读回读与停机后 `immutable` SQLite 核验确认正文与标题 SHA-256 精确一致、中文 FTS5 检索命中准确（`2/2` 与 `1/1`）、写后活跃 WAL `32 B` / `data + runtime = 37,443 B`、3/3 凭据槽 `CredReadW = 1168`（枚举 `0`）、`shutdown.json` `failures = []`、精确释放残留空闲桥后 `0` 存活进程；真实持久化库（`356,352 B`，SHA-256 `836c769b...`）原位保留。
- **流程偏离与未测项**：Antigravity 写入会话实际在 **Turbo** 模式下执行，未切换回原定 `Request Review` 逐次人工审批，**不描述为完全符合原审批要求**；从本次保留真实库执行跨停机后新会话只读恢复标为 **`NOT RUN`**，留待下次实际开发任务单独授权执行。
- **后续需求候选（仅作设计输入，不批准 Phase 2、不改 ADR）**：基于本轮 3 窗口切窗与审批摩擦痛点，整理了“服务端写入授权与硬性预算护栏”“正式项目工作区低摩擦接入及 stdio 桥生命周期”“安全的服务按需启动与托管机制”三项需求候选，严格区分已观察问题、候选方案与尚待审定的架构决策。详见[首次有限真实自举报告](phase-1e-limited-bootstrap.md)与[脱敏证据](evidence/phase-1e-limited-bootstrap-windows.sanitized.json)。

### Windows 首次真实自举库跨停机只读恢复（2026-12-11）

- **结论：限定范围 `PASS`（保留首次写入 `PASS WITH PROCEDURAL DEVIATION`，不扩大适用范围）**。在 `main` @ `d9c92b5378e02d0a1befa52728c2f81ffa7e9c22`（复用 `d968b36` 固定二进制 SHA-256 `388a3293...`，0 代码/依赖/ADR/全局配置改动）上，距首次自举安全停机 **`29 分 27.88 秒`（`1,767.88s`）**后，原位复用既有受保护私有 NTFS 真实持久化库（不新建库、不导入快照、不执行受管恢复），由外部独立 PowerShell 启动新实例（`boot_seq = 2`、`recovered_stale_instance = null`，总存活 `9m 10.68s`），代理侧 `0.86s` 签发独立只读主体、短期 `os-keyring` 凭据（`TTL = 680s`，硬失效 `+756.09s < 780s`）及隔离插件 `mnem-bsr` / `mem-bsr`（`agy plugin validate --strict --json` exit `0`）。
- **盲读与审批合规、业务记录不变与系统元数据正常变化**：全新 Antigravity App `2.39.0` 会话在**全程关闭 Turbo、`Request Review` 逐次人工审批**下经独立只读 stdio 桥完成盲读（0 写入、0 本地仓库文件读取；未授权 UUID 返回 `HTTP 403`；补充 `project_id` UUID 后 `19s` 内恢复全部 2 条记录并准确理解项目现状与下一步任务）。停机后 `mode=ro&immutable=1` 复核 `PRAGMA integrity_check = ok`：业务记忆表零变动，项目记忆与检查点标题/正文 SHA-256 及历史 `git_sha = 91acc0d` 100% 逐字节不变（未因主线前进至 `d9c92b5` 而修改旧记忆）；仅 `daemon_lifecycle_ledger`（`1 -> 2`）与身份审计表（`identity_principals 3 -> 4`、`identity_agents 2 -> 3`、`identity_agent_credentials 2 -> 3`、`identity_admin_events 12 -> 17`）正常记录本轮实例与只读主体生命周期（主库保持 `356,352 B`，文件摘要演进为 `b5b7f59e...`）。撤权与外部 `token revoke` 停机后，`identity_project_grants = 0`、`unrevoked_agent_credentials = 0`、Win32 `CredEnumerateW` 全 `0`（`1168`）、`shutdown.json` `failures = []`、精确释放 `HOST-AGY-APP-239-MCP-01` 残留空闲只读桥后 `0` 存活进程。
- **第四项实际使用痛点（`REQ-CAND-04`）**：实证记录纯 MCP 协议面缺少 `project_id` 发现机制，登记为 **Phase 1D/1E 后续集成设计候选**（不自行确定具体实现、不修改 ADR、不批准 Phase 2）。详见[真实库跨停机只读恢复报告](phase-1e-real-db-readonly-recovery.md)与[脱敏证据](evidence/phase-1e-real-db-readonly-recovery-windows.sanitized.json)。

## B 批工作区接入验收

B 批限定合成验收通过。Windows Codex CLI／Desktop 加载生成配置通过，桌面逐次审批及拒绝通过；Antigravity 仅通过仓外导出、校验、直连和独立无秘密探针，生成插件 App 全链路仍未验证。Antigravity 自动安装关闭；Linux/macOS 官方客户端 NOT RUN。 [脱敏归档](phase-1de-b-windows-local-acceptance.md)。两家桌面 App 的空闲 stdio 桥滞留留作 C 批输入；一次性 Codex 信任条目待操作者清理。整体仍 PARTIAL，真实写入、正式恢复决策 A、C 批及 Phase 2 门禁不变。

## C 批 stdio 桥生命周期验收

C 批在 Windows 三款官方客户端的限定合成验收通过：Codex CLI 需手动重载 MCP，Codex Desktop 需同工作区新开会话；Antigravity App 在硬截止后可由原会话下一次调用按需拉桥，空闲组的新桥触发动作未确认。三个参数仍默认关闭。 [Windows 脱敏归档](phase-1de-c-windows-local-acceptance.md)。阶段整体仍为 PARTIAL，不开放真实数据、正式恢复或后续批次。

## B.1 Antigravity 工作区显式安装验收

[B.1 Windows 脱敏记录](phase-1de-b1-windows-local-acceptance.md)覆盖 Antigravity App 2.40.0.0 的完整插件显式安装、读方恢复、逐次审批、拒绝和权限隔离。写方 App 路径在 [D3](phase-1de-d-windows-local-acceptance.md) 补验。工作区插件槽仍须独占，启动时自动安装保持关闭。

## D 批双官方 App 合成交接

2026-12-13，负责人接受 [D1–D4 全部 PASS，限定 GO](phase-1de-d-windows-local-acceptance.md)。基线为 PR #16 合并提交 `926ab4a`（[主线 CI 49063681991](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/49063681991) 4/4）。Windows 人工监督下，Codex 写入规则和检查点，Antigravity 新会话盲读、换独立写方完成样例并写回，Codex 新会话盲读四段正文，SHA-256 4/4 匹配。两次交接均未人工提供 UUID、标记、正文、检查点或预期答案。

两个受保护写方各提交一次记忆和一次检查点，分别消费 462 B、387 B。两证均核销，四个主体均撤权撤凭。对照项目零业务写入，停机后逐笔核账通过。[风险登记](phase-1e-risk-register.md#d-批交接与管理成本)记录身份切换、额外问答和残留桥成本。整体 Phase 1D/1E **PARTIAL**（2026-12-13 当时状态：尚未进入 E 批；后续 E.1–E.3d 交付与验收见下节，正式恢复决策 A 与 Phase 2 门禁至今不变）。

## E.1–E.3d 实际交付、证据分级与收尾门禁（2026-12-14～2026-12-26）

### 1. E.1–E.3d 实际交付核对

以下交付均面向受信本机管理员与隔离合成 `file` 环境（仅 E.2 额外支持非撤销 `os_keyring` 只读观察），不开启 E1 受管恢复，不构成真实写入或 Phase 2 放行：

| 批次 | 实际交付与协议/Schema | 参考文档 / ADR | 证据状态与边界 |
| --- | --- | --- | --- |
| E.1a / E.1b | `status --summary`、`stop --expect-instance`、端点发布锁、`start --checked`（含配置移除后重启复核与 Windows 显式句柄清单）；控制 `1.4` / SQLite `v13` | [E.1b 合同](phase-1de-e1b-checked-start.md) · [E.1 重启验证](phase-1de-e1-restart-validation.md) | Windows 配置移除后重启限定 CONDITIONAL GO，Job Object 探针记录宿主限制；跨宿主常驻与非 Windows 真机 NOT RUN |
| E.2 | `overview --stdin`（`POST /control/v1/overview`、`overview_v1`）；单目标两跳只读观测，禁止路径/令牌回显 | [E.2 记录](phase-1de-e2-overview.md) | Windows 隔离合成（含受控 `os_keyring` provider 边界）PASS；真实钥匙串、真实库与客户端加载/桥存活为 `NOT RUN` / `unknown` |
| E.3a | `daily remember --stdin --confirm`、`daily status`（v1 单端目标档案） | [E.3a 合同](phase-1de-e3a-daily.md) | remember 写本地档案，status 只读核对，不启停、不签发、不授权 |
| E.3b（b-1 / b-2 + pending） | `daily park --confirm`、`daily parked`、`daily resume --confirm`、`daily reconcile --confirm`（PREPARED→ACTIVATE 门禁、`parked-v1.json`、`resume-pending-v1.json`、`offline_progressed` 阻断） | [b-1](phase-1de-e3b-b1-park.md) · [b-2](phase-1de-e3b-b2-resume.md) · [Windows 回归](phase-1de-e3b-windows.md) · [未决对账验收](phase-1de-pending-validation.md) | Windows 隔离合成与二轮审查修复 PASS；双 Desktop 实操在该批为 PARTIAL / NOT RUN |
| E.3c | SQLite `v14`、控制 `1.5`、`scoped_reader` + `identity_open_by_expiry` 部分索引（解耦 E.2 32 行历史上限）、`/control/v1/daily-reader`、`/control/v1/daily-reissue`、在线/停机显式换证与显式 `v13→v14` 升级 | [ADR-011](adr/011-readonly-credential-lifecycle.md)（Proposed）· [E.3c 合成验收](phase-1de-e3c-synthetic-acceptance.md) | Windows 隔离合成 A–G 组与 5 项阻断修复复核 PASS（10,000 条历史 818 步不变）；真实 Desktop 与真实库升级 NOT RUN |
| E.3d | PR #26（头 `139be00` → 合并 `fd18bcf`）；保持 `v14` / `1.5` / 端点 `2` 与既有 14 个 MCP 工具；v2 同库双读者档案与收据、`/control/v1/daily-readers`、`/control/v1/daily-readers/manage`、`daily add/remove/reissue --client`、`daily resume --reissue --client`、`mcp --managed-client` | [ADR-012](adr/012-shared-readers.md)（Proposed）· [合成验收](phase-1de-e3d-synthetic-acceptance.md) · [Windows Desktop 人工验收](phase-1de-e3d-desktop-windows.md) | 见下节证据分级与 PR #26 CI |

### 2. 非 `main` 历史实测独立补记（`efea3bf`，2026-12-14）

本地 `efea3bf:docs/reports/phase-1de-e1-windows-limited-trial.md`（未合入该基线）记录了 E.1 期间于 2026-12-14 执行的一次单向受控真实交接：使用 `v13/1.4` 受保护新库与独立前台 `os-keyring`，在两个独立空白 Git 根之间完成 Codex 写入、Antigravity 跨启动盲读，结束后已撤权撤凭且无活动配置。该记录**不属于** `daily` 交接路径，且与 2026-12-11 `91acc0d` 的首次有限真实自举库（v12）完全独立，分开记账，不互相覆盖或外推。

### 3. E.3d 证据等级核对与 PR #26 CI

1. **合成验收（Windows x86_64，2026-12-24，PASS）**：见[E.3d 合成验收矩阵](phase-1de-e3d-synthetic-acceptance.md)。基于 `012b6da`（#25）上的 `codex/e3d-app` 冻结工作副本，完成 288 项工作区测试、11/11 双端集成与 2/2 单端旧内容链，以 Node 24 双桥驱动验证了部分场景，A1–A14 逐项保留已测和未测组合。已测包括并发双桥请求、两端各换证 33 次、跨三代停启、局部漂移、移除/重入与中断对账。**证据上限**：仅验证协议、存储、CLI 与合成桥进程，不证明官方客户端发现或 UI 审批。
2. **Windows 双端 Desktop 人工验收（2026-12-25，PASS）**：见原样保留的[脱敏人工报告](phase-1de-e3d-desktop-windows.md)。在 PR #26 合并 `fd18bcf`（与头 `139be00` 同树，调试构建 `fb4c4f68...`）、隔离合成库、`file` 后端与单个普通 Git 根上，使用 Codex Desktop `26.1218.6710.0` 与 Antigravity Desktop `2.43.0.0` 完成三项人工场景（同工作区盲读、人工拒绝 `memory_list`、拒绝后批准 `project_context`）均 PASS，停机等摘要副本只读核账确认七张业务表行数与摘要零变动、授权/活证/许可/签发/槽全部归零。**证据上限与实测观察**：
   - 截图、预存答案、读者身份摘要与本地核账证明客户端展示结果及人工审批/拒绝有效，**不等于**厂商内部调度轨迹、逐请求服务端日志或两个 Desktop 请求在服务端的并发重叠时间测量（并发由合成驱动验证；恢复轮未返回 Agent/Session 字段，不据此断言桥进程或会话标识始终不变）。
   - 关闭两端验收工作区后仍观察到 1 个 Codex stdio Bridge 驻留（已核验身份撤权后定向结束），且 Windows 宿主/工具进程仍持有空工作目录句柄；不可将关闭客户端会话推断为桥已退出或目录已释放。
   - 不覆盖真实用户数据、原生 OS 钥匙串、非 Windows 平台或后续写入能力。
3. **PR #26 远端 CI**：对 PR 头 `139be00`，CI [Run 51545955447](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51545955447) 整体结果 **`failure`**——Windows (`windows-2022`) `success`、Linux (`ubuntu-24.04`) `success`、依赖审计 `success`，macOS ARM64 (`macos-15`) 因 runner 容量不足 `cancelled`。负责人仅对 #26 给予**单次豁免**，原生 macOS ARM64 验证仍缺，须在后续补齐。

对应 Job 为 [Windows](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51545955447/job/159306101247)、[Linux](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51545955447/job/159306101556)、[audit](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51545955447/job/159306100703) 和 [macOS](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51545955447/job/159306101100)。

### 4. 当前门禁与后续入口（2026-12-26）

- **阶段状态**：Phase 1D / 1E 整体仍为 **PARTIAL**；E1 实际受管恢复按[决策 A](phase-1e-recovery-decision.md) 保持关闭；**Phase 2–5 未批准**（无实现授权）。
- **后续文档入口**：[产品路线修订稿](product-roadmap.md)（第一优先：同一真实项目双 Desktop 独立只读实际使用）· [有限只读真实试用方案](limited-readonly-trial.md) · [记忆与协作机制调研](memory-collaboration-research.md) · [下一阶段开发任务](next-developer-tasks.md)。
