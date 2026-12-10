# Phase 1E · 风险登记

早期开发基线：`962bcb2382c7af498bb11ab8426be2aaf4978f0e`，PLAN v0.3；E4 固定审查目标为 `7ece556adaf0e97de147146c868616f9b6c43e77`（意见见[独立终审](phase-1e-final-review.md)）。限定合成加固（`308d789`）、普通 Agent 凭据签发对账（`0927352`）及 `serde` 维护/文档同步（`d968b36`，[CI 48468073718](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48468073718) 4/4 PASS）已合并至 `main`。2026-12-09 在 `0927352` 上完成无模型 MCP 受控真实试用（[报告](phase-1e-controlled-real-trial.md)）；2026-12-10 在 `d968b36` 上经两轮合成预检后完成首次 Windows Antigravity App（`2.39.0.0`）单项目受控原生真实记忆试用（**CONDITIONAL SCOPE PASS**，见[原生真实试用报告](phase-1e-native-real-trial.md)）。本登记保留全部原有 **PARTIAL** 项及剩余风险；**Codex 原生真实数据联调、Linux/macOS 真实试用、既有历史快照恢复、线上恢复、长期无人值守运行、正式真实自举与 Phase 2 仍为 NO-GO**。

| 风险／历史来源 | 实际影响与已有证据 | Phase 1E 处理及验收标准 | 平台范围／状态 |
| --- | --- | --- | --- |
| E1 · [1C.1 终审 High](phase-1c1-review.md)、[1C.3 终审 §2.7](phase-1c3-final-review.md) | 旧同版本合法快照可能带回撤销凭据、陈旧授权、Purge 内容、写代次、回执及时间状态。旧预检只能证明结构兼容。 | 禁止 daemon 目标库原始页覆盖。按 [ADR-008 提案](adr/008-offline-recovery.md)验证同安装独立见证、受限离线封存、撤旧授权与代次、非平凡正向恢复、边缘拒绝和不明结果只读对账。无独立可信状态不能宣称识别整体回退。 | PARTIAL：通用原始覆盖和实际受管启动拒绝；隔离 Linux ext4 候选与两个中断窗口有合成证据。无实际受管恢复。真实数据、旧快照、线上恢复门禁 |
| E2.1 · [1B.1 终审 M1b](phase-1b-hardening-review.md)、[1C.1 工作区检查](phase-1c1-review.md) | 私有叶、NOFOLLOW 和别名回归不能证明祖先、权限检查、同对象打开/替换全部绑定；目录移动可能仍显示旧登记。 | 保护受信目录锚点，在 PAL 验证实际对象和完整祖先链；分别核对数据/运行/备份和恢复边界、Windows reparse、Unix symlink、工作区别名。支持范围外安全拒绝。 | PARTIAL：Windows 同句柄 ACL 定向实测、Linux 工作区目录搬移验证。目录项替换、完整祖先链、非默认挂载和 WSL 不沿用局部证据。真实路径门禁 |
| E2.2 · [1C.1 凭据审查](phase-1c1-review.md)、[1C.3 终审 §3](phase-1c3-final-review.md) | 已有验证值、撤销与保护文件的合成覆盖；`0927352` 合入 SQLite v12 普通 Agent 凭据签发对账与显式清理（[对账说明](windows-credential-reconciliation.md)）；2026-12-09 首次 Windows 受控真实试用演练了 `os-keyring` 签发、读回、异常残留精确核销与正常停机核销（`CredReadW=1168`）。 | Windows Credential Manager、macOS Keychain、Linux Secret Service、保护文件分别验证签发、读取、轮换、撤销和部分失效；普通 Agent 不回退 admin。 | PARTIAL：Windows 已有合成隔离专项（`17d1096`）、签发对账（`0927352`）及单项目受控真实试用实测；真实 Windows 提供者故障注入、macOS Keychain、Linux Secret Service 实际后端仍 NOT RUN |
| E3.1 · [1C.2 §7](phase-1c2-review.md)、[1C.3 §3](phase-1c3-final-review.md) | SQLite/请求事务故障和合成重启已有证据；切换、COMMIT 结果不明、恢复见证更新中断、真实断电仍不同。 | 验证正文、修订、索引、审计和回执一致性；恢复各边界只读核对，不猜回滚、不自动重放；区分进程退出、合成 I/O 和实际断电。 | PARTIAL：Purge 事务与普通读者阻塞 WAL 后的实际合成进程退出回归已在固定原生矩阵通过；实际断电、设备故障与真实厂商回执 NOT RUN |
| E3.2 · [1C.3 §2.2](phase-1c3-final-review.md) | 项目条件在排序与分页前，但全局 BM25 统计可能影响项目内排序，查询耗时受数据库整体状态影响。 | 定义排名和时序保证；用隔离合成语料核实候选、排序、资源、分页和短词。逻辑隔离不等于统计或时序隔离。 | Tier 1 PARTIAL；合成开发可继续，真实支持范围待定 |
| E3.3 · [1C.3 §3](phase-1c3-final-review.md)、[1D 终审](phase-1d-final-review.md) | 来源与人工审核分离，核心不自动执行正文或跟随证据；模型行为不是强制安全边界。 | 核查返回的 provenance，用无害合成文本验证不触发外部动作；不承诺消除模型提示注入。 | 限定增量 PASS：合成本机 HTTP 惰性证据引用回归；真实客户端注入/其他引用类型不外推，继续受控真实试用门禁 |
| E3.4 · [1C.2 Low](phase-1c2-review.md)、[1C.3 §2.5–6](phase-1c3-final-review.md) | 单次/查询/队列有界不等于库内增长有界。已有大型合成清除、WAL BUSY 后续回归；不能证明外部备份或物理介质清除。 | 度量项目和主体的正文、修订、索引、审计、回执预算；明确拒绝或人工维护，不静默裁历史；持续区分逻辑清除和介质擦除。 | PARTIAL：项目 8192 条保留修订的准入门限通过固定 CI，不是磁盘/主体配额；设备与物理介质治理仍未验证 |
| E4 · [1D 最终复核](phase-1d-final-review.md) | Windows 双官方 CLI/双 Desktop 合成主流程验收；2026-12-09 `0927352` 完成无模型 MCP 受控真实试用；2026-12-10 `d968b36` 经两轮合成预检后完成首次 Windows Antigravity App（`2.39.0.0`）单项目受控原生真实记忆试用（约 7 分钟 PASS，外部终端托管 Daemon、`Request Review` 逐次审批、独立新桥盲读与中文 FTS 命中、3/3 `CredReadW=1168`、0 残留进程）。 | Linux/macOS 官方 CLI 与 Desktop、Codex 原生真实记忆联调、App Stop、同会话重连、真实派发后取消/丢回执、完整逐调用轨迹、未测包装分别登记；单项目受控真实试用不等同于正式自举或长期无人值守。 | PARTIAL：Windows Antigravity App `2.39.0.0` 单项目受控原生真实记忆试用 PASS（[原生真实试用报告](phase-1e-native-real-trial.md)）；Codex 原生真实接入、1D 延期组合、长期无人值守与正式自举仍 NOT RUN / NO-GO |
| `HOST-WIN-JOB-OBJECT-01` · [无模型受控真实试用](phase-1e-controlled-real-trial.md#4-已发现的宿主环境约束host-win-job-object-01) | Windows 上 Antigravity `run_command` 绑定的 Windows Job Object 在命令退出时终止派生子进程树（含分离启动的 Daemon 与 Watchdog），导致 2026-12-09 Attempt 1 中断（0 业务写入，残留凭据已核销）。2026-12-10 三轮外部独立 PowerShell 终端实测证实独立终端可稳定托管 Daemon。 | 不绕过宿主 Job Object 隔离；短时代理流程须单会话完成，原生客户端受控试用由外部独立终端托管；后续正式自举与长期常驻需独立审定服务托管与生命周期治理方案。 | 宿主环境约束（Windows / Antigravity `run_command`）：已登记，外部终端受控路径已实测；长期常驻方案待设计 |
| `HOST-AGY-APP-239-MCP-01` · [原生真实试用](phase-1e-native-real-trial.md#5-antigravity-app-23900-实测客户端行为记录host-agy-app-239-mcp-01) | Windows Antigravity App `2.39.0.0` 中：`.gitignore` 忽略 `.agents/` 会阻碍插件发现；新工作区插件异步初始化；同窗口同名插件/服务键会复用 `language_server.exe` 旧 stdio 桥进程（导致 Round 1 Reader 失败）；移除工作区后不会自动终止已拉起的空闲 stdio 桥子进程。 | 工作区不忽略 `.agents/`，打开后等待约 3–5 秒初始化；多身份使用不同严格 kebab-case 插件名与 MCP server 键（已于 Round 2 与原生真实试用验证）；受控清场核验并释放空闲桥进程。 | 客户端行为边界（Windows / Antigravity App `2.39.0.0`）：受控规避路径已实测 PASS；正式用户打包与运维手册待补齐 |

早期批次云端证据（不同于最终固定 CI）：Linux x86_64 / Rust 1.96.0，`cargo test --offline --locked -p mnemosyne-storage` 共 **45 PASS**，含 x2 daemon 快照拒绝、迁移后重启检查及合成验证库正向恢复。此处没有三平台结果、旧快照实际恢复或真实数据结果。

### E1 后续证据：候选与见证，不是启用恢复

- **v11 是实际 schema 迁移**。使用隔离 SQLite 库验证 v10→v11 失败回滚、重试成功；候选准备仍为测试专用，不启用 daemon/CLI/网络恢复。准备收据与实际激活结果严格区分。
- 候选只接受精确已见证映像下的预期时间下界和代次，按版本检查完整 schema；候选与确切封存字节及见证的衔接已有隔离 ext4 夹具证据；真实运行时与受审时间政策尚未接通。候选 SQL 使用 256 MiB、15 秒、50,000 个安全记账行的保守限制；外层文件读取/摘要同样需要有界。由当前 active 修订在隔离事务中重建 FTS，而非只检查索引成员关系。旧授权、凭据与请求代次不继承。
- 无正文结果通过项目、主体、操作与键 HMAC、历史代次来定位；只保留尚可能有效且仍是 active 的已提交目标，在当前仍 active 时才返回。Purge 随目标修订删除状态行。未来读状态入口必须重验当前身份/项目授权和可信时间；没有状态统一按未知或不可用处理，不自动重复提交。
- Linux 见证原语测试了严格路径打开、受保护的固定对象、先同步内容再重命名并同步父目录。合成目录同步故障以“不确定”结束；不能据此证明物理断电、Windows/macOS 能力或 SQLite 及整个运行目录的 M1b。两次切换中断后保守处理已有测试夹具证明，也已在实际普通启动增加拒绝门禁；仍缺受管启动接入、运行时 VFS 对象绑定与真实激活证明。
- 云端 Linux / Rust 1.96.0：Storage 47/47；之后补测同一候选用例中的正常删除/Purge 级联清理，PASS。Linux 单项见证试验 PASS。受影响两包 Clippy PASS（添加最后一项测试断言前）；三平台以当前代码 CI 为准。

### E2.1 目录搬移 · 有限加固

在 Linux x86_64 / Rust 1.96.0 通过 `cargo test --offline --locked -p mnemosyne-daemon --test workspace_relocation`。同一目录对象实际搬移到新路径后，管理员查询与重复登记都请求先解绑旧工作区再显式绑定当前路径，不会返回陈旧路径、自动改库或改变项目归属。搬移期间其他项目不能登记同一对象；显式本项目解绑、再绑定通过。该测试不证明全祖先链 TOCTOU；Windows 目录联接/WSL 的实机专项仍待复核，三平台着重核对本次原生回归。

### E3 独立增量：引用惰性与排名风险

Linux x86_64 / Rust 1.96.0，`cargo test --offline --locked -p mnemosyne-daemon --test daemon_security_and_lifecycle opaque_synthetic_evidence_does_not_contact_its_listener` **PASS（1/1）**。真实合成 HTTP MCP 写、读、人工审核及检索保留来源/审核状态区分，返回选定数量的结果；在整个受测 daemon 生命周期中没有连接测试自己新建的纯本机回环监听器。此项只证明受测 URL 在这些实际请求中未被 daemon 自动解引用；不推及任意正文、文件/命令执行、第三方模型或所有注入场景。

现行共享 FTS5 按项目和 active 范围过滤，但没有隔离 BM25 的全库统计，耗时也不独立。若必须保持 [ADR-003](adr/003-storage.md) 的 SQLite BM25 边界，最清楚的方案是同库每项目独立 FTS 索引以保留业务事务原子性；还需限定项目和 schema 数量、无副作用的索引迁移和重建预算、可确定的项目索引命名及恢复 preflight 对动态 schema 的精确核验。将通用 vocab 或当前项目过滤直接视作精确项目 BM25 是不成立的。改用确定性项目内排序会改变已接受 ADR，需要单独决定。本批不改变排名或声称零时序泄露。

当前请求、查询和单条字段有边界，但不是项目/主体的持续磁盘预算。未设置覆盖正文、历史、审计、回执、索引的持久总额；任何未来限额需要定义超额时明确拒绝或由管理员执行维护，不能隐式删历史。资源总额治理继续 PARTIAL。

同一 Linux 基线的 `cargo test --offline --locked -p mnemosyne-storage utf8_request_budget_rejects_without_consuming_key_or_writing_history` **PASS（1/1）**：按 UTF-8 字节拒绝超额正文、查询和页大小，拒绝的写调用不占用幂等键、不增加正文/修订/审计/回执；用原键和刚好 4096 字节合成正文可合法提交及对账。这证明的是单请求契约，不是持续磁盘配额或性能上界。


### E3.4 · 项目修订容量（有限保护）

普通新建、修改、手动 checkpoint 与重新激活，在既有写事务内检查该项目是否已保留 **8192 条修订**。按 SQLite 项目索引探查第 8192 条，而非统计全库；归档和软删除历史也计入。已有的 4102 条修订 Purge 回归低于此上限。8192 条按每条正文 4096 字节约为 32 MiB 正文量级，只用于解释初始保守阈值，**不是字节或磁盘上限**。

同事务内先验授权、代次、有效的原请求回执及适用的 CAS，再判定容量。达到上限后拒绝本次普通写入；本次未提交业务记录且不占用幂等键，安全时钟下界仍可能按原有逻辑推进。这不代表更早的丢回执请求未提交；仍适用的已成功回执可以回读。管理员凭据撤销及经确认的 Purge 不受该门限阻挡，归档、软删除也可继续，因此允许受控超额以保留隐私操作。只在管理员明确请求并符合原有 Purge 条件时删除，不自动删历史或建议自动重试；归档/软删除并不会腾出修订容量。

这是项目级写入准入，不是主体公平配额或全库空间治理。审计、回执、索引、项目总数、WAL 峰值、真实磁盘满时的保留空间仍独立待验证。触顶前应人工规划容量；超额项目仍可读、核对回执及执行原有维护，不能把容量拒绝误作丢回执或队列暂满。共享 BM25 排名及真实数据/恢复门禁不变。

云端 Linux x86_64 / Rust 1.96.0：`retained_project_revision_capacity_preserves_replay_privacy_actions_and_other_projects`、`synthetic_purge_streams_a_large_target_history_and_reserves_each_writers_keys` 及 Daemon 的映射单元测试 `project_revision_capacity_is_not_queue_backpressure_or_transport_rejection` 均通过。第一个测试用合成历史验证达到真实 8192 行、同键回读、拒绝不耗键/CAS、跨项目写、超限归档和软删除、受控 Purge 与只读察看结果、失效凭据拒绝及腾出容量后明确提交。上述是开发时的 Linux 定向证据。后续固定提交 `7ece556` 在三平台原生 CI 的工作区测试、独立 Storage 检查和协议 smoke 均通过；并不代表新增的真实厂商客户端、该限额的独立端到端触顶或新的网络互操作实测。


### 当前固定证据与剩余门禁

- 固定 `7ece556` 的 Windows x86_64、Linux x86_64、macOS ARM64 与依赖审计见[阶段记录](phase-1e.md#固定提交与-ci-证据)。旧失败、修补和重跑分别绑定实际提交，不以当前绿灯抹去旧失败。
- Windows 同句柄 ACL 是 TUF 在 `18971f9` 加精确 E2 单补丁的 5/5；另一轮历史 `17d1096` 的 `OsKeyringOnly` 与显式 Arch WSL2 Interop 是两项不同实机证据。不得将历史原生后端、覆盖范围或清理标志归给当前 SHA，也不得以 PATH/ACL PASS 关闭 M1b。
- 异常终止只证明合成 Storage 进程退出后墓碑、清除、防重放、对照记录与显式 WAL 维护语义，不等于物理断电、设备故障、厂商实际丢回执或恢复。共享 BM25 统计、计时侧差异、项目/主体全盘资源配额仍开放；不同信任域暂不共库。拟支持时另行审查项目专属索引或修改排序及 ADR。
- 实际受管恢复保持拒绝（A）。限定合成加固（`308d789`）、普通 Agent 凭据签发对账（`0927352`）及 `serde` 维护/文档同步（`d968b36`，[CI 48468073718](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48468073718) 4/4 PASS）已合并 `main`；Windows 无模型 MCP 受控真实试用（[报告](phase-1e-controlled-real-trial.md)）与 Windows Antigravity App（`2.39.0.0`）单项目受控原生真实记忆试用（[报告](phase-1e-native-real-trial.md)）分别在限定范围 PASS。上述结果**不关闭**既有 E1/E2/E3/1D 的 PARTIAL 项与剩余风险；Codex 原生真实接入、Linux/macOS 真实试用、旧快照恢复、线上恢复、长期无人值守运行、正式自举与 Phase 2 继续 NO-GO。
