
# Phase 1E · 写入护栏代码审查材料

> 后续状态见[合并记录](phase-1e.md#写入许可证与测试就绪判定)。PR #11 已合入 v13 合成实现，PR #12 修正测试就绪判定。以下保留原阶段记录，未逐项证明的验收标准不据 CI 整体结果改判。

实现分支以 `main` 的 `9d7b54b57b47d76860d9bd4f6c0bc416c716c6e1` 为父基线，包含 PR #10 归档。设计输入为 `38b7cbd8ac8d3072632b48ad3f1c6a710740a07b` 的[合同](phase-1e-write-guard-contract.md)、[验收矩阵](phase-1e-write-guard-verification.md)和 [ADR-009](adr/009-project-write-permits.md)。复核按实现分支的固定提交查看。实际受管恢复仍按决策 A 关闭。

## 审查路径

| 审查项 | 实现和主要测试 |
| --- | --- |
| 迁移及安全打开 | [v13 DDL](../crates/storage/src/write_guard_v13.sql)保留原 session、grant 与普通回执，重建外键、唯一索引并添加撤权触发器。[SQLite Worker](../crates/storage/src/worker.rs)使用原迁移账本，在 Daemon 启动的写连接核验 WAL FULL。[迁移回滚测试](../crates/storage/src/memory/write_guard_tests.rs)和[真实 v12 二进制测试](../apps/mnemosyne/tests/support/write_guard.rs)分别覆盖事务失败、已检查点库和 WAL 中的 v13。 |
| 六入口及原子记账 | [apply_mutation](../crates/storage/src/memory.rs)在授权和代次后匹配许可证，原请求回执优先于扣费。[许可证 Storage](../crates/storage/src/write_guard.rs)限定总数、操作数和逻辑字节。业务写入、索引、审计、余额、普通回执和防重放证据原子提交。检查测试中的并发末额、UTF-8 计费、CAS 失败和写入对账表失败回滚。 |
| 最终时限、撤权和未知提交 | [SecurityClock](../crates/storage/src/clock.rs)观察失败锁住本实例许可证，Worker 在进入提交的临界区复验期限和取消。借助受控的提交前后观察点验证最后时限、丢回包与重启。grant 更新、删除和凭据撤销跟许可证关闭同事务排序。 |
| 回执、保留与空闲/重启回归 | 管理对账在[管理 Storage](../crates/storage/src/write_guard/admin.rs)。只有时间窗口能在同一实例内可靠确认才披露明细。缺少新鲜可信观测、跨重启或明细已过期时只返回 `reserved`。永久 MAC 键不随限期明细、Purge 或关闭许可证清理。旧证失效后，即使用新证也不能提交相同四元组。 |
| 管理面与旧客户端 | [管理员 Daemon 路由](../crates/daemon/src/identity.rs)强制管理员凭据，现有 MCP 形状保持兼容。[`ControlClient`](../crates/bridge/src/control.rs)确认同实例、控制版本和能力位，启用响应丢失后给出只读对账命令。合成测试验证同一 HTTP/stdio 额度、旧 Daemon 的 `UNSUPPORTED` 和 408 后的单次启用派发。 |

## 合成操作者入口

使用显式隔离数据目录、私有 runtime 和本机回环 Daemon，下列是 `mnemosyne identity` 子命令。

- `enable-project-write-protection <project-id> --confirm` 启用并返回提交状态。收到 `outcome_unknown` 时运行 `project-write-protection-status <project-id>`，查到 `protected` 才继续。
- `project-write-protection-status <project-id> --principal-id <principal-id>` 读取当前授权版本、写入代次和安全时钟下界。首轮使用仅授予目标项目的独立临时主体，在确认启用后创建新凭据。
- `issue-project-write-permit` 从标准输入读取[协议定义](../crates/protocol/src/write_guard.rs)的 JSON 对象。首轮显式传两次总额、8192 / 12288 B、720000 ms 以内 TTL 及本轮绝对截止。许可操作条目只给 `memory_write` 和 `session_checkpoint` 各一次。结果未知时按 `--issue-request-id` 查询。确认状态和许可证后才向官方客户端交付选择器。
- `protected-write-outcome <project-id> <principal-id> <canonical-operation>` 从标准输入读取原幂等键。MCP 的 `memory_soft_delete` 使用规范操作名 `memory_delete` 查询。只有 `committed` 会包含许可 ID、计费和时间。
- `revoke-project-write-permit <project-id> <permit-id>` 只关闭指定许可证。清场按原管理流程撤除临时 grant、注销凭据并停止隔离 Daemon。

## 复验和边界

执行仓库的格式化、锁定 workspace 和独立 Storage 编译、Clippy 与全量 Rust 测试。本地真实旧二进制测试使用 `MNEMOSYNE_TEST_V12_BIN` 指向由 `d9c92b5378e02d0a1befa52728c2f81ffa7e9c22` 独立构建的 CLI，再运行 `cargo test --locked -p mnemosyne-cli --test cli_and_stdio_bridge write_guard::real_v12_binary_rejects_v13_database_and_v13_wal -- --ignored --exact`。[原生 CI](../.github/workflows/native.yml)在 Windows、Linux 和 macOS 上自动构建固定旧版本并运行此夹具，另外执行依赖审计。

合成 HTTP/stdio 的服务端证据与官方桌面客户端的逐次人工审批是两项验收。对账保留期以可靠观测来披露，无法确认时优先隐藏历史明细。逻辑字节不覆盖 WAL、索引、备份和长期标记的磁盘占用。旧二进制可能检查锁、缓存 discovery 或 SQLite sidecar，拒绝测试验收的是未启动服务、未提交业务或版本变更。物理断电、设备故障、真实数据启用和正式恢复另走既有门禁。


## 独立代码审查增量

基线 `5d480b300d18d307f604b7fade99fae566398f09` 的独立审查结论为 NO-GO。以下四个确定性用例在该基线上先执行，均复现失败。原记录待复审。后续 [PR #11](https://github.com/zhazhongshizi/Mnemosyne/pull/11) 记录修复头 `09c07cf` 增量复审 GO，仅限合成范围。

| 发现 | 修复与回归 |
| --- | --- |
| 恢复预览漏置闩锁，普通观测忽略最终提交检查的水位 | 统一检查持久下界、进程水位和双时钟连续性。异常在返回前锁住旧证。用 `recovery_preview_faults_latch_the_current_permit` 验证回拨与无效取时，用 `first_read_after_commit_rejects_rollback_below_the_commit_sample` 验证普通读取拒绝低于已接受提交样本的墙钟。 |
| 休眠后可能披露旧明细 | 用新墙钟与单调样本验证连续性。无法确认保留期时只返回 `reserved` 和 `clock_unavailable`，历史许可详情在逻辑上隐藏。用 `suspend_without_monotonic_progress_hides_outcome_and_historical_permit` 验证墙钟前进 25 小时但单调时钟仅前进 1 毫秒。数据库里仍保留原永久键和未清理明细。历史许可披露只以不可变的签发时间作为最早关闭时间，防止延迟清理补记关闭时间后重开详情。该相邻边界已在中间补丁复现。原有重启回归同时验证旧键不能用新证重写。 |
| 最终检查期间取消仍可能提交 | 取消和取得提交权竞争同一次原子状态转换，最终许可证检查之后重验执行时限。用 `cancellation_during_the_final_permit_check_rolls_back` 在取时处放置挡板，验证提交权前取消清空业务状态、余额变化和回执。原有提交后丢回包用例继续验证只读对账。 |

真实旧二进制拒绝夹具仍验收无服务发布及项目保护状态重开可见。该夹具未新增旧库重开后的余额与回执断言，归入待补覆盖。
