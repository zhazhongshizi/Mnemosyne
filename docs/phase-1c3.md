# Phase 1C.3 · 安全与数据一致性限定批次

**开发记录，不是独立审查或 Phase 1C.3 全阶段验收。** 仅使用合成数据、临时 SQLite 库和测试凭据。以下保留 M-1/M-2 限批历史；负责人随后独立批准剩余 1C.3 合成开发，按原审查第 6 节逐项推进。Phase 1D、真实数据和线上恢复仍未放行。

## 基线与证据

- 1C.2 最终合并基线 `8c84aef5580e410f02bce74b8ac02af21f3f2ae0`。由已审查实现 `e645d0edc9ffc832ba737f496b05238debed38c4` 加文档变更组成，没有夹带生产代码。
- [主线基线 CI 47766295741](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47766295741)：Windows x86_64 Job `146452124026`、Linux x86_64 `146452124205`、macOS ARM64 `146452124052`、cargo-deny / cargo-audit `146452123694` 四个作业 PASS；三平台 Storage 单包检查通过。这些不是本批次构建或测试证据。
- 开发分支 `codex/phase-1c3-retrieval-lifecycle` 建自上述已验收 main。Dot 云端 Debian 13/Linux x86_64，Rust/Cargo `1.96.0`、宿主 `x86_64-unknown-linux-gnu`；89 个基线 Git blob 与远端逐个核对。在隔离工作副本开发，未使用负责人电脑或现成认证客户端。
- Claude Opus 5.5 [原始 1C.2 审查](phase-1c2-review.md) 已逐字节归档（25,632 字节，SHA-256 `ed249a033a7274f788ba5b22d8b9754e14c83896021526855a96917585b4675a`）。[独立 1C.3 限批复核](phase-1c3-hardening-review.md) 逐项追踪原件第 6 节；归档和追踪不等于八项均已满足。
- 本批次被测代码提交 `d1c4ea0fce94291186e89dd7255b6c4bf032cf1a`，[分支 push CI 47768228881](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47768228881) **PASS**。本次证据补录仅改本文档，不触发新 CI；下述结果精确对应被测代码提交。未复用 1C.2 CI，且不代表通过独立审查或完整阶段验收。

## M-1：审计及防重放

v4 → v5 迁移原样保留历史审计行，只移除审计对正文修订的外键，保留项目/主体有关联的审计完整性。v4 的正常提交回执保持原有外键和回执恢复；删除内容前须在同一事务建立必要的防重放标记，再删除目标回执。最小管理 tombstone 仅存项目 ID、目标 ID、管理员主体、清除类型与时间；既不依赖修订，也不含正文、证据、标题、理由或历史回执。常规历史审计与最小清除墓碑用途不同。测试夹具验证事务内清理时可在移除旧审计行前保留其完整性，最终只提交最小 tombstone 和标记。

有界标记按 `(project_id, principal_id, operation, key_mac)` 隔离，只有绑定同一认证主体和写权限后才检查。标记不保存原键、请求摘要、记忆 ID、正文或结果。在内存使用域分隔 HMAC-SHA-256；每库密钥由 SQLite 初始化，与标记存同一数据库，可以保护单独导出的标记，却**不抵抗整库披露、旧备份或同 OS 用户控制**。沿用依赖树已锁定的 `hmac 0.13.0`，仅增加 Storage 直接依赖边，不新增外部服务或凭据后端。

测试清除夹具保存自清除决定起 24 小时的标记。命中只返回标准冲突，不回送旧回执或目标。窗口由可信时钟裁决，新的成功事务只删除至多 32 个过期标记。历史上已物理清理的回执无法恢复其键；在有限窗口外没有永久去重或识别相同内容的保证。生产没有生成清除标记的命令或入口；正式 Purge 必须另外审查权限与明确确认、所有目标回执、索引/检查点副本、清除维护策略和备份边界，不得将合成夹具视为 API 验收。数据库逻辑清除不等于 SSD 物理擦除。

## M-2：可信本机时间边界

StorageWorker 在同一个调度项内形成一个可信 UTC 毫秒样本。进程内用稳定的 wall/monotonic 基点，超过 5 秒的累计偏移拒绝；跨重启使用上次成功观测的持久时间下界，首个有效新样本距已有下界超过 7 天也保守拒绝。Epoch 或更早、不可表示时间和已接受观察之后的墙钟回退均拒绝。无历史可信样本时信任本机首次有效时间；迁移时以下界覆盖现存凭据签发和修订提交时间，不能证明 v4 曾观察但未记录的到期决定。单调计时仍用于队列/执行预算，不冒充跨重启 UTC。

时间下界在业务事务前单独持久化，避免已经观察到的到期随后因授权拒绝或事务回滚而遗忘。授权、CAS、正文、审计和回执仍在原有业务写事务，认证与读取均重新校验。不保证多写者环境或在 COMMIT 瞬间重新采样；接受时间是单一专用 worker 的入场样本，有既有排队/执行预算。正常显式撤销不依赖 TTL，可在时钟异常期间继续执行；身份审计等非 TTL 时间戳仍是独立诊断元数据。状态记录按可信样本推进，异常时不会清理有效窗口或重新执行操作。

关闭期间无独立参考时钟，时间正常流逝与界限内前跳不可总是区分；长时间停机或休眠也可能触发保守拒绝。管理员应先核对/校正主机时间，再重启并对账；若主机时间正确、上次可信记录却确已超过七天，单纯重启也不会放行。这是有意的可用性限制；不要回拨主机时钟、修改数据库时间下界或替换原数据库来绕过。应保留原目录与既有备份不动；如需继续开发，可另开一个完全独立的临时合成数据库。原库恢复仍需后续独立审查并明确批准的管理方案，此批不增加强制重置入口。无需外部时间服务。这不是防恶意同用户修改系统时间或回滚 SQLite 备份的机制。

时钟拒绝返回服务不可用：项目工具内的二次授权时钟检查使用既有 MCP `UNAVAILABLE`，不误报为 `INTERNAL`，也不触发认证重试。不能据此断定过去调用未提交。只有重新确认时间且原窗口有效时才可按原同键同参核对已提交结果；结果未知时不自动重放、不自动换键。该批次不承诺超过正常保护期后仍可查询回执。

## 验证与剩余门禁

| 项目 | 结果 |
|---|---|
| Linux x86_64 原生、锁定工具链与工作区编译 | PASS，合并基线与限定批次均实际运行 |
| 批次合成数据验证 | PASS：`cargo test --workspace --locked --offline` 原生 63 项；包括四项新增用例及原有的 HTTP/stdio、崩溃、备份、授权与六类语料回归。增加合成时钟的已提交响应丢失路径断言 |
| 批次静态与独立包验证 | PASS：`cargo fmt --all -- --check`、锁定 workspace check、锁定 Storage 单包 check、锁定 workspace Clippy (`--all-targets -- -D warnings`) |
| Linux 环回协议探针 | PASS：Node 24.22.3，`node tests/probe.mjs`，两个 Wire 客户端返回同一个实例 UUID；未使用或登录官方客户端 |
| 批次 Windows、Linux、macOS 原生及依赖审计 | PASS。Windows x86_64 `146458274520`（64 项）、Linux x86_64 `146458274389`（63 项）、macOS ARM64 `146458274562`（63 项）；三平台原生宿主、Storage 单包检查及下面五项用例均核对为实际运行。cargo-deny / cargo-audit `146458274132` 双 PASS |
| 原报告第 6 节八项跟踪 | DEFERRED，原文未归档 |
| 本机 Windows、Arch WSL2 Interop、官方客户端取消、Agent OS 钥匙串、完整路径 TOCTOU、断电、旧备份回退 | NOT RUN / DEFERRED |
| 真实数据、线上恢复及 Phase 1D | NO-GO |

保留未授权 Low 事项：不可见格式字符/双向文本的安全显示、多语言兼容、patch 缺省/null/替换/清除的协议契约、项目/主体累计资源预算。SQLite 确定的延迟外键失败与 COMMIT 后响应丢失不是同一类，不能将未知结果说成已回滚。Phase 1C.3 余下开发仍待负责人批准和原始报告门禁；独立审查者另行指定。

## 本批次 CI 测试证据

在以上三个 job 的实际日志中，核实下列四项新用例和一项扩展用例均通过：

- `confirmed_expiry_survives_restart_and_untrusted_clock_cannot_change_business_state`
- `internal_erasure_fixture_retains_only_scoped_replay_block_and_minimal_tombstone`
- `create_commit_failure_from_deferred_pointer_constraint_rolls_back`
- `populated_v4_migration_rolls_back_and_then_preserves_history_and_receipts`
- `committed_receipt_survives_response_timeout_cancellation_and_restart`

协调者另外在原生 Linux x86_64 上执行 `cargo test --locked --offline -p mnemosyne-storage --lib memory::tests:: -- --test-threads=1`，10 项通过。限批到此停止；无 1C.3 合并、无开放生命周期接口。原件及八项追踪见独立复核；任何扩大范围仍需负责人批准。

## 独立审查后的限定跟进（第 1 轮）

以审查基线分支头 `5e2d825a8ae479e2a3920db4508f1ba2c85aebd1` 为起点。项目工具仅纠正时钟异常的 MCP 分类，`memory_update` 描述明确“先确认可信时间及原窗口仍开放，再显式用原键原参核对；否则先对账”，不改变自动重试、认证或期限。合成夹具覆盖两条历史修订的固定状态清理、按项目/主体/操作区分的标记、明示新键与正常到期后复用、失败事务无部分数据。补了普通创建与既有记忆当前指针更新失败断言，不新增正式清除接口。审查提出的独立事件主键暂留后续正式生命周期设计；七天策略仅补充运行限制，没有更改判定或引入恢复入口。

Dot 云 Linux x86_64 / Rust 1.96.0：格式检查、锁依赖 Clippy 和 Storage 单包检查 PASS；`cargo test --workspace --locked --offline` 65 项 PASS，包括新增 MCP 纯映射与普通创建回归。本轮被测提交 `969df1ab6153750eca6a2f62ed9acaa26ec7e3c1` 的 [CI 47781510842](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47781510842) 四项通过。Windows x86_64 `146501342982`（66 项）、Linux x86_64 `146501342681`（65 项）、macOS ARM64 `146501343085`（65 项）；三平台 Storage 单包及新增与加强的四个用例均在实际日志中核对，cargo-deny / cargo-audit `146501343181` 通过。未借用原有限批次证据。报告归档提交仅改文档和原件的 Git 行尾规则，未重跑 CI。

## 合成开发增量：检索与事务内索引

以已归档原报告的 `521317468daeb7ac993291995a6af2678c49bfad` 起步。保留已发布 v5 不动，v6 在迁移事务内从真实 active 当前修订回填稳定的关系行 ID 与 contentless-delete FTS5 trigram；新建和更新在原业务事务内替换索引，故障会一起回滚。索引不保留第二份正文列，FTS5 设置持久 `secure-delete`，同一写连接明确启用 SQLite `secure_delete=ON`。这些是清除的前置，不是 Purge、文件字节清理、外部备份或硬件擦除验收。

`memory_search` 在与授权同一 worker 调度项内，使用认证项目和 active 状态过滤直接编译候选；长词把索引项目标记放入 MATCH，同时在 SQL 精确校验项目和当前修订；短词严格参数化转义 `!`、`%`、`_`。单请求最大 128 UTF-8 字节、八个词、每页 16 个摘要、查询累计前 128 个候选。游标绑定项目和规范化词序列，不是授权令牌或长期快照，写入可能改变后续排名。标题与证据依然是非可信数据；不返回正文、分数或全库数量。复用现有请求缓存、并发、排队、执行中断和 12 KiB 序列化预算。共享 FTS BM25 的语料统计与执行时长有可能通过排序或时序间接暴露有限的跨项目统计；候选隔离不等于统计分区，只适用于当前合成 gate，真实数据前另行处理。

本增量验证 §6.1 的 v6 回填、迁移失败与索引/业务故障原子性，以及 §6.2 的高相关跨项目诱饵、未授权／不存在统一错误、两路候选和游标绑定。六类生产流回归与既有 Phase 1A 语料分开保留。生命周期、正式 Purge、时钟恢复、证据/检查点等不在这个提交内；本增量不放行后续阶段或声明全阶段验收。

该增量在 Dot 云原生 Linux x86_64、锁定 Rust 1.96.0 通过 fmt、Clippy、Storage 单包检查和 `cargo test --workspace --locked --offline` 68 项。HTTP 与实际 stdio 薄桥合成回归均调用检索；本地 Windows、WSL2、钥匙串专项和真实厂商客户端仍未运行。该增量的独立 GitHub 原生矩阵待推送提交后核实。
