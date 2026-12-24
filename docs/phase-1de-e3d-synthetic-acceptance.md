# Mnemosyne · Phase 1D/1E E.3d 合成验收记录

> 基线 `012b6da2364c7a2e1af658637124210ebae3ee7d`（#25）。[ADR-012](adr/012-shared-readers.md) 为 Proposed。2026-12-24，验收时使用 codex/e3d-app 分支的提交前工作副本。冻结测试覆盖本机合成环境，下表保留未验证的组合。

## 环境和证据

Windows x86_64 本机，仓外私有临时根，隔离 HOME、USERPROFILE、LOCALAPPDATA、APPDATA、XDG_DATA_HOME、CODEX_HOME、TEMP/TMP，禁用环境管理令牌。仅原生 Git、`file`、离线锁定依赖和合成数据。双桥进程复测使用 Node 24。一个实例、一个工作区、一个项目，另有未授权诱饵项目。用于生成记忆和检查点的夹具写方在读者验收前关闭许可、撤权撤证。

- **冻结候选 PASS**。Rust 1.96.0，Node 24.22.2。按路径升序对 apps 和 crates 改动的 36 份文件依次拼接 UTF-8 仓库相对路径、零字节及文件 SHA-256 原始摘要，整体 SHA-256 为 `13ce962f68c13b1aac467eb15723adabbddbd3dde88de897290e2dcbca3aa0b2`。摘要含工作树行尾，不含文档。下列日志位于本机未跟踪的 `.local/`。
- `suite-frozen-1556.txt` 记录全仓 fmt、工作区及 Storage all-targets check、全仓全目标 Clippy（拒绝警告）、两个驱动语法和 Node 探针通过。`probe-frozen-1556.log` 确认两个协议客户端连接同一实例，认证、Host、Origin、方法和大小检查通过。
- `workspace-frozen-1556.log` 汇总 **288 通过、0 失败、8 忽略**。含管理控制 4 项、交付模块 11 项。用同一构建显式运行双端 **11/11**（`dual-frozen-1556.log` 和 `rotations-frozen-1556.log`）及单端旧内容链 **2/2**（`e3b-frozen-1556.log`）。覆盖其中四项忽略测试，其余为旧 v12 二进制、原生凭据存储及子进程入口。计数有重叠，不相加。运行前后 CLI 与测试程序哈希未变化。冻结轮两个私有根清空，未遗留测试进程。
- **失败与复核**。早期一次激活前 `binding_changed` 保留 pending，根因未确定。两端 Git 只读检查改为共用原截止时间并行执行，此后长链通过。另一次测试把扣除 5 秒时钟容差的余量当成实际到期时间，在模糊期得到 blocked。改为等待实际期限后仍严格断言 expired，没有放宽产品时钟。冻结轮一次通过。未模拟真实断电。
- **外部验收 NOT RUN**。未运行远端 CI、其他 OS 实机、真实官方客户端、系统钥匙串、电脑重启或真实用户数据。验收期间未提交、推送、合并或发布。

## A1–A14

短链指 [`shared_root_concurrent_blind_read_and_reissue`](../apps/mnemosyne/tests/support/daily_e3d.rs)，长链指同文件显式忽略的 `two_readers_across_boots_and_revoke`。两者共用[双桥驱动](../apps/mnemosyne/tests/support/e3d.mjs)和[停机核账夹具](../apps/mnemosyne/tests/support/e3b.mjs)。额外场景见 [`daily_e3d_extra`](../apps/mnemosyne/tests/support/daily_e3d_extra.rs)。存储与控制测试见[读方事务](../crates/storage/src/write_guard/reader_tests.rs)与[管理路由](../crates/daemon/tests/reader_lifecycle_control.rs)。

| ID | 已验证 PASS（Windows 合成） | 剩余未验 NOT RUN |
| --- | --- | --- |
| A1 | 短链和长链两种顺序，预览不改文件，v1 转 v2、同库同实例、独立主体、Agent、session 和槽。旧单端出现额外活证时拒绝，存储回滚测试通过。 | 重复、第三端、写方、仓外导出、已有用户配置逐项经添加命令拒绝且无部分授权。 |
| A2 | 两份受管 argv 启动独立 stdio，分别发现唯一项目。六工具核对检查点与引用、正文、修订、原作者、来源和验证状态、检索、列表、历史及双端摘要。 | 本项合成主路径已覆盖。 |
| A3 | 两桥初始化后并发发出同编号请求，比较各自身份和内容。第二桥退出后第一桥继续读，重载目标可盲读。两种首端顺序均运行。 | 多轮在途重叠的独立服务端时序证据。 |
| A4 | 真实桥拒绝互换 selector 和去除标记，模块拒绝换槽。双桥跨项目、写检查、写入及检查点被拒，保留原业务行。管理门与 PREPARED 回归通过。缺失或降版收据时拒绝同目录 v2 的旧桥并保留无关 v1。 | 两端分别对 HTTP 伪造身份、管理调用、错配角色及认证和授权失败的完整组合。 |
| A5 | 长链撤去第二端 grant 后原桥拒读，对端继续。存储 `group_c` 验证限域与不复活，版本化移除拒绝追删重授权限。 | 双桥分别执行撤证、升权、增授、重授和解绑共同工作区的完整进程链。 |
| A6 | 短链在目标换证时保持对端已连桥读取。`alternating_reissues_cross_history_limit_for_both_readers` 两端各 33 次，对端槽、文件、子收据保持，目标旧槽清除、旧证撤销，复查 grant 与内容。 | 双端换证并发与撤权竞争的故障注入。 |
| A7 | 长链两种顺序各跨三代，原库对象、配置和槽持续，管理槽更新，停机核对启动记录、七张业务表及身份摘要。单端丢 ACK、停机异常回归通过。 | 双端分别注入停机失败、丢 ACK、残 WAL 及旧管理员认证重放。 |
| A8 | `all_expired_preserves_handoff_then_recovers_one_at_a_time` 在持锁静止合成库内移动两张证的签发和到期时间。全过期普通恢复无改动，指定离线换证后部分启动，另一端在线换证，核对无额外 boot。存储受控时钟覆盖模糊与到期。 | 双端进程从预检到激活跨到期点、回拨、7 天及授权截止边界。 |
| A9 | `plugin_drift_is_local_across_resume_and_does_not_revoke` 覆盖清单缺失和同内容换对象，故障端拒绝、健康端跨启动读取、不覆盖或撤证。模块覆盖槽和收据冲突。 | 双端共同根、Git 排除、大小写、链接、权限及槽漂移跨代负例全组合。 |
| A10 | 长链分别移除一端，保留单成员后停启、重入组及新身份。模块保留漂移文件。存储移除拒绝错误版本与重授后的旧请求。 | 移除响应丢失、冲突槽、已连接目标桥和对账的组合。 |
| A11 | `e3d_credential_set_exactness_atomic_add_and_versioned_remove` 覆盖 0–3 候选、错主体、同主体第三张及部分签发。`group_a` 回归历史计数、分页、未决和 cleaned。复测 v2 查询在 0、1、31、32、33、128、10000 条历史下均用 `identity_open_by_expiry`，各 821 个 SQLite VM 步。 | v2 专项 128 条未决上限的独立边界断言。历史行数与未决数分开计。 |
| A12 | [启动回归](../apps/mnemosyne/tests/support/daily_park.rs) 的单端前缀、竞争、断管与离线已推进，及服务 PREPARED 门通过。[双端恢复](../apps/mnemosyne/tests/support/daily_e3d_recovery.rs) 复现 ACTIVATE 丢回执，一端到期仍能由有效原入选者证明已激活，全部失效保留 pending。 | 所有前缀与迟到 ARM、替换发布、并发对账的交叉组合。 |
| A13 | 模块重载计划、首端转换和插件文件中断。管理路由拒绝错 selector、乱序成员、重复添加提交、已提交清理及未提交清理后的迟到移除。单端换证中断回归通过。真实 CLI 验证转换时到期仅收尾，错配计划不落盘，加端首文件、移除冲突、在线和离线换证清槽失败、双意图与操作号错配，重复对账无额外副作用。管理门内复验拒绝变更证明和 Prepare 后的主体历史竞争，未新增日志或槽。 | 每个签发日志和事务边界的进程终止。暂存对象创建后、对象键持久化前中断时保留未知对象，需检查现场。 |
| A14 | [单端回归](../apps/mnemosyne/tests/support/daily_e3c.rs) 七项、[checked restart](../apps/mnemosyne/tests/support/checked_start.rs) 和 E.2 回归。`legacy_second_install_conflicts_and_low_level_edits_cannot_bypass_v2` 验证新版低层 apply/remove 均拒绝 v2 且快照不变。 | 实际旧 CLI 对 v2 的 apply/remove/remember/park，以及新 CLI 探测旧服务无副作用。 |

## 复测与收尾

以下为按[开发规范](development.md)配置好私有隔离环境后的复测入口。长链需 Node 24。

```text
cargo fmt --all -- --check
cargo check --workspace --all-targets --offline --locked
cargo check -p mnemosyne-storage --all-targets --offline --locked
cargo clippy --workspace --all-targets --offline --locked -- -D warnings
cargo test --workspace --offline --locked -- --test-threads=2
cargo test --offline --locked -p mnemosyne-cli --bin mnemosyne workspace_config::
cargo test --offline --locked -p mnemosyne-storage e3d_credential_set_exactness_atomic_add_and_versioned_remove
cargo test --offline --locked -p mnemosyne-daemon --test reader_lifecycle_control
cargo test --offline --locked -p mnemosyne-cli --test cli_and_stdio_bridge daily_e3d -- --include-ignored --test-threads=1
cargo test --offline --locked -p mnemosyne-cli --test cli_and_stdio_bridge -- --ignored --test-threads=1 daily_park::daily_reconcile_content daily_park::e3b_content_loop
node tests/probe.mjs
```

仅在干净停机、核对摘要后对静止副本只读核账，分开记录外键、业务表、授权、日志、对象和启动次数。标清模拟断点与真实进程。最终核对精确实例、两桥退出、端点消失、锁释放、许可、活证、槽及夹具残留。遇到失败保留脱敏证据，不按进程名清理。

**历史观察**。PR #25 的 [Linux 运行](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51302250661) 曾单次出现 `checked_restart_metadata_is_fail_closed` 失败，单独重跑 Linux 通过，根因未定。该历史结果不计入 E.3d。再次出现时保留首次失败、环境和时序证据，不弱化断言或引入自动重试。
