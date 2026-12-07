# Mnemosyne：Phase 1B.1 最终增量复核

复核者：GPT-6.2 Astra High。范围仅为 `fd14b7a..5d0f8e89112ac5911ec1acb139a70fa06bd90c48` 四个提交，包含中间提交 `1e8d86a`。最终 SHA 与私有仓库 GitHub `main` 一致。对照实际 diff、相关测试源码、[加固记录](phase-1b-hardening.md)及 CI 日志，复用[上一轮独立审查](phase-1b-review.md)。没有重审仓库、重跑已有测试、改生产代码、提交、推送或进入 1C。

## A. macOS 备份恢复 — VERIFIED

- `crates/storage/src/backup.rs:216–235`：先检查备份文件本身，拒绝叶节点符号链接；SQLite 打开的是规范化路径，并保留 `SQLITE_OPEN_NOFOLLOW`。这修复了上轮 macOS 在真正进入兼容验证前报 SQLite 1550 的问题，不是靠放宽符号链接保护通过测试。
- 相容性预检、应用身份、schema、账本与完整性校验继续在复制前执行。现有用例仍断言不兼容输入与复制失败不改变当前库；最终 CI 三平台都实际执行并通过 `incompatible_restore_inputs_and_copy_failure_leave_live_data_untouched`。Linux/macOS 还执行了 `restore_allows_a_canonicalized_parent_alias_and_rejects_a_symlink_leaf`；不能把 Unix 专项说成 Windows 已跑。
- **DEFERRED**：规范化和按路径打开并不等于整条路径与同一个文件句柄绑定；M1b 和非默认挂载的 TOCTOU 不在本项结论内。

## B. 凭据撤销和后台停机 — VERIFIED

- 撤销不是以失效后的令牌再发一次 stop，而是由通过现有认证及代次检查的管理请求受理，失效令牌后让 Daemon 自己进入优雅关停。持久化删除或发布部分失败不会取消已受理的关停；部分失败仍对调用方可见。串行化与二次代次校验约束并发轮换及撤销；已授权在途请求走排水，撤销不能撤回已经提交的事务。再次启动生成新的实例身份和凭据，不恢复旧凭据。无新增未认证管理端点或 Agent 权限扩张。
- 关停覆盖监听停止和请求排水、Storage worker 关闭与 WAL checkpoint、join、写停机回执、最后释放数据目录锁。CLI 还要求同实例的停机回执，不只看锁变为可获取。三平台均运行实际 CLI/Daemon 子进程用例 `cli_revoke_shuts_down_checkpoints_and_allows_restart` 与 `cli_stop_and_revoke_require_the_shutdown_receipt_even_after_lock_release`，以及凭据错误分类、竞争代次、WAL 的现有测试。Windows 单独执行并通过子进程级的 `cli_partial_revoke_still_stops_and_replaces_the_old_credential_on_restart`；Linux/macOS 仅对部分失败有进程内覆盖，未宣称跑过同一个 Windows 专项或真机钥匙串故障。
- 相关代码与测试：`crates/daemon/src/lib.rs` 的认证、撤销和关闭路径，`apps/mnemosyne/src/main.rs` 的撤销与回执等待，`apps/mnemosyne/tests/cli_and_stdio_bridge.rs`、`crates/daemon/tests/daemon_security_and_lifecycle.rs` 和存储回归。

## C. 损坏端点恢复 — PARTIAL（窄边界，非阻塞）

- 正常恢复路径 **VERIFIED**：对应数据目录排他锁先于恢复，校验受保护的运行目录与数据目录归属，坏记录隔离留存而非直接删除。在用的本实例通过锁避免被接管；可辨认的身份不符及未知 schema 拒绝；共运行基址的不同实例有独立目录，仍存活邻居不受影响。三平台实际通过 `cli_start_recovers_unparseable_discovery_without_touching_neighbor`、`cli_concurrent_startup_race_forcible_kill_stale_endpoint_and_recovery` 和共根隔离测试。
- **PARTIAL**：`crates/platform/src/endpoint.rs:91–126` 能独立检查 `data_dir_id` 和 schema，但控制协议 major 的比较发生在完整记录成功反序列化之后。如果 major 可读且不兼容、记录同时有其他损坏，源码不能支持文档中“不兼容一律拒绝”的宽口径。现有 `apps/mnemosyne/tests/cli_and_stdio_bridge.rs:300–304` 的未知 schema 断言不覆盖该混合状态。此项是静态发现，未观察到触及邻居实例、丢失原记录或真实数据。可收窄文档表述或将可独立判断的 major 检查提前；不阻塞可信默认目录内的合成数据工作。

## D. Storage 单包构建 — VERIFIED

`crates/storage/Cargo.toml:13` 直接为 Tokio 声明所需的 `rt`，不再依赖其他工作区包统一 feature。`.github/workflows/native.yml:51` 各平台均实际运行 `cargo check --locked -p mnemosyne-storage`，不是拿 workspace check 替代。

## CI 证据

[最终 SHA 的 Run 47652103014](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47652103014) 完成且全绿。独立核对了作业步骤和测试名输出，没有触发重跑。

| 作业 | 状态 |
|---|---|
| [Windows x86_64 MSVC](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47652103014/job/146090273055) | VERIFIED：单包构建、workspace tests、协议探针、存储基准 |
| [Linux x86_64 GNU](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47652103014/job/146090272992) | VERIFIED：同上，另有 Unix 链接用例 |
| [macOS ARM64](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47652103014/job/146090273098) | VERIFIED：同上，且上次失败的原生恢复回归已过 |
| [Audit](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47652103014/job/146090272735) | VERIFIED：cargo-deny 与 cargo-audit |

## 阶段决定

- **1B.1：通过本轮限定范围验收，可收尾。** 没有发现需要在合成数据 1C 前强制修复的实质性阻塞项。本轮没有新的 FAILED；C 的窄边界保留 PARTIAL，不扩大审查范围。
- **1C 合成数据开发：CONDITIONAL GO。** 负责人批准后，仅用合成数据和可信受管目录；不要把当前实例级管理凭据交给普通 Agent，也不要接真实记忆。本次不启动 1C。
- **真实数据接入：NO-GO。** 剩余门禁：管理凭据与 Agent 凭据独立；服务端按主体和项目授权并验隔离；原子修订、幂等及未知提交结果恢复；删除/Purge/备份恢复语义与回归；受信路径边界与存储恢复证据。M1b、真实客户端取消/副作用、断电及非默认平台环境保持 **DEFERRED**，本次绿灯不覆盖这些能力。

