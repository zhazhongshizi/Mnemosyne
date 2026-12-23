# Mnemosyne · Phase 1D/1E E.3c 合成验收记录

> 分支 `codex/e3c-neon` · 基线 `eb1c5a4073a50f03798db4f32b77cf08fbe7ab2e`
> [ADR-011 只读凭据生命周期、历史容量解耦与显式换证](adr/011-readonly-credential-lifecycle.md)
> 本记录截至提交前的 Windows x86_64 本机复审。测试在仓外私有合成目录中使用 `file` 后端，每次只交付一份只读配置。**不构成 Phase 1D/1E 整体验收**。后续远端 CI 和合并结果以关联 PR 为准。

---

## 1. 状态总览

| 维度 | 状态 | 说明 |
| --- | --- | --- |
| 本地格式 / 编译 / 严格 Lint | **PASS** | `cargo fmt --all -- --check`、`cargo check --workspace --all-targets --offline --locked`、`cargo clippy --workspace --all-targets --offline --locked -- -D warnings`（0 警告）、`mnemosyne-storage` 独立检查全部通过 |
| 本地全量 Workspace 测试（Windows x86_64 隔离合成，产品代码基线轮） | **PASS** | **261 passed, 0 failed, 6 ignored**（第 1 轮审阅修复后全量跑通；第 2 轮仅修测试夹具清理，未改任何产品代码，本轮定向重跑受影响 CLI 8 项均 PASS，其中 `daily_e3c` 现为 7 项） |
| 显式忽略内容链（`e3b_content_loop` + `daily_reconcile_content`） | **PASS** | **2 passed, 0 failed**（产品代码基线轮实测，本轮未改产品代码与 `e3b.mjs`） |
| E.3c A–G 专项合成测试与清理回归（Storage + Daemon + CLI） | **PASS** | Storage 5 项 + Daemon 2 项（产品代码基线轮）+ CLI `daily_e3c` **7 项** + `daily_park::daily_resume_two_generations` **1 项**（本轮实测 **8 passed, 0 failed**，3 秒后精确路径进程 `0`、隔离根内残留目录 `0`） |
| Node 烟测与语法检查 | **PASS** | `node --check apps/mnemosyne/tests/support/e3b.mjs`、`node --check tests/e3c-desktop-prepare.mjs`、`node tests/probe.mjs`（产品代码基线轮通过，本轮未改脚本） |
| Storage 检索基准回归（`phase1a_bench --release`） | **PASS** | `HybridTrigramFallback` 495 样本 mean `338.65 µs`、p50 `315 µs`、p95 `684 µs`（产品代码基线轮实测） |
| 独立代码审查及二轮修复复核 | **PASS** | 首轮 5 项负例及旧版离线 pending 对账独立复验通过。第二轮单跑过期换证用例，再运行 7 项 E.3c 和 1 项连续重启测试，8/8 通过。两次结束 3 秒后均无匹配的 Daemon 进程或测试夹具残留。 |
| 远端三平台原生 CI 与依赖审计 | **NOT RUN** | 本地复审时尚未创建正式 PR。 |
| 真实 Desktop 客户端（Codex Desktop / Antigravity Desktop） | **NOT RUN** | 已提供隔离准备脚本 [`tests/e3c-desktop-prepare.mjs`](../tests/e3c-desktop-prepare.mjs)，待另行授权后一次集中人工验收 |
| 真实用户数据 / 真实系统钥匙串 / 同库双交付 | **NOT RUN** | 本轮禁止触碰真实环境与双交付 |
| 真实环境发布 | **NOT RUN** | 本次验收仅覆盖合成环境。 |

---

## 2. 实际执行命令与精确结果（Windows x86_64 隔离环境）

所有测试均在用户根下新建的独立私有隔离目录执行（通过 `icacls /inheritance:r` 隔离父目录 ACL，覆盖 `HOME`/`USERPROFILE`/`LOCALAPPDATA`/`APPDATA`/`XDG_DATA_HOME`/`CODEX_HOME`/`TEMP`/`TMP`，保留 `CARGO_HOME`/`RUSTUP_HOME`，清除 `MNEMOSYNE_AUTH_TOKEN`，结束 `finally` 完整清场）：

| 命令 | 退出码 | 实际计数 / 关键输出 |
| --- | --- | --- |
| `cargo fmt --all -- --check` | `0` | 第 2 轮修复后通过 |
| `cargo clippy -p mnemosyne-cli --all-targets --offline --locked -- -D warnings` | `0` | 第 2 轮修复后 0 warnings, 0 errors |
| `cargo test --offline --locked -p mnemosyne-cli --test cli_and_stdio_bridge -- --test-threads=1 e3c_offline_expired_precheck e3c_teardown_stops_resumed_daemon_and_releases_lock_before_cleanup` | `0` | 第 2 轮修复后 **2 passed, 0 failed**；`BEFORE_EXE_PROCS=0`、`AFTER_3S_EXE_PROCS=0`、`LEFTOVER_IN_TMP_BEFORE_RMDIR=0`、`TMP_REMOVED=True` |
| `cargo test --offline --locked -p mnemosyne-cli --test cli_and_stdio_bridge -- --test-threads=1 daily_e3c daily_park::daily_resume_two_generations` | `0` | 第 2 轮修复后 **8 passed, 0 failed**（全部 7 项 `daily_e3c` + `daily_resume_two_generations`）；`BEFORE_EXE_PROCS=0`、`AFTER_3S_EXE_PROCS=0`、`LEFTOVER_IN_TMP_BEFORE_RMDIR=0`、`TMP_REMOVED=True` |
| `cargo check --workspace --all-targets --offline --locked` | `0` | 全 7 个 workspace crate 编译通过，0 警告（产品代码基线轮） |
| `cargo clippy --workspace --all-targets --offline --locked -- -D warnings` | `0` | 0 warnings, 0 errors（产品代码基线轮） |
| `cargo check -p mnemosyne-storage --all-targets --offline --locked` | `0` | Storage 独立编译通过（产品代码基线轮） |
| `cargo test --workspace --offline --locked -- --test-threads=2` | `0` | `bridge` 23 + `cli(unit)` 16 + `cli(cli_and_stdio_bridge)` 78(3 ignored) + `cli(wsl2)` 1 + `daemon(unit)` 6 + `daemon(integration)` 26 + `platform(unit)` 22 + `platform(security)` 7(2 ignored) + `probe` 2 + `protocol` 6 + `storage(unit)` 51 + `storage(integration)` 23(1 ignored) = **261 passed, 0 failed, 6 ignored**（产品代码基线轮；第 2 轮未改产品代码，仅增 1 项 CLI 测试并在上方定向验证通过） |
| `cargo test --offline --locked -p mnemosyne-storage --lib resume_reader` | `0` | **2 passed, 0 failed** |
| `cargo test --offline --locked -p mnemosyne-cli --test cli_and_stdio_bridge -- --ignored --nocapture --test-threads=1 daily_park::e3b_content_loop daily_park::daily_reconcile_content` | `0` | **2 passed, 0 failed**（Codex & Antigravity 全链 3 代 PASS） |
| `node --check apps/mnemosyne/tests/support/e3b.mjs` | `0` | 语法无误（文件未改动） |
| `node --check tests/e3c-desktop-prepare.mjs` | `0` | 语法无误 |
| `node tests/probe.mjs` | `0` | 线级烟测通过 |
| `cargo run --release --offline --locked -p mnemosyne-storage --example phase1a_bench` | `0` | `HybridTrigramFallback` 495 samples mean `338.65us`, p50 `315us`, p95 `684us` |
| `git diff --check` | `0` | 无尾随空白或冲突标记 |

---

## 3. 设计第 6 节 A–G 验收证据映射

### Group A · 容量、部分索引查询计划与步数不变性、E.2 兼容
- 覆盖用例：`mnemosyne_storage::write_guard::reader::reader_tests::group_a_capacity_10k_history_query_plan_step_invariance_and_e2_preservation`、`mnemosyne_storage::write_guard::overview::tests::resume_reader_requires_exact_live_slot_and_one_clean_boot`、`daily_e3c::e3c_online_reissue_codex_40_rounds_and_antigravity_crossing_32_limit`
- **实测查询计划（SQLite 3.54.1 bundled）**：
  ```text
  SEARCH identity_agent_credentials USING INDEX identity_open_by_expiry (expires_at_ms>?)
  ```
  无 `SCAN identity_agent_credentials`，无 `USE TEMP B-TREE FOR ORDER BY`。
- **实测 SQLite VM 进度回调步数（`progress_handler(1)`，混合同主体/异主体过期与未到期已撤销历史，另含 33 份 `cleaned` 签发记录）**：
  | 历史凭据行数 | VM 步数 | `daily_reader_facts` | `verify_resume` |
  | ---: | ---: | --- | --- |
  | 0 | 818 | `Active` | PASS |
  | 1 | 818 | `Active` | PASS |
  | 31 | 818 | `Active` | PASS |
  | 32 | 818 | `Active` | PASS |
  | 33 | 818 | `Active` | PASS |
  | 128 | 818 | `Active` | PASS |
  | 10,000 | 818 | `Active` | PASS |
- **E.2 合同保留**：超过 32 条后 `overview_facts` 与 `mnemosyne overview --stdin` 依然返回 `credentials.state = "unknown"`、五计数全 `null`、原因 `credential_limit`；`list_agent_credentials` 按 32 条分页无遗漏；128 条未决签发上限维持不变（`agent_issuance.rs` PASS）。
- **负向准入**：0 有效、同主体 2 有效、异主体第 33 行隐藏有效、`incomplete`/`cleanup_pending` 未决、selector 撞号、时间模糊（`wall < expiry <= upper_wall`）均严格阻断。

### Group B · 受控时钟边界与 40+ / 45 轮换证证据
- 覆盖用例：`group_b_controlled_clock_boundaries_and_45_reissue_rounds`、`resume_reader_expires_between_boot_and_activation`、`e3c_online_reissue_codex_40_rounds_and_antigravity_crossing_32_limit`、`e3c_offline_expired_precheck_preserves_handoff_then_resume_reissue_succeeds`
- **Storage 45 轮受控时钟换证**（以 1800s 短期试用旧证起手）：
  - 每轮 `approved_ttl_seconds == 1800`（绝不放大为 86,400s）；`auth_deadline_ms` 截断生效且余量不足拒绝。
  - 45 轮结束后全库恰好 `46` 条 `identity_agent_credentials`、`45` 条 `identity_reader_bindings`、`45` 条 `revoke_credential` 审计、`0` 条未决 `incomplete`。
  - 每轮检验历史全部旧 token（0..N-1）均立即被 `authenticate_agent` 拒绝。
  - 精确覆盖跨午夜重启 0 新增行、`expiry == upper_wall` 与 `wall < expiry < upper_wall` 返回 `reader_time_ambiguous`、`expiry == wall` 返回 `Expired`、回拨时钟报 `clock_unknown`、7 天边界（`7d` 放行 / `7d + 1ms` 拒绝）。
- **CLI 40 轮真实在线换证（Codex）+ 2 轮（Antigravity）**：
  - 真实调用 `mnemosyne --json daily reissue --confirm` 40 轮跨过 32 条上限。
  - 磁盘 `agent-credentials/` 始终仅保留 **1 个** `.token` 槽（0 旧秘密累积），工作区配置仅变更 `--agent-credential` selector，`.git/info/exclude` 与 `target-v1.json` 零改动。
  - 旧 selector 桥拒绝、新 selector 桥通过 `project_list`/`project_context` 且拒绝写；40 轮后仍可正常 `daily park` → `daily parked` → `daily resume`（0 新增凭据）。
- **停机过期预检 + 离线换证**：
  - 60s 跨度凭据停机后过期，普通 `daily resume --confirm` 在 `lock.promote` **之前**以 `reader_expired`（exit 3, `next: "resume_reissue"`）拒绝，`daemon.lock` 仍属实例 A，`parked-v1.json` 字节不变，无 `resume-pending-v1.json`，零 `-wal`/`-shm` 边车。
  - 随后 `daily resume --reissue --confirm` 一次确认完成离线换证与重新启动，旧槽精确清理，旧桥失效，新受限读证生效。

### Group C · 双项目 / 双主体 / 双工作区权限与不可复活
- 覆盖用例：`group_c_scoped_reader_permissions_and_non_revival`、`reader_lifecycle_control::daily_reader_and_reissue_control_security_and_online_roundtrip`、`e3c_v13_upgrade_park_and_resume_upgrade_reissue_codex_and_antigravity`
- **前后权限差量**：
  - 升级前 `legacy` 读证跟随主体 grant；换证后 `scoped_reader` 绑定 `(P1, W1, S1, auth_version, delivery_binding)`，仅能读取 `P1`、`project_list` 仅返回 `[P1]`，拒绝 `P2`、拒绝所有写操作、拒绝签发或消费写许可（写失败 0 业务行、0 许可消费、0 新增 grant）。
  - 解绑同项目无关工作区 `W2` 不影响 `W1` 读证；增授 `P2`、将 `P1` 升为 `Write`、移除 `P1` grant 或解绑 `W1` 均同事务撤销 `scoped_reader` 并写入 `revoke_credential` 审计；后续移回额外 grant、降回 `Read` 或重新登记 `W1` **均不可复活**已撤读证。
  - 缺失 `identity_reader_bindings` 行的 `scoped_reader` 绝不回退 `legacy`。
  - 控制面安全：普通 Agent Bearer 访问 `/control/v1/daily-reader` 与 `/control/v1/daily-reissue` 在认证前即返回 `403 Forbidden`；超 2048 B 返回 `413`；位置数组返回 `400`；未来版本返回 `400 Unsupported`；缺少实例头返回 `400`；`PREPARED` 态仅放行 `/status`、`/overview`、`/daily-reader`，禁止 `/daily-reissue` 与业务 MCP。

### Group D · 故障矩阵与并发中断对账
- 覆盖用例：`e3c_reissue_pending_interruptions_races_and_reconcile`、`daily_reconcile_*`、`reader_lifecycle_control`

| 故障 / 竞争场景 | 预期与实测行为 |
| --- | --- |
| 在线双并发 `daily reissue --confirm` | 至多 1 个胜出（`result: "reissued"`），另一方受管理锁/槽锁拒绝，无双活或损坏，最终 `daily status` 通过 |
| `resume-pending-v1.json` 与 `reissue-pending-v1.json` 并存 | `daily status` / `reconcile` / `reissue` 一律报 `resume_record_invalid` / `record_invalid`（exit 1），原样保留现场 |
| `reissue-pending-v1.json` 存在时尝试 `park`/`reissue`/`resume` | 全部返回 `pending`（exit 3），不重发或覆盖 |
| DB `NotStarted`（意图已写但未提交）执行 `daily reconcile --confirm` | 确认未提交后清理 pending（`reissue_aborted_clean`, exit 0），不新签也不撤销原证；二次对账返回 `no_pending` |
| DB 已 `Committed` 但配置仍指向旧 selector 且旧 `.token` 仍在 | `daily reconcile --confirm` 仅向前补齐受管配置与清单替换、精确清理旧 `.token`、清除 pending（`reissue_completed`, exit 0）；二次对账返回 `no_pending`（0 重复签发/撤销） |
| 对已 `Committed` 操作发送 `CleanupUncommitted` | Daemon 拒绝返回 `409 Conflict` |
| 并发撤权先于 `commit_reader_reissue` | 单事务 CAS 撤销返回 `Conflict` 回滚，新候选凭据永不生效 |

### Group E · #24 启动对账回归
- `daily_park::e3b_content_loop` 与 `daily_park::daily_reconcile_content` 全通（2/2 PASS）。
- `mnemosyne-bridge` 全部 23 项零派发负例（取密后同内容重发布零连接、握手后替换发布/槽零 HTTP 字节等）全通（23/23 PASS）。
- `daily_park::daily_resume_*` 与 `daily_park::daily_reconcile_*`（PREPARED 拒绝、在线 ACTIVE 补完、离线 A 保留原交接、B 退出后 A+H+P / B+H+P / B+P 返回 `offline_progressed`）全通（7/7 PASS）。

### Group F · v13 → v14 原位迁移、业务数据差量与双端盲读
- 覆盖用例：`group_f_v13_to_v14_inplace_upgrade_rollback_future_version_and_readonly_precheck`、`upgrade_park_server_ok_permits_only_v13_credential_limit_or_expiry`、`e3c_v13_upgrade_park_and_resume_upgrade_reissue_codex_and_antigravity`
- **迁移说明与实测结果**：
  1. 已是 1.5/v14 运行实例执行 `daily park --for-upgrade --confirm` 被拒（`reader_not_ready`, `shutdown: "not_sent"`），不误停机。
  2. 1.4/v13 运行实例因 `credential_limit` 或过期无法普通 `park` 时，由 `daily park --for-upgrade --confirm` 生成独立 `parked-upgrade-v1.json`（与 `parked-v1.json` 互斥）。
  3. 停机后普通 `daily resume --confirm` 遇到 v13 库或 `parked-upgrade-v1.json` 均以 `upgrade_required`（exit 3, `next: "resume_upgrade_reissue"`）拒绝，不改 `daemon.lock`、零 `-wal`/`-shm` 边车。
  4. 失败的 v14 迁移完整回滚，库保持完好 v13（`user_version == 13`，完整性与 FK 检查通过）。
  5. `daily resume --upgrade --reissue --confirm` 顺序执行：持锁只读预检 → 原位 v13→v14 迁移（旧凭据标记为 `legacy`）→ 首次 `scoped_reader` 离线换证与受管交付更新 → 独立原生 `resume`（单次承接 1.4 启动账本）启动 1.5/v14。
  6. **业务数据差量**：Codex 与 Antigravity 双端在 v13→v14 升级前后对全部 7 张业务表（`memories`、`memory_revisions`、`memory_checkpoints`、`memory_checkpoint_refs`、`memory_write_receipts`、`memory_audit_events`、`protected_write_outcomes`）做逐行 SHA-256 摘要比对，**差量为 0（完全一致）**；新 `scoped_reader` 通过真实 stdio 桥盲读中文正文、修订号 1、来源、checkpoint、Git SHA 及中文 FTS 检索（`蓝莓星图`）全部一致；仅预期新增 `schema_migrations(v14)`、`identity_agent_credentials(+1 scoped_reader)`、`identity_reader_bindings(+1)`、`identity_admin_events(+2)` 与新启动账本行。
  7. 未来版本 v15 被只读预检与打开路径严格拒绝。

### Group G · 使用成本核对
- 正常关机重启（`daily park --confirm` → `daily resume --confirm`）：**0 次换证**、0 次配置修改、0 次凭据新增。
- 过期换证路径（在线 `daily reissue --confirm` / 停机 `daily resume --reissue --confirm`）：**1 次明确确认**，**0 手填 UUID/路径/令牌**，**0 新工作区**，**0 全局配置改动**，**0 自动授权**；仅在换证完成后需在原工作区重载 MCP 或新开一次会话。

---

## 4. Codex 第 1 轮独立审阅 5 项阻断修复与确定性回归证据

| 编号 | 原阻断问题 | 修复措施摘要 | 实际执行的确定性回归用例 | 结果 |
| --- | --- | --- | --- | --- |
| **#1 (P0)** | 停机换证先提交后验原停机证据；维护子端未核对完整原停机证据及本次 `reissue-pending` 意图 | 父端在任何写入前、维护子端在独占 `ResumeLock` 内及 `ReissueCommit` 提交门均复用 `Site::stopped_with_options`（pins、DB 对象键、`shutdown.json` 键+SHA、无端点/无边车、交付摘要、v14）；子端强制校验已发布 `reissue-pending-v1.json` 键/摘要及全字段后才允许写入 `incomplete`/槽/DB | `daily_e3c::e3c_offline_stopped_evidence_and_reconcile_regressions`（`shutdown.json` 尾加 1 空格、同字节换 DB 对象、篡改/换对象旧槽、子端缺/错意图直调拒绝、离线 DB 已提交未换文件 `reconcile` 成功 + `resume` 接管） | **PASS** |
| **#2 (P0)** | 在线 3a `reconcile` 声称 `reissue_aborted_clean` 清 pending 后，原 `Commit` 仍 HTTP 200；持久 `incomplete` 缺归属核验 | `Status` 严格只读返回活 `Prepared`；`CleanupUncommitted` 在管理互斥下封堵匹配内存 `Prepare` 并记录有界已中止 `operation_id`（不干扰无关操作），迟到 `Commit` 必返 `409`；`reissue_operation_status` / 清理强校验 `principal_id`、`data_dir_id`、`backend='protected_file'` | `storage::reader_tests::e3c_reissue_operation_status_rejects_foreign_issuance_ownership`、`daemon::reader_lifecycle_control::e3c_reissue_status_is_readonly_cleanup_fences_late_commit_and_isolates_ops`、`daily_e3c::e3c_reissue_pending_interruptions_races_and_reconcile`（独立两轮 `Prepare`，第 1 轮中止后直接发旧 `Commit` 验 `409`） | **PASS** |
| **#3 (P1)** | 在线/离线 `reconcile` 未在变更前核对真实 `database_key`、`auth_version`/TTL 等；`install.rs` 允许同内容异对象覆盖 | `reconcile_reissue` 变更前核对真实 `inspect_existing_database_key`、`profile_key`/`sha`、`auth_version`/`approved_ttl_seconds`、离线原交接与清洁停机回执；`replace_installed_reader_with_held_lock` 对旧文件、未变更文件（`plugin.json`）、`rename` 前目标及 `workspace-config-v1.json` 实施严格对象身份校验 | `daily_e3c::e3c_reissue_pending_interruptions_races_and_reconcile`（`database_key=profile_key`、`auth_version+1`、`workspace-config-v1.json` / `.codex/config.toml` 同字节换对象）、`daily_e3c::e3c_offline_stopped_evidence_and_reconcile_regressions`、`daily_e3c::e3c_delivery_object_drift_upgrade_continuation_and_legacy_pending`（含 Antigravity 未变更 `plugin.json` 同字节换对象） | **PASS** |
| **#4 (P1)** | 替换旧 `.token`（同字节异对象）或清理失败被吞错，仍报完成并清 pending | 变更配置前先调用 `verify_old_slot_ready_for_cleanup` 拒绝未知替换物（`old_slot_changed`，不删替换物、不改配置、不清 pending）；实际 `cleanup_revoked_agent_file_slot` 失败返回 `old_slot_cleanup_failed`（保留 pending、不报完成、区分 DB 撤销与槽清理） | `daily_e3c::e3c_reissue_pending_interruptions_races_and_reconcile`（在线同字节换旧槽拒绝 + Windows 无 `FILE_SHARE_DELETE` 句柄真实删槽 I/O 失败 `old_slot_cleanup_failed` 及释放后重试补齐）、`daily_e3c::e3c_offline_stopped_evidence_and_reconcile_regressions`（离线同字节换旧槽拒绝） | **PASS** |
| **#5 (P1)** | 移走新 `.token` 后 `reconcile` 先切配置并删旧槽（剩 0 槽）才报错 | 在线与离线换证/对账均在改配置、删旧槽与更新交接**之前**完整核验新槽存在、私有单链接、selector 与 TOCTOU（**即使新证已到期亦不可跳过**），失败返回 `new_slot_missing`，保留旧配置与旧槽 | `daily_e3c::e3c_reissue_pending_interruptions_races_and_reconcile`（在线移走新槽保留旧配置与 1 个旧槽）、`daily_e3c::e3c_offline_stopped_evidence_and_reconcile_regressions`（离线移走新槽 + 离线新证已过期且移走新槽均报 `new_slot_missing` 且保留旧配置与 1 个旧槽） | **PASS** |
| **附加检查** | 升级已换证后、独立启动前中断续办是否重复换证；1.4/v13 旧 `resume-pending` 离线丢弃兼容 | `UpgradeV13` 对已 v14 且已有覆盖切换窗口的有效 `scoped_reader` 返回 `skip_reissue=true`，续办直接启动不重签；`reconcile` 仅在丢弃未推进旧 `resume-pending` 时允许 v13 头且不触发迁移 | `daily_e3c::e3c_delivery_object_drift_upgrade_continuation_and_legacy_pending`（3B 升级+换证后 `daily resume --upgrade --reissue --confirm` 续办保持 `total=2, revoked=1` 同 selector；3C v13 遗留 `resume-pending-v1.json` 离线丢弃保持 `user_version=13`） | **PASS** |
| **第 2 轮审阅 · 测试夹具清理缺陷** | `SyntheticParkHarness::stop_cleanly_for_teardown` 仅 `take()` 原始 `Child`，首次 `park` 后为空，导致重启后的独立 Daemon（B/C）在销毁临时目录前未被停止而残留并占锁 `mnemosyne.exe` | 仅修测试夹具（不动产品代码）：`stop_cleanly_for_teardown` 与新增 `stop_resumed_instance_strict` 在原始句柄为空时读取活 `endpoint.json` 并按精确 `--expect-instance` 停止、断言成功、有限等待 `endpoint.json` 消失、`daemon.lock` 排他锁释放与精确 PID 退出后再销毁临时目录；`Drop` 中增加异常兜底清理；覆盖全部 7 项 `daily_e3c` 与 `daily_resume_two_generations` | `daily_e3c::e3c_teardown_stops_resumed_daemon_and_releases_lock_before_cleanup` + 单跑 `e3c_offline_expired_precheck` + 全跑 7 项 `daily_e3c` 及 `daily_resume_two_generations`（3 秒后精确路径进程 `0`、隔离根内夹具目录残留 `0`） | **PASS** |

### 测试自身清理与外层隔离清理的边界区分

- **测试自身清理（夹具内确定性完成）**：由 `SyntheticParkHarness::stop_cleanly_for_teardown` / `stop_resumed_instance_strict` 在每个测试用例内对当前活实例（原实例或 `resume` 后新实例）执行精确 `stop --expect-instance <instance_id>`，断言命令成功并有限等待 `endpoint.json` 移除、`daemon.lock` 可排他获取及精确 PID 退出，再由 `TempDirGuard::drop` 完整删除所有夹具数据/工作区目录；上述验证在调用外层删除之前均实测 `LEFTOVER_IN_TMP_BEFORE_RMDIR=0`、`AFTER_3S_EXE_PROCS=0`。
- **外层隔离壳清理（仅移除空隔离根）**：测试脚本仅创建并最终移除外层空目录 `$tmp`（用作 `HOME`/`USERPROFILE`/`TEMP` 等环境变量根），**不执行**任何按进程名查杀、跨会话扫尾或对其他目录的操作。

---

## 5. 合成测试覆盖边界与未实际覆盖项声明（如实披露）

为避免过度宣称，以下边界在本轮合成验收中**未实际覆盖**：

1. **v13 升级夹具来源限制**：CLI 测试 `e3c_v13_upgrade_park_and_resume_upgrade_reissue_codex_and_antigravity` 与 `e3c_delivery_object_drift_upgrade_continuation_and_legacy_pending` 是先用当前二进制完成 v14 停机，再通过 `node:sqlite` 原位逆构为 v13（删除 `identity_reader_bindings`、`identity_open_by_expiry`、`credential_kind`、`schema_migrations(14)`，写回 `control_protocol_version='1.4'` 与 `PRAGMA user_version = 13`）并将 `parked-v1.json` 改名为 `parked-upgrade-v1.json`。**仓内自动化未构建或启动真实旧版 1.4/v13 二进制活服务执行 `daily park --for-upgrade --confirm`**（仅有 `upgrade_park_server_ok` 协议级单测与 1.5/v14 活服务拒停验证）。 独立复审另在仓外使用 `eb1c5a4` 构建旧版 CLI 和 Daemon，对首版候选验证了旧服务在线升级、33 条已撤销历史、60 秒自然过期及两套合成配置的升级后盲读。首轮修复后另以旧版停机交接验证未提升的 v1 pending 可安全核销。
2. **中断中间态构造方式限制**：在线/离线 `reissue-pending-v1.json` 与 `resume-pending-v1.json` 对账回归是通过直接驱动控制面 `Prepare`/`Commit`、维护子端 `__daily-resume-child` 帧协议及写入规范编码的 pending 文件来确定性复现各阶段中间态，**并未覆盖操作系统级突然掉电、内核缓存丢失或任意时刻 `SIGKILL` 注入**。
3. **跨平台与清理故障范围限制**：本轮全部实测仅在 Windows x86_64 执行；`old_slot_cleanup_failed` 的真实删槽 I/O 失败测试利用 Windows 文件共享模式（无 `FILE_SHARE_DELETE`）确定性构造。Linux x86_64、macOS ARM64、WSL2 互操作实机与三平台原生远端 CI 均为 `NOT RUN`。
4. **Desktop 与真实环境范围限制**：真实 Codex Desktop / Antigravity Desktop 人工验收、真实用户库、真实系统钥匙串（`OsKeyring`）及同库双端交付均为 `NOT RUN`。

---

## 6. 一次集中 Desktop 验收脚本（待另行授权后使用）

脚本路径：[`tests/e3c-desktop-prepare.mjs`](../tests/e3c-desktop-prepare.mjs)（仅操作显式 `--root` 指定的仓外私有隔离目录与 `file` 后端，不修改全局客户端配置，不访问系统钥匙串或真实库）：

```sh
# 1. 准备 Codex 与 Antigravity 两个独立合成夹具（须显式 --confirm）
node tests/e3c-desktop-prepare.mjs prepare --bin <path-to-mnemosyne> --root <private-out-of-repo-dir> --confirm

# 2. 按输出清单在两款 Desktop 中分别验证：
#    - 原工作区加载 MCP、拒绝一次读取调用、批准一次允许的读取调用
#    - 执行 daily reissue --confirm 后重载或新开会话，确认旧桥失效与新读可用
#    - 执行 daily park --confirm / daily resume --confirm（或过期后 --reissue --confirm）

# 3. 自动化核对夹具状态
node tests/e3c-desktop-prepare.mjs verify --bin <path-to-mnemosyne> --root <private-out-of-repo-dir>

# 4. 验收结束后完整停机并清场
node tests/e3c-desktop-prepare.mjs cleanup --bin <path-to-mnemosyne> --root <private-out-of-repo-dir> --confirm
```
