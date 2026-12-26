# Phase 1E · 风险登记

历史 E4 固定审查对象为 `7ece556`（见[独立终审](phase-1e-final-review.md)）。Windows 已完成[无模型受控真实试用](phase-1e-controlled-real-trial.md)、[Antigravity App 单端原生真实试用](phase-1e-native-real-trial.md)、[Codex App 原生合成预检](phase-1e-codex-native-precheck.md)、[Codex → Antigravity 单向原生真实交接](phase-1e-cross-vendor-handoff.md)（反向未执行）、[合成持久化跨启动及 26.46h 隔夜只读验证](phase-1e-persistence-verification.md)（正常停机、限定范围 PASS）、`91acc0d` 上[首次有限真实自举](phase-1e-limited-bootstrap.md)（写入阶段保留 `PASS WITH PROCEDURAL DEVIATION`，记录 Turbo 审批偏离），以及 `d9c92b5` 上同一保留真实库的[跨停机只读恢复](phase-1e-real-db-readonly-recovery.md)（全程 `Request Review` 逐次审批、业务记录零变更，限定范围 PASS，不覆盖首次写入偏离）。阶段整体维持 PARTIAL，各风险按下表登记。

| 风险／历史来源 | 实际影响与已有证据 | Phase 1E 处理及验收标准 | 平台范围／状态 |
| --- | --- | --- | --- |
| E1 · [1C.1 终审 High](phase-1c1-review.md)、[1C.3 终审 §2.7](phase-1c3-final-review.md) | 旧同版本合法快照可能带回撤销凭据、陈旧授权、Purge 内容、写代次、回执及时间状态。旧预检只能证明结构兼容。 | 禁止 daemon 目标库原始页覆盖。按 [ADR-008 提案](adr/008-offline-recovery.md)验证同安装独立见证、受限离线封存、撤旧授权与代次、非平凡正向恢复、边缘拒绝和不明结果只读对账。无独立可信状态不能宣称识别整体回退。 | PARTIAL：通用原始覆盖和实际受管启动拒绝；隔离 Linux ext4 候选与两个中断窗口有合成证据。无实际受管恢复。真实数据、旧快照、线上恢复门禁 |
| E2.1 · [1B.1 终审 M1b](phase-1b-hardening-review.md)、[1C.1 工作区检查](phase-1c1-review.md) | 私有叶、NOFOLLOW 和别名回归不能证明祖先、权限检查、同对象打开/替换全部绑定；目录移动可能仍显示旧登记。 | 保护受信目录锚点，在 PAL 验证实际对象和完整祖先链；分别核对数据/运行/备份和恢复边界、Windows reparse、Unix symlink、工作区别名。支持范围外安全拒绝。 | PARTIAL：Windows 同句柄 ACL 定向实测、Linux 工作区目录搬移验证。目录项替换、完整祖先链、非默认挂载和 WSL 不沿用局部证据。真实路径门禁 |
| E2.2 · [1C.1 凭据审查](phase-1c1-review.md)、[1C.3 终审 §3](phase-1c3-final-review.md) | 已有验证值、撤销与保护文件的合成覆盖；`0927352` 合入 SQLite v12 普通 Agent 凭据签发对账与显式清理（[对账说明](windows-credential-reconciliation.md)）；Windows 受控真实试用与[三阶段合成持久化验证](phase-1e-persistence-verification.md)（跨 26.46h 隔夜重启）均实证 `os-keyring` 短期签发、旧凭据持续撤销拒绝、停机后全量槽位 `CredReadW=1168` 与枚举为 0。 | Windows Credential Manager、macOS Keychain、Linux Secret Service、保护文件分别验证签发、读取、轮换、撤销和部分失效；普通 Agent 不回退 admin。 | PARTIAL：Windows 已有合成隔离专项（`17d1096`）、签发对账（`0927352`）、单项目受控真实试用及跨日持久化生命周期实测；真实 Windows 提供者故障注入、macOS Keychain、Linux Secret Service 实际后端仍 NOT RUN |
| E3.1 · [1C.2 §7](phase-1c2-review.md)、[1C.3 §3](phase-1c3-final-review.md) | SQLite/请求事务故障和合成重启已有证据；[Windows 合成持久化验证](phase-1e-persistence-verification.md)补充了正常停机后 `37.02s` 短时重启与 `26.46h` 隔夜跨日重启的业务记录零篡改与盲读一致证据；切换、COMMIT 结果不明、恢复见证更新中断、真实断电仍不同。 | 验证正文、修订、索引、审计和回执一致性；恢复各边界只读核对，不猜回滚、不自动重放；区分正常停机持久化、进程退出、合成 I/O 和实际断电。 | PARTIAL：正常停机跨日持久化（合成只读）与 Purge/WAL 阻塞后合成进程退出回归已通过；实际断电、崩溃恢复、设备故障与真实厂商丢回执仍 NOT RUN |
| E3.2 · [1C.3 §2.2](phase-1c3-final-review.md) | 项目条件在排序与分页前，但全局 BM25 统计可能影响项目内排序，查询耗时受数据库整体状态影响。 | 定义排名和时序保证；用隔离合成语料核实候选、排序、资源、分页和短词。逻辑隔离不等于统计或时序隔离。 | Tier 1 PARTIAL；合成开发可继续，真实支持范围待定 |
| E3.3 · [1C.3 §3](phase-1c3-final-review.md)、[1D 终审](phase-1d-final-review.md) | 来源与人工审核分离，核心不自动执行正文或跟随证据；模型行为不是强制安全边界。 | 核查返回的 provenance，用无害合成文本验证不触发外部动作；不承诺消除模型提示注入。 | 限定增量 PASS：合成本机 HTTP 惰性证据引用回归；真实客户端注入/其他引用类型不外推，继续受控真实试用门禁 |
| E3.4 · [1C.2 Low](phase-1c2-review.md)、[1C.3 §2.5–6](phase-1c3-final-review.md) | 单次/查询/队列有界不等于库内增长有界。已有大型合成清除、WAL BUSY 后续回归；不能证明外部备份或物理介质清除。 | 度量项目和主体的正文、修订、索引、审计、回执预算；明确拒绝或人工维护，不静默裁历史；持续区分逻辑清除和介质擦除。 | PARTIAL：项目 8192 条保留修订的准入门限通过固定 CI，不是磁盘/主体配额；设备与物理介质治理仍未验证 |
| E4 · [1D 最终复核](phase-1d-final-review.md) | 1D 验证 Windows 双向合成交接。1E 的 Antigravity App 单端试用与 Codex App 合成预检，进一步支撑 `1f023c1` 上 Windows Codex 写入 → Antigravity 只读恢复的原生真实交接。 | 逐方向、客户端形态和平台留存证据。受控试用限新项目、短时有人监督、按次审批。 | PARTIAL。单向真实交接限定范围 PASS。反向原生真实交接、Linux/macOS 官方客户端真实试用、App Stop、同会话重连、厂商真实丢回执及派发后取消仍 NOT RUN。见[交接报告](phase-1e-cross-vendor-handoff.md)。 |
| Codex 工作区信任与配置归因 · [合成预检](phase-1e-codex-native-precheck.md) | 信任新工作区会在用户级配置登记精确路径。真实交接复用已信任工作区，用户级配置摘要仍有变化，全局 MCP 名称集合一致。缺少匹配前镜像或可用的文件写入审计，变化字段、来源未确认。 | 优先复用已信任的独立工作区，配置限于项目。记录已授权信任操作、配置摘要及清理结果。未知变化只读核对，保留用户配置。 | 工作区信任登记已验证。真实交接期间的配置差异归因未确认。 |
| `HOST-WIN-JOB-OBJECT-01` · [无模型受控真实试用](phase-1e-controlled-real-trial.md#4-已发现的宿主环境约束host-win-job-object-01) | Windows 上 Antigravity `run_command` 绑定的 Windows Job Object 在命令退出时终止派生子进程树（含分离启动的 Daemon 与 Watchdog），导致 2026-12-09 Attempt 1 中断（0 业务写入，残留凭据已核销）。多次外部独立 PowerShell 实测证实可稳定托管 Daemon，但 2026-12-11 [首次有限真实自举](phase-1e-limited-bootstrap.md)实测反映每次手动启停外部终端的日常操作摩擦高。 | 不绕过宿主 Job Object 隔离；短时代理流程须单会话完成，当前受控运行继续由外部独立终端托管；安全的服务按需启动与托管机制已登记为后续需求候选（尚待审定架构决策，未批准实施）。 | 宿主环境约束（Windows / Antigravity `run_command`）：已登记，外部终端受控路径已多次实测；受审按需/托管方案待设计 |
| `HOST-AGY-APP-239-MCP-01` · [原生真实试用](phase-1e-native-real-trial.md#5-antigravity-app-23900-实测客户端行为记录host-agy-app-239-mcp-01) | Windows Antigravity App `2.39.0.0` 中：`.gitignore` 忽略 `.agents/` 会阻碍插件发现；新工作区插件异步初始化（2026-12-11 真实库只读恢复首次会话再次遇到冷启动竞态）；同窗口同名插件/服务键会复用 `language_server.exe` 旧 stdio 桥进程（导致 Round 1 Reader 失败）；移除工作区后不会自动终止已拉起的空闲 stdio 桥子进程（2026-12-11 Stage 3 隔夜补验、首次有限真实自举及真实库跨停机只读恢复均再次观察到并精确释放）。 | 工作区不忽略 `.agents/`，打开后等待约 3–5 秒初始化；多身份使用不同严格 kebab-case 插件名与 MCP server 键；受控清场核验并释放空闲桥进程。正式项目工作区低摩擦接入及 stdio 桥生命周期已登记为后续需求候选（未批准实施）。 | 客户端行为边界（Windows / Antigravity App `2.39.0.0`）：受控规避路径多次实测 PASS；正式用户打包、低摩擦接入与桥生命周期治理待审定 |
| 客户端审批模式漂移（Turbo vs `Request Review`） · [首次有限真实自举](phase-1e-limited-bootstrap.md) | 2026-12-11 首次有限真实自举中，操作者因多窗口切窗与配置繁琐忘记关闭 Turbo，写入会话在 Turbo 自动放行下完成（结论 `PASS WITH PROCEDURAL DEVIATION`）。单点依赖操作者每次手工切换客户端 UI 审批模式在实际使用中易发生漂移。后续[真实库跨停机只读恢复](phase-1e-real-db-readonly-recovery.md)已全程按 `Request Review` 逐次审批执行，但不覆盖首次写入偏离。 | 如实记账流程偏离，不将 Turbo 运行视为满足逐次人工审批；首次自举时将“服务端写入授权与硬性预算护栏”（如按凭据/会话绑定写次数与载荷上限）登记为后续需求候选。现按显式启用、审批与服务端准入分别核验。 | 运维与人因风险（已实证观察）：当前受控运行须加强写前核对与服务端回读对账；[PR #11 已合入写入许可证](phase-1e.md#写入许可证与测试就绪判定)，合成范围，未启用项目不会自动获得保护，不能代替客户端审批 |
| 纯 MCP 协议面缺少 `project_id` 发现机制（`REQ-CAND-04`） · [真实库跨停机只读恢复](phase-1e-real-db-readonly-recovery.md#33-第四项实际使用痛点登记req-cand-04--phase-1d1e-后续集成设计候选) | 2026-12-11 真实库跨停机只读恢复中，零上下文新会话在连通独立只读 stdio 桥后，`daemon_health` 仅返回 `instance_id` 与协议版本且 MCP Resources 为空；所有业务只读工具均强制要求显式 `project_id` UUID（未授权 UUID 被正确返回 `HTTP 403`），导致新会话无法仅凭纯 MCP 自行发现已授权项目，必须由操作者额外手动提供 UUID。 | 已登记为继 `REQ-CAND-01..03` 之后的第四项实际使用痛点，作为 **Phase 1D/1E 后续集成设计候选**，待后续评估在零信任与最小暴露原则下（ADR-004/006）的可选设计边界；原登记时未确定方案。 | 客户端集成与易用性痛点（已实证观察）：原试用由操作者提供 UUID。[A 批](adr/010-project-discovery.md)允许枚举本主体可读项目，项目名可能敏感，不能据此推定当前工作区。[D 批](phase-1de-d-windows-local-acceptance.md)两家 Windows App 在单授权合成项目上完成发现与盲读，未外推到真实项目或多项目选择 |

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
- 实际受管恢复保持拒绝（A）。Windows 已验的受控真实使用、正常停机合成持久化、首次有限真实自举（保留写入阶段 `PASS WITH PROCEDURAL DEVIATION` 与 `REQ-CAND-01..03`）及真实自举库跨停机只读恢复（限定范围 `PASS` 与第四项痛点 `REQ-CAND-04`）见[阶段记录](phase-1e.md)、[持久化验证报告](phase-1e-persistence-verification.md)、[首次有限真实自举报告](phase-1e-limited-bootstrap.md)及[真实库跨停机只读恢复报告](phase-1e-real-db-readonly-recovery.md)。异常断电恢复、Linux/macOS 真实试用、反向原生真实交接、旧快照实际恢复、线上恢复、开放真实写入、正式自举、长期无人值守及 Phase 2 仍维持原有门禁。

### B 批验收补记

[Windows 验收](phase-1de-b-windows-local-acceptance.md)观察到两家桌面 App 空闲 stdio 桥滞留，交 C 批评估，未启用生命周期变更。一次性 Codex 信任条目待操作者清理。Antigravity 生成插件官方 App 全链路、登录后的 ACP 和非 Windows 官方客户端均 NOT RUN；自动安装关闭。

### C 批验收补记

[Windows 定向档案](phase-1de-c-windows-local-acceptance.md)：桥退出不等于撤权，也不保证同会话恢复。Codex CLI 手动重载，Desktop 同工作区新开会话；Antigravity 硬截止后原会话按需启动，空闲组启动触发未确认。三个开关仍默认关闭。真实休眠、OS 钥匙串异常及 Linux/macOS 官方客户端 NOT RUN。临时 Codex 项目信任及对应侧栏工作区待操作者清理。

### B.1 验收补记

[Windows 限定合成证据](phase-1de-b1-windows-local-acceptance.md)补齐显式安装到 Antigravity App 发现、回读、逐次审批及权限隔离。冷启动窗口和带命名空间调用方式为客户端观察，非已证实生产缺陷。保留独占槽、非整体原子发布、App 可能留旧桥及必须先撤权撤凭的限制。非 Windows 官方客户端、agy CLI/ACP 会话仍未验收。B.1 当时缺少的 Windows 写方插件证据已由 D3 补齐。

### D 批交接与管理成本

[Windows 双 App 合成交接](phase-1de-d-windows-local-acceptance.md)限定 GO，整体 PARTIAL。四次落盘各用约 1.2–1.3 秒（含主体准备），D1 准备至 D4 配置移除共 19 分 30.593 秒，包含人工等待、核账和清理。以下仅供后续 Daemon 便捷管理设计评估。

| 观察 | 后续设计输入 |
|---|---|
| D1 操作卡漏列获取写入代次，写前安全停下，核对零消费后补充 `project_context`。D4 在原生工具审批之外另问 4 次。 | 写前明确发现、读取代次和提交顺序。区分模型问答、原生工具审批和服务端许可，保留人工信任及逐次审批。本轮 20 次批准、1 次拒绝据负责人确认，服务端无此证明。 |
| 4 次配置交付与移除、3 次身份切换。两轮 Codex 各余 1 条旧桥，Antigravity 两轮自行退出。 | 分别呈现实例、工作区、角色、许可时限和余额。撤权、注销凭据、核实旧桥、按清单移除配置及正常停机分别核对。普通停机可能保留管理令牌文件。 |
| 四个普通 Git 主工作区隔离，临时信任项与侧栏历史清除未核验。 | 同一目录热切换仍未验收。未复现生产代码缺陷，不改变 C 批默认值，不引入自动托管。 |

其他平台官方客户端、真实库迁移、开放真实写入、异常断电、实际受管恢复仍未验收。决策 A 保持关闭，不进入 E 批或 Phase 2。

### 2026-12-26 · P0 仍在的两个门禁
历史库静态头不能证明版本账本/项目绑定，禁止用普通启动探测。Windows 原生普通身份双桥通过不等于受管原生双安装；精确槽的删除也不是 CAS，归属不确定时保留未决。v2 最后一端退出、旧库首接与真实自然跨日仍未放行；详见 [P0 准入报告](p0-readonly-preparation.md)。
