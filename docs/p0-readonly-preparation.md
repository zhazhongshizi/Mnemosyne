# P0 · 双端真实项目只读日用准备（本地集成）

**准备增量 GO；真实项目试用 NO-GO；正式日用 NO-GO。** 截至 2026-12-26，能证明的是历史文件头静态识别、合成业务记录迁移和普通原生凭据的双桥读。三者不能拼成受管双 Desktop 的真实准入。Phase 1D/1E 仍 PARTIAL；恢复决策 A 不变。

## 证据和缺口

| 问题 | 本轮核实 | 仍缺 |
|---|---|---|
| 以前的库能否直接用？ | [历史库准备](p0-historical-preparation.md)：无启动、无 SQLite 打开，只在已有私有目录、正确停机实例、排它锁、严格目录和对象核对通过后读 100 字节文件头。另在独立文件夹具调用真实 Rust 迁移器，验证 v12→13→14 业务投影、外键、失败/回滚及已有状态不重复迁移。 | 文件头不是完整性、项目绑定、迁移账本或准入证明；历史 v12 与无受管交接的 v13 没有可直接使用的首次升级/注册流程。 |
| Windows 原生凭据能否让两端独立读？ | [原生合成探针](p0-native-readonly-probe.md)：同库同根，两个普通原生身份各只能读该项目，一端换证、撤权不影响另一端。2 次停启、七张业务表不变。 | 这是 stdio + 普通证。v1 第二份安装会因同库单收据被拒；采用已生成的另一端参数直连不等于双受管安装。ADR-011/012 的受管双读者仍仅 file，不能改参数冒充 native。 |
| 每天要重新安装吗？ | 合成中已安装的一端，同一工作区保留原配置，在第二次启动后仍能读；重签普通证需更新 selector。既有 file 双 Desktop 人工验收继续有效，不重复。 | 需原生双端日常配置与到期换证交付、自然跨日、最后一端可核对退出。不能把单端复用、瞬时重启或受管 file 的自动更新推广到原生。 |

**独立审查。** Neon 的路线建议方向合理，有条件通过作为准备任务，并不构成试用放行。Architect 与 Reviewer 核对本机已合并实现和 Neon 未推送文档，保留 E.3d file 双端实测，未重复开发 E.3c/E.3d。A（`efd6308`）限静态头观察/合成迁移 GO。B（`25e00cc`）曾因超时后异常收尾可能再次派发 stop 得到 CONDITIONAL GO；`55b4981` 修复未知结果不重放，2 项定向 mock 证明后独立复审 GO。Windows 原生实测在原 B，不假称修补后重跑。A+B 在本地准备分支合并，产品集成对象 `b3ae786`；不动 main，不推送，不调用远端 CI。

## 进入真实试用前的最短路线

1. **先定一个小合同，不再重做已证明部分。** 受管原生服务端、存储事务、受管桥和工作区收据必须绑定同一 backend/项目/主体/精确槽；定义原生槽证据和能力识别，不能用文件对象号或控制版本号代替。使用不可重复 selector、持久签发意图与 DB 原子状态变更；先撤权，再核实归属收尾。Windows 的同名写/删除不是比较后原子删除；无法确定是否替换或不接受同账户威胁模型时，保留待清理状态，禁止盲删。保护层、期限、幂等、权限不放宽。
2. **明确“结束使用”而非“暂停”。** 最后一位退出要有独立终态，分别证明数据库已撤、槽已清、受管文件已清、服务已停；不能把空 roster 当可运行实例。对丢回执和替换补少量合成用例，再做隔离 Windows 双 Desktop 自然跨日验收。机外原生与官方客户端未测项独立记账。
3. **历史数据另走一次授权。** 指定候选库、工作区和已知停机实例，拟定静止原件、校验备份、预计 v12/13→14 管理信息变化、失败保留与最终退出的维护流程。验证迁移账本、完整性、绑定、授权、未决状态和业务摘要；不把副本顶替原库，不伪造停机交接。负责人分别决定是否允许指定对象盘点、是否允许升级与两家客户端可见范围。未批准前不运行真实服务、不读库。

负责人**现在不用操作电脑**。复习完可先决定是否交付本地准备分支，以及是否认可新受管原生安全合同的取舍；真实试用留待上述边界和独立验收通过后单独批准。P1–P4 均不在本轮。

## 本地集成验证（Windows / b3ae786）

全程 Cargo offline、locked；不触发远端 CI。以下均 PASS：

- `cargo fmt --all -- --check`；`cargo check --workspace --locked`；`cargo clippy --workspace --all-targets --locked -- -D warnings`。
- `cargo test --locked -p mnemosyne-storage --test p0_legacy`（3 项）和 `cargo test --locked -p mnemosyne-cli --test legacy_header`（1 项黑盒 CLI、多种拒绝分支）。
- CLI/stdio 原路径：`cargo test --locked -p mnemosyne-cli --test cli_and_stdio_bridge shared_root_concurrent_blind_read_and_reissue`（1 项，16.81 秒）；同一 target 下 `e3c_v13_upgrade_park_and_resume_upgrade_reissue_codex_and_antigravity`（1 项，31.12 秒，分别起于两个不同单端配置）。均为隔离 file 合成，不是原生双受管试用。
- `python tests/p0_native_stop_test.py`（2 项未知结果不重放）。Windows 原生双普通身份全程证据复用 B，不在集成后无意义重跑。
- 新报告的相对链接核对通过。检查 P0 差异未发现本机绝对路径、实际 selector、明文 bearer 或私人日志；无真实数据或凭据归档。本地未验证 macOS/Linux 本批原生运行及两个官方 Desktop 的原生 P0 路径。


## PR #27 macOS 首轮 CI 诊断补充

- CI Run [51935897476](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51935897476) 的 macOS Job [160575234308](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51935897476/job/160575234308) 已取得 runner，fmt/check/Clippy 通过；workspace test 于 10:49:20 UTC 报既有 `checked_start_race_has_one_announced_winner_and_never_adopts_it` 运行超过 60 秒，其他测试继续通过至 10:49:47，11:04:28 取消。不是纯 runner 容量，亦不能确定原挂起的具体栈、文件描述符或进程状态。
- 该测试在四个 launcher 的 `Command::output()` 全部等待管道 EOF 后才执行精确停机；固定 Rust 1.96.0（ac68faa20）的 [Unix pipe 实现](https://github.com/rust-lang/rust/blob/ac68faa20/library/std/src/sys/pipe/unix.rs) 中，Darwin 的 pipe 与 CLOEXEC 标记非原子，可能在并发 spawn 时使长期守护进程留存另一 launcher 的捕获端，构成可信的等待环，但旧 CI 无法证明这一机制就是唯一根因。
- 修复仅改变该竞态测试的捕获和清场：四个 launcher 全部启动后再收集，各自独占普通文件、64 KiB 上限，进程退出后读取，不等待 pipe EOF；测试总收集截止 10 秒，原 5 秒产品期限不变。严格核对唯一公告、唯一成功 ready、其余退出码 1 且不返回实例；失败路径中的新合成夹具 endpoint 只用于一次精确清场，绝不充当公告；未确认清场时保留夹具。未修改生产启动路径、无弱化断言或删除测试。
- Windows 本机 `cargo test --locked -p mnemosyne-cli --test cli_and_stdio_bridge checked_start:: -- --nocapture` 10/10 PASS（4.61 秒），包含新保留输出句柄/实际停滞子进程定向测试；`cargo fmt --all -- --check` 和 `cargo clippy --locked -p mnemosyne-cli --test cli_and_stdio_bridge -- -D warnings` PASS。实际 macOS 待后续同 PR 正常 CI 验证；Windows 结果不等同 macOS 复现或修复已证实。


- PR #27 后续 Run [51940033092](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51940033092) 的 macOS [160588266851](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51940033092/job/160588266851) 原竞态用例已通过，CLI/stdio 85 PASS、5 ignored 完成。之后 P0 新增的 `legacy_header` CLI 测试在预期 exit 3 时得到 exit 1（`unsafe_root`）。生产 `managed_key` 在 canonicalize 前拒绝符号链接祖先；原测试直接沿用 OS 临时目录路径，macOS 的 /var 别名为高可信候选，实际 TMPDIR 未记录，不能断言唯一根因。本次仅将新建的私有合成根 canonicalize，并增加 Unix 分别对数据根/运行根使用链接祖先的明确拒绝和文件不变断言；生产门禁不变。Windows `legacy_header` 1/1 PASS（0.58 秒），fmt 和定向 Clippy PASS；新增 Unix 负例与 macOS 修复效果待同 PR 正常 CI。
