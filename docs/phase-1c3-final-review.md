# Mnemosyne Phase 1C.3 · 最终独立复核

**最终结论：Phase 1C.3 独立验收 PASS，仅限隔离合成数据。**  
**范围：** 仅隔离的合成数据、临时数据库和测试凭据。此审查由与实现分离的审查者完成；只检查固定远端代码与已有的合成测试结果，没有读取开发进行中的工作副本、修改实现、推动合并或执行攻击复现。通过任一子里程碑不意味着完整 Phase、1D、真实数据或线上恢复已获允许。

## 1. 来源与精确证据

起点 `521317468daeb7ac993291995a6af2678c49bfad` 为既有独立限批报告与 Claude 原件归档。Claude `docs/phase-1c2-review.md` 原始文件 25,632 字节，SHA-256 `ed249a033a7274f788ba5b22d8b9754e14c83896021526855a96917585b4675a`；以原件 §6 八项及 PLAN、AGENTS、ADR-002/003/004/006 为准，不以摘要代替。历史基线 `8c84aef5580e410f02bce74b8ac02af21f3f2ae0` 的原生 CI [47766295741](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47766295741) 与限批审查 [47781510842](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47781510842) 均通过；这些不替代后续提交的 CI。

| 子里程碑 | 精确代码与实际证据 |
|---|---|
| v6 事务索引、检索 | `0cd0956981e024a4af5484a21feec944dab3f023` · Run [47785393644](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47785393644) 四项通过；Windows / Linux / macOS 原生测试 69 / 68 / 68。后段已实刷索引后的故障回滚证据后由 v8 关闭。 |
| v7 原始长停恢复 | `351cc2f9f874bec24ea042ec5638cf0b0e1d2a5c` · Run [47786872516](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47786872516) **FAIL**。原生测试 70 / 69 / 69 通过；审计遇到 `RUSTSEC-2026-0649`，没有忽略警报或执行漏洞复现。 |
| v7 跟进、长停恢复通过 | `ce7cf83eb4d02e5ba448fb8e7adc47c1e30cd2c0` · Run [47787960748](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47787960748) 四项通过；72 / 71 / 71。只将 `serde_json` 改为修复版 `1.0.157` 与对应校验和；实际原生日志核对 90 天长停、4,100 条普通回执、管理端确认及重启对账，cargo-deny 与 cargo-audit 双 PASS。 |
| v8 状态、受控 Purge | `b2cb7c08360286b9b9d864acfe01e2d8053954cf` · Run [47789515417](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47789515417) 四项通过；76 / 75 / 75。迁移、状态 CAS、FTS 实刷后审计故障回滚、管理确认及隔离文件/索引字节验证在实际日志出现。源码的旧审计事件编号复用问题不能因 CI 绿而消失。 |
| v9 人工证据、手动交接 | `6a2ce64a653f081b9198b1bc5736c545b0b399a4` · Run [47790231803](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47790231803)，四项通过；79 / 78 / 78。人工审核、项目内 checkpoint 范围与脱钩、旧库字节清理、认证 HTTP 均在实际日志验证。 |
| v10 收尾与最终代码 | `448577b4247384d381556e3752313e98f6b3093b` · Run [47791259367](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47791259367)，四项通过；81 / 80 / 80。审计 ID、目标容量及 BUSY 维护三项闭合；见下方验收与日志。 |

三平台表示 Windows x86_64、Linux x86_64、macOS ARM64 节点。不把 Wire 探针和合成真 HTTP/stdio 当官方 Codex/Antigravity 实测；本机 Windows、Arch WSL2、OS 钥匙串专项、物理断电和真实备份恢复均不据此标为已验证。

最终 Run 逐一核验的实际 checkout 均为 `448577b4247384d381556e3752313e98f6b3093b`：Windows x86_64 146533786438、Linux x86_64 146533786175、macOS ARM64 146533786285。三平台 fmt、workspace check、Storage 单包、Clippy、workspace test、Wire 探针和 Phase 1A 基准成功；逐条核查 15 个指定的索引、权限、幂等、迁移、时间、Purge、证据和 checkpoint 测试均在实际日志为 ok。包括 `synthetic_purge_streams_a_large_target_history_and_reserves_each_writers_keys`、`ordinary_reader_delays_purge_checkpoint_without_undoing_logical_commit`、`populated_v4_migration_rolls_back_and_then_preserves_history_and_receipts`、`post_index_audit_failure_recovers_old_fts_terms_and_active_pointer`、`reviewed_clock_recovery_preserves_invariants_after_months_and_lost_reply`。审计 146533785907 的 `cargo deny check` 与 `cargo audit` 双 PASS。

## 2. Claude §6 八项验收追踪

| 原件条件 | 当前结论 | 独立证据与边界 |
|---|---|---|
| 1. 索引与写入同事务 | 合成 PASS | v6 从 active 当前指针迁移回填，生产 create/update 与状态变更在授权事务中维护 FTS、修订、指针、审计、回执。既有迁移故障回滚；v8 用例在实际 FTS 改动后才注入审计失败，旧词/旧指针保留、新词不出现。 |
| 2. 检索隔离在候选阶段 | 合成 PASS | 长词 MATCH 内有项目 token，查询复核该项目、active 和当前 pointer，先于 rank/LIMIT。短词转义后参数化，跨项目诱饵、未授权/不存在一致、游标项目/查询绑定和六类合成生产流都有证据。无裸分数、正文、全局总数。共享 BM25 的语料统计和耗时不是统计隔离；此显著边界在真实数据前另审。 |
| 3. 状态迁移与 CAS | 合成 PASS | STRICT、延迟复合 FK、迁移失败回滚和旧记录存续；活动／归档／软删除由同事务授权、世代、状态及 revision CAS 决定，审计/索引/回执同提交。归档活动召回隐藏、已授权历史仍可查、普通 update 拒绝；软删不再普通可见或可取消。 |
| 4. 审计独立事件键、最小墓碑 | 合成 PASS | v8 审计不依赖修订，v9 同修订可叠加独立核验，v10 在带数据的前向迁移保留现存 ID 和证明外键，以 AUTOINCREMENT 保证自该版本起不复用；清除最高旧 ID 后新审计仍前进。Purge 不留正文、标签、理由、证明或旧请求摘要，只留最小 actor/project/target/time/type 及作用域 HMAC deny。 |
| 5. 有界防复活 | 合成 PASS | v10 两写者合计 4,102 条完整目标回执已提供逐行处理的合成用例。仍留目标回执 → 按项目/主体/操作/键的 HMAC 拒绝标记，按可信时间保留至少正常回执窗口，旧同键同参冲突；异键相同内容和正常窗口过后不是永久内容去重。v7 长停恢复又以代次拒绝过时写、保存有关 deny。不保证重建部署前已清除的旧键。 |
| 6. 索引与本地文件清除 | 合成 PASS（受控文件） | SQLite 与 FTS secure-delete、v8 vocab、隔离 DB 的唯一正文存在/不再存在、WAL TRUNCATE；v9 从有内容的 v4 迁移后再确认所选合成字节不留，清除附带证明和 checkpoint 引用。逻辑事务与维护状态区分；v10 正常读者 BUSY 用例在同一合成库确认墓碑、读者结束、正常停止并重启后确认截断。不证明历史旧空闲页、所有文件系统副本、旧备份、OS/SSD 上擦除；他人手动另贴的副本不能被服务识别。 |
| 7. 旧备份与旧授权恢复门禁 | 声明和禁止放行合格；真实/线上恢复 **NO-GO** | 同版本旧快照仍可能复活内容、验证值、授权及旧代次；合成文件证明不等于恢复防回退。真实恢复须独立清除账本、凭据/授权统一失效重签、未决写对账、受控验证，且另获负责人批准。 |
| 8. 时钟和 revision 契约 | 合成 PASS | 生命周期以 revision、checkpoint 以单调序号；不以提交墙钟决定先后。经既有本机管理载体确认正确 UTC 可恢复原库正常 90 天长停。事务只前推持久下界并旋转写入代次、撤旧 Agent、保护旧已保存键；旧或省略代次从不自动盖戳或重跑。确认回执丢失先只读核对；不把未知当未提交。不能验证无独立时钟时的真实停机时长，不能任意重置或回拨。 |

## 3. 补充边界

- **手动 checkpoint 和证据：** 单项目同 worker 先授权，active 上下文仅回有界标题、来源、可读引用；不自动复制或解释引用，不运行命令、不跟随证据路径。不复用写代次，普通 Agent 无法标验证；管理员显式审核按目标 revision 与最新审核事件 CAS。原始 agent_report 保持独立；verified 只表示对该修订的人工作业，不是对 Agent 声明的 evidence_ref 或内容中任意链接背书。
- **容量与运行：** 合成证明覆盖 4,100 旧回执的恢复；无固定永久上限不代表任意库能在 15 秒维护预算内完成。受控服务收到超时仍可有已提交结果，须查询编号/墓碑再做后续，不自动重发、换键或越过旧世代。Purge 的 SQLite/WAL 成功只表示审过的文件边界，不能承诺硬件擦除。未授权实时使用或生产环境迁移。
- **范围管理：** 不推送合并、发布或进入 Phase 1D；如后续负责人单独批准合并，应明确这是合成开发验收，不等同真实项目接入。在真实数据前保留旧快照回退、路径 TOCTOU、实际断电、官方客户端取消/超时与未知结果、OS 钥匙串与 M1b/非默认文件系统、容量预算和物理删除治理门禁。

## 4. 最终签字栏

**对 `448577b4247384d381556e3752313e98f6b3093b`：完整 Phase 1C.3 合成数据独立验收 PASS。** 此范围内无剩余阻断，无需再做修订轮。建议保持独立分支，未经另行明确批准不合并、不进入 1D。真实数据、旧快照恢复及线上恢复继续 NO-GO；不得把本结论作为开放这些能力的理由。
