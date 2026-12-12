# Phase 1E · 写入许可证计费与验收矩阵

> 后续状态见[合并记录](phase-1e.md#写入许可证与测试就绪判定)。PR #11 已合入 v13 合成实现，PR #12 修正测试就绪判定。以下保留原阶段记录，未逐项证明的验收标准不据 CI 整体结果改判。

配套[第一批安全合同](phase-1e-write-guard-contract.md)与[候选 ADR-009](adr/009-project-write-permits.md)。本页定义未来实现的合成验收。本轮增量仅修设计，下面的实现验收均为 **NOT RUN**。

## 1. 逻辑计费格式 v1

计费对象是将提交的一份完整逻辑修订，以及该操作新增的引用或指定目标。按以下定长或带长度前缀的序列取编码后的字节数。可实现为流式计数，不需要保存编码串。无平台字节序、行尾或 Unicode 归一化差异。文本保留现有校验后的内容，长度按 UTF‑8。基线仅重排 tags 和 checkpoint references，保持正文、Markdown、内部空白和 Unicode 形态。

| 顺序 | v1 字段 |
| --- | --- |
| 1 | 三字节 ASCII `MNW`，u8 版本 `1`，u8 操作，u8 记忆 kind。 |
| 2 | title、body，各按 u32 大端字节数与 UTF‑8 字节。 |
| 3 | tags，u16 大端元素数，逐个写 u32 大端字节数与 UTF‑8 字节，使用现有升序排序并拒绝重复项。 |
| 4 | evidence_ref、reason，各按 u8 是否存在（0/1），存在时追加 u32 大端字节数及 UTF‑8 字节。 |
| 5 | checkpoint references，u16 大端元素数，按现有 `(UUID, revision)` 升序逐项写 RFC UUID 16 字节（标准字段字节顺序）及正整数修订 u64 大端。其他操作写元素数 0。 |
| 6 | u8 目标是否存在（0/1）。仅 update / archive / soft delete / reactivate 写 1，随后写目标 UUID 16 字节和 `expected_revision` u64 大端。 |

操作字节按顺序固定为 1 `memory_write`、2 `session_checkpoint`、3 `memory_update`、4 `memory_archive`、5 `memory_delete`、6 `memory_reactivate`。kind 固定为 1 `working`、2 `project`、3 `decision`、4 `experience`、5 `preference`，其余值拒绝。状态流转的源状态由前置条件确定，目标状态由操作确定。服务生成的新 ID、项目/主体/会话标识、幂等键、请求时间、JSON-RPC 外壳、原回执、FTS、审计和 WAL 开销均不进入此编码。顺序和缺省不可随 Serde 变动。改变编码须增加版本并保持历史计费数字；未知版本失败关闭。

- `memory_write` 对实际保存的首修订收费。更新按 patch 合成后的**完整**修订（含保留字段）收费，包含理由；归档、软删除、重新激活也复制全文修订，因此按完整修订和理由收费。
- checkpoint kind 为 `working`，使用将落库的确切 4 KiB 内正文。由现有 `checkpoint::content` 生成并复用同一份正文；v1 正文为 compact JSON，键按 `blockers, completed, git_sha, remaining`，数组保持输入顺序，缺 Git SHA 序列化为 `null`，字符串沿用基线 JSON 转义，不将 JSON 体重新按传输形式计费。实现用固定键序和跨平台 golden 锁定当前结果，也覆盖依赖 feature 统一后的构建。title/evidence_ref/reference 各计一次，引用目标正文不复制。
- 算例 A：`memory_write`、kind `project`、title `蓝卡`、body `a😀`、tags `["音","x"]`，evidence 缺失。成本 44 B，换 JSON 属性顺序、等价转义和 tags 顺序保持 44 B。
- 算例 B：checkpoint title `C`、completed `["好"]`、空 blockers/remaining、缺 Git SHA/evidence、1 个引用。落库正文 `{"blockers":[],"completed":["好"],"git_sha":null,"remaining":[]}` 为 65 B，成本 111 B。填 Git SHA、增加引用或改变 JSON 正文都会按字段加计。
- 计费极值推导：首轮允许的 create 最大 4,793 B，checkpoint 最大 4,697 B，二者合计最多 9,490 B。8 KiB/12 KiB 仍用于首轮配置验证，需要另用更小的许可上限触发超限与边界，保留原正文 4 KiB 和各自字段上限。预算限制逻辑写入量，磁盘、WAL、索引、备份、历史标记和内容审批各有独立边界。
- 幂等性继续用基线 `Mutation::prepare` 的域分隔 SHA-256（规范化后请求语义），与此计费编码独立。这样保留旧回执兼容和现有三态 patch、可选零代次、默认 list 等语义。不得把相同成本误判成相同参数。正文超过上限的请求先失败，无论预算是否充足。

## 2. 迁移及旧程序拒绝验证

1. 构建并留存基线 `d9c92b5` 的**真实 v12 CLI/Daemon 二进制**，与实现提交的 v13 独立 target 目录。记录两版源码 SHA、构建平台和二进制哈希。用 OS 临时目录内的合成数据目录、独立 runtime 和测试凭据后端，禁止回落到默认数据目录或钥匙串。
2. v12 fixture 配齐读/写 grant、凭据、当前与历史修订、生命周期变更、checkpoint/引用、普通回执、FTS、审计、时钟下界及代次。记录逻辑快照，覆盖 v12 现行 grant 同 scope、降权与移除。v13 迁移后校验 ledger、app ID、`user_version`、FK、FTS 回读、每项原 ID/内容/hash 及无项目保护、无许可、旧非保护回执继续适用。注入 v13 DDL、回填及账本末端失败，独立打开核验仍是原 v12，随后重试成功。空库、v12 重启无重跑及候选校验套件均覆盖。
3. v13 合成库至少覆盖 v13 迁移后的空许可状态和一个已保护、有实际计费历史的项目。完整停 v13 后用旧二进制与独立 runtime 尝试启动，预期 `UNSUPPORTED`（found 13, max 12）、非零退出、无新端点/可用监听、无 boot ledger/身份或业务写。单独验证 v13 ledger 位于未 checkpoint 的合成 WAL 情形，并去掉任何“受管见证”捷径，确认旧程序读到真实 schema 然后拒绝。失败后用 v13 再打开确认保护、计数及回执依旧有效。
4. 基线 `Daemon::start` 先恢复 endpoint discovery，`StorageWorker` 先配置/打开 WAL 再调用迁移账本校验。报告旧二进制可能触碰锁、discovery、WAL/SHM 或关停 checkpoint 的实际副作用。以无服务发布和无业务/版本逻辑变更为门禁。可记录文件摘要，不能把拒绝解释成旧二进制零文件 I/O。v13 备份／维护测试仍拒绝实际 Daemon 通用恢复和未验证的受管运行。

## 3. 自动化负向与并发矩阵

每项拒绝校验业务状态、修订、FTS、checkpoint refs、审计、回执、永久标记和许可余额的适用不变量。允许现有安全时钟观察前移。竞态用 worker 挡板和故障观察点编排，无依赖固定 sleep。

| 验收 | 要跑的用例与证据 | 落点 |
| --- | --- | --- |
| 管理权限与参数 | 认证缺失/错误，读/写 Agent 伪造管理员请求，管理员 bearer 试普通写，过期管理代次、未启用项目签发、错项目/主体/credential、缺 write grant、凭据过期、无许可、越权操作全拒。已用凭据在其他项目也不能另领一证。测试重复启用、同管理 ID 同参回查与异参冲突、双签发恰一有效、关闭后同凭据重签拒绝、错许可 ID 撤销不影响现证。拒绝零/负/越界整数、溢出、重复或未知操作、无效截止及不存在的目标。 | `daemon/tests`、CLI、Storage |
| 兼容与绕过 | 未启用项目 v12 用例全绿。启用与旧写并发，两种顺序；启用后旧凭据在六条路径均拒；同主体另一凭据、另一项目、同项目另一主体、只读凭据、仅缓存 transport 身份均拒。protected 管理 Purge/证据复核只保留现行管理条件。读路径与 `project_check_write` 继续工作。 | Storage mutation tests、Daemon 两项目测试 |
| 计费与显式操作 | 总次数、单操作次数、单次字节与累计字节分别做低一、恰等、高一测试，覆盖剩余 0；真实 8/12 KiB 参数和 4 KiB 正文校验单独跑。混合 ASCII/CJK/emoji、UTF‑8 多字节边界、Unicode 组合形式、JSON 转义与换行；顺序稳定、checkpoint 有/无引用、patch 保留含大旧正文、变更后完整修订收费。第一轮配置下后四操作被拒；独立合成配置测试这些操作的正常计费与状态/CAS。 | 定长编码 golden、Storage 单元/集成 |
| 并发、回滚和结果未知 | 同许可竞争最后一个次数/累计余量恰一成功。并发同键同参只写扣一次；同键异参冲突。CAS 竞争确保一个提交、失败方不扣；跨项目或已归档的 checkpoint 引用失败回滚。扣账后、修订写后、FTS 后、审计后和 COMMIT 前注入失败，重启检查本应回滚的状态。COMMIT 后丢回执用原证重取或管理员对账；I/O 结果不明确、取消、桥断连和子进程强杀分别标注。没有确认的请求不匹配成新调用。 | Storage 事务/故障注入、Daemon/CLI、隔离子进程 |
| 现行授权及重放 | 同证有效且余额为 0 可返回原回执；digest 异参、目标状态不适用、Purge、TTL 清理、代次恢复隔离回执后同键不得重写；替换许可后同/异参都拒绝。跨证 replay、跨 credential、降权再授予、grant 删除重建、session ID 保留、相同 scope 空操作、重签及独立项目/主体/操作键隔离。验证启用前的回执与防重放标记转为保留冲突，也验证基线已清理键的已知边界。 | Storage、现有 lifecycle/clock/recovery 用例 |
| 生命周期、时钟与只读对账 | 以假时钟覆盖凭据/运行截止/TTL 三者谁先到、等时拒绝、排队期间到期、事务暂停在最终 gate 入口后越过截止、墙钟回拨/前跳、HTTP 的凭据预检或只读业务先观测异常后时钟恢复、启动后旧许可失效与旧计数不重置。状态查询无新墙钟采样，核验故障仍可只读对账和撤销。撤销/降权/签发与写分别编排两种提交顺序。status/outcome 只读，管理日志/计数不变；结果未知时先在许可仍活跃窗口查询到 `not_observed`，再撤销作为 fence 后查可信状态。拒绝断线后迟来的旧凭据请求。 | fake clock、Storage worker、Daemon/CLI |
| 传输与日志 | 同一合成夹具经 HTTP、stdio 分别验证 401/403、应用层拒绝 reason、CAS、重复回执、预算与未知结果。核对可能已派发的请求发送次数，验证业务冲突不会变成 HTTP 409 实例重协商，前置批准无法替代服务器准入。并发拒绝洪峰和可辨识标记注入，核验限流/聚合输出有界且未落正文、幂等键或秘密。 | Daemon、CLI/桥、MCP 契约 |
| 三平台及供应链 | Windows x86_64、Ubuntu x86_64、macOS ARM64 原生锁定构建和完整测试；跑既有 probe、stdio 合成 smoke、审计 `cargo deny check` 与 `cargo audit`。记录 SHA、CI Run/Job 和失败复跑归属。真实断电、设备故障不能由进程强杀替代。 | [native.yml](../.github/workflows/native.yml) |

建议先执行 Storage 迁移、身份、计费、挂钟及故障测试，然后 Daemon/CLI/stdio 路径，最后用 `cargo fmt --all -- --check`、`cargo check --workspace --locked`、`cargo check --locked -p mnemosyne-storage`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked` 和原生 CI 封板。核对 v13 Daemon 写连接在迁移前已为 WAL `synchronous=FULL`，核对独立验证库原配置，并记录计费写入开销。对故障注入或连接无法回到 autocommit 的路径验证 worker 拒绝继续接入。物理断电及设备故障依独立门禁。 [SQLite synchronous 模式](https://www.sqlite.org/pragma.html#pragma_synchronous)

### 3.1 独立 Reviewer 增量验收

| Reviewer 条件 | 增量用例与可断言结果 |
| --- | --- |
| 独立身份 | 为每个客户端轮次创建独立临时主体，列出该主体的 grant 清单并确认只有目标项目。以原启用记录证明新凭据签发时间严格晚于启用，同毫秒和旧凭据均拒。模拟凭据及许可签发结果未知，按原标识只读对账，确认有效证之前客户端没有取得选择器。使用错误主体、另一凭据以及另一项目验证均不可写。使用另一保护项目验证同一已用凭据不能再领证。试验结束分别查证许可、grant 和凭据已经核销。 |
| 提交时限 | fake clock 让 HTTP 认证、普通读取、写入前检和最后 gate 各自首个观测到异常。墙钟恢复正常仍拒绝本代次旧证，管理状态与永久键可读。无可信期限状态时暂扣对账明细，检查恢复后仍在窗口内可读。加入竞争挡板，在事务进入最后 gate 前使时钟恰好达到截止，验证未进入 COMMIT 且零扣额。在进入 `in_commit` 后挂起 COMMIT 或丢回包，使用原四元组核对，验证单次持久化、无补偿、无自动重发。注入 COMMIT 和回滚后连接仍非 autocommit 的故障，验证 worker 停止受理并通过重新打开的合成库对账。 |
| 回执一致性与保留 | 逐个核对六种 MCP 名称到 Storage、审计、配额、回执、MAC 和管理对账的规范名。特别验证 `memory_soft_delete` 只计入 `memory_delete`，未知名和别名不能建立另一作用域。同证同参重取应返回首回执且零重复扣额，同键异参、换证、输入有效但回执/明细关联矛盾分别拒绝。用故障夹具缺失标记或明细、改变原证、操作或时间，证明不会补写、再执行或伪造回执。经 Purge 后原回执/内容消失，24 小时内仅管理员获得无内容的对账字段，期满只报 `reserved`。关闭证、清除限期明细再换证，同一键仍拒。校验终态留存和有界清理顺序，既保留仍有效凭据的已用标记，又允许删除已不可逆撤销或被可信下界证明到期的标记。清理不退回预算，不影响兼容项目的原有 TTL。 |
| 启用超时与旧客户端 | 在合成夹具用挡板制造超过 5 秒客户端/HTTP 窗口的启用，分别覆盖已提交丢回复、管理锁忙、读到 `unprotected` 后早期请求才入 worker、已确认回滚和重启后读到 `protected`。核验只读对账无副作用，正向确认前不签发、不向客户端交付、启用请求没有自动重发；超 16,384 行或超过启用事务预算全回滚。新 CLI 连接 v12、能力缺失、版本过旧或中途换实例均须在管理写发出前拒绝或重新协商。旧 CLI 的既有控制命令仍可用；旧 HTTP/stdio MCP 客户端的工具 schema 无新增必填字段，调用 protected 写入仍由服务端门禁处理。断言普通命令和 CLI 全局时限维持基线。 |

## 4. 双官方客户端合成验收

实现和独立复审通过后，先按 [既有 Codex 合成预检](phase-1e-codex-native-precheck.md)、[Antigravity 实测试用](phase-1e-native-real-trial.md)和对应当期官方文档核对安装版本、官方审批和传输。仅在合成项目/库、各端独立临时主体、新短期 Agent 凭据与私有 runtime 下进行。每个主体只获授目标项目。无许可拒绝探针使用未向官方客户端交付的隔离探针身份，避免把待签发的正式试验凭据提前交给模型。官方客户端写入轮次按第 3.1 节的顺序执行。人工守着逐次审批，Antigravity 使用已验证的 `Request Review` 模式并核对 Turbo 关闭。本轮实现守住服务端授权，即使客户端没有审批也不能突破额度。服务端负向验证可由普通 HTTP/stdio 合成夹具完成，正式验收不以打开 Turbo 获得写入为条件。

每客户端用已发许可证记录审批拒绝（0 提交、0 扣额）、人工审批后成功提交两种操作、额度用尽和经批准的越权工具拒绝、核销后停止与只读对账。无许可证的服务器拒绝另用未交付客户端的合成探针验证，确认 0 提交、0 扣额。响应映射须核对客户端可见行为及服务器状态。记录 OS、官方客户端版本/形态、传输、审批人工证据、请求发出/未发出、实际错误、精确次数/字节及清场。有客户端策略限制时，标明客户端阻止、服务端拒绝或步骤未运行。Windows 双官方客户端的限定实测须有独立记录；无 Linux/macOS 官方客户端实测证据时各自保留 NOT RUN。

## 5. 独立审阅与实现切分

| 实现批次 | 变更和通过门槛 |
| --- | --- |
| A · 存储、身份及控制 | `storage/migration.rs` + v13 SQL、`identity.rs`、`clock.rs`/时钟恢复与 worker gate、管理 protocol/Daemon/CLI。先过旧库迁移、旧二进制拒绝、安全时钟和管理边界。受保护项目启用及签发须等 B 的所有写路径接线完成，A 作为未交付的中间步。 |
| B · 所有写入、计费及回执 | `storage/memory.rs` 及 checkpoint 路径、逻辑计费、永久键与限期对账、`mcp_server.rs` 错误映射；过写入矩阵、并发、取消和重启。合约测试同时锁定普通未保护项目兼容。 |
| C · 验证与证据 | 真实双版本合成回归、三平台 CI、依赖审计，最后应用 4 的官方客户端合成测试。更新用户/协议/风险文档并固定证据提交。 |

独立增量复审核对第 3.1 节的四项条件、保留期限和旧客户端行为。复审通过前停留在设计合同。真实自举库与正式恢复决策 A 继续遵循现有门禁。
