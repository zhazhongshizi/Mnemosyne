# Phase 1D/1E · 未决启动可信对账验收

2026-12-16，Windows 11 x64 10.0.26200，私有 NTFS，Rust 1.96.0，Node 24.22.2。**本批 Windows 合成 GO**。仅限单份交付、原 file 槽、隔离合成库。见[操作说明](phase-1de-e3b-b2-resume.md)。

独立分支 `codex/pending-reconcile`，基线 `7c162442fe00f440be11b480ada570a1f8a9eea4` 加本轮未提交变更。与候选 `dc9e941e2bcedb7f23bff58b3b5caeb33c864c7f` 的基线差异仅涉及工作流、规则、文档和两个测试夹具的路径规范化。未核验远端合并状态。受测 debug CLI SHA-256 为 `A76396F1DCB3EAD0AA32DD81872A4BA8C2F6A391AF9BE63831EEBF336DA3B96E`。

## 验收结果

A 表示原实例，B 表示候选，C 表示再次正常启动的实例。T、H、P 分别表示目标、停机交接和未决记录。进程夹具见 [daily_park.rs](../apps/mnemosyne/tests/support/daily_park.rs)，核账见 [e3b.mjs](../apps/mnemosyne/tests/support/e3b.mjs)。

| 项目 | 结果 | 观察与断言 |
| --- | --- | --- |
| P1 预备态 | PASS | 真实子进程停在 PREPARED，status 可观察。普通健康调用未获放行，对账返回 activation_unverified，目录快照不变。断管退出。 |
| P2 激活回执丢失 | PASS | 只发一次 ACTIVATE，放弃接收回执。配置锁释放后补完到 B，再查 no_pending。原读方能读、不能写，下一次正常停启到 C。 |
| P3 分步收尾 | PASS | 从 A+H+P、B+H+P、B+P 补齐，后两者 T 文件键不变。删 P 后重入只报 no_pending。PAL 在创建、写入、同步、替换前分别让同一继续条件失效。清理成功时复核入口，替换或多链接时保留并返回 PublishUnknown。部分提交后原快照校验失败。 |
| P4 离线核销 | PASS | ARM 前只删 P，保留 T/H 键与字节，迟到 ARM 无法启动，显式 resume 成功。用 Store 先读后核销再发新 P，旧快照两次复核均失败。实际子端在双锁内和 promote 前复核。已接管后退出不借旧 H。 |
| P5 竞争 | PASS | 配置锁占用返回 busy。屏障同步两个命令，恰好一个 running。旧 ARM 遇新 attempt 无法消费，原 resume 竞争回归通过。 |
| P6 端点和权限 | PASS | Bridge 对端验证请求 ID、候选、普通结果形状和超时。同内容、不同文件键且持活发布锁的替换在取密前、两跳间、健康后及每个提交边界阻断。两跳间替换只发第一跳。真实进程替换槽、原槽写错秘密、增加其他授权、撤权均保留档案。Storage 受控时钟覆盖过期。两种配置在资格采样后撤销项目授权，普通健康仍成功、项目读被拒。 |
| P7 不可信档案和输入 | PASS | 缺 H、伪造 P、孤儿临时物、重复参数、额外路径、环境令牌均拒绝。无 P 的运行和停机档案只读，全缺档报 profile_missing。校验固定 JSON 字段数、单行、大小和敏感哨兵。 |
| P8 本机合成 | PASS | Codex 在线丢回执收尾，Antigravity 离线核销后显式启动。两条独立链各在 B、C 按安装配置的 argv 启动实际 stdio 桥，核对项目、主体、checkpoint、引用记忆、修订、来源、全文搜索和拒绝越权。 |

## 核账与边界

每条链单独在 A 用限额写方生成记忆和 checkpoint 各一条，关闭许可并撤去写方。干净停机后只用 SQLite 只读打开核对过摘要的副本。A、B、C 账本恰为 1、2、3 次启动，无异常接管。七张业务表的行数和内容摘要保持一致。外键检查无异常。清场前复核原读方、授权、工作区、配置和凭据槽，B 拒绝 A 的管理令牌（401）。C 完成撤权验证、撤销凭据、移除交付、定向停机，最终无开放许可、有效凭据、授权、交付或令牌文件。

对账在线路径至多两次绑定管理请求和一次普通健康探针，离线分支无取密或网络操作。无启动、停机、激活或重试。以上由调用链、对端计数、真实进程与账本交叉核对。未给所有进程做系统级网络追踪。并发中的已读旧 P 用确定性 Store 顺序及真实迟到 ARM 分层验证。取消与超时共用继续条件，文件级注入覆盖各阶段，未在每个阶段向操作系统发送 Ctrl+C。仅锁内证实无迟到写、入口未变且临时物安全清场才允许 not_committed，否则报 outcome_unknown。端点与权限是本轮分时采样。

## 复现与自查

运行前使用仓外私有临时目录，隔离 HOME、USERPROFILE、LOCALAPPDATA、APPDATA、TMP、TEMP、CODEX_HOME，清除环境令牌，保留构建工具目录并启用 Cargo 离线模式。仅显式启用该过滤器下的本机合成用例。未访问实际钥匙串、真实数据库和现有客户端配置。

```text
cargo test --locked -p mnemosyne-cli --test cli_and_stdio_bridge daily -- --include-ignored --nocapture --test-threads=3
cargo test --locked -p mnemosyne-cli --bin mnemosyne daily::
cargo test --locked --lib -p mnemosyne-platform -p mnemosyne-bridge -p mnemosyne-daemon -p mnemosyne-storage -- resume reconcile control:: prepared_gate
cargo check --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
node --check apps/mnemosyne/tests/support/e3b.mjs
git diff --check
```

最终 18 个进程集成、7 个 CLI 单元、20 个 Bridge、2 个 Daemon、7 个 PAL、3 个 Storage，共 57 个测试通过，未重复计数。上述静态检查通过。开发中一次 CLI 编译遇到同步修改中的 Bridge 签名不一致，统一调用后复测通过。自查补上嵌套数组拒绝、临时对象身份不明优先报未知、子端取锁后复核和同内容端点替换验证。

最终本工作树运行中的 Mnemosyne 进程为 0，合成数据库、审计副本、配置和凭据均无残留。隔离用户目录仅余 Windows INetCache 的 container.dat，执行策略阻止递归移除该目录，已保留。

双 Desktop 实际加载和审批维持 PARTIAL。本次 Linux、macOS、远端 CI、完整工作区测试及真实试用均 NOT RUN。未提交、推送或合并。建议下一步先处理 B 已接管后退出且缺少新停机证据的场景，再衔接凭据生命周期、含撤销历史的 32 行上限和双交付共库。本批保持原 v1 档案、数据库与 MCP 协议，不开放长期使用。

2026-12-22 补记：上述受测补丁与本地提交 `81b19e5` 逐树一致。正常重启和对账共用驱动的增量复测见 [E.3b Windows 合成验收与回归](phase-1de-e3b-windows.md)。

## 2026-12-22 独立审查与修复

基线为本地 `81b19e5`。主线已合入 [#23](https://github.com/zhazhongshizi/Mnemosyne/pull/23)（`f868702`），与本批没有同文件改动。#23 的三平台结果不覆盖本批。

- 审查发现读取凭据后的异步调度和 HTTP 握手都可能留下发布对象变化的时间窗口。原实现中，阻塞取密任务唤醒调用者后换成同内容的新发布仍出现一次连接尝试。增加首跳复查，已绑定的两个管理请求和普通健康请求在握手完成后、派发前复核同一发布及截止。普通健康请求同时复核原凭据槽。未绑定请求沿用原路径语义，未加入重试。
- 新测试分别验证取密后换发布零连接、握手后换发布零 HTTP 字节、模拟凭据槽在握手期间失效时零 HTTP 字节。最后一项修复前对端能读到首字节。检查与操作仍非跨进程原子事务。
- B 接管后直接停止，分别保留 A+H+P、B+H+P 和 B+P。每种现场连续两次对账均返回退出码 3、offline_progressed、inspect，原文件对象和内容不变，显式 resume 仍拒绝启动。缺少 B 自己的可信停机交接，不自动核销或补造。
- Windows 短路径隔离合成验证通过。Bridge 库 23 项，CLI 集成 daily_reconcile、daily_resume、e3b_content_loop 共 9 项。最终增加凭据槽复查后定向复测 Bridge 健康边界、CLI 对账内容和并发前缀三项通过，不重复累计。cargo fmt、Bridge 与 CLI 全目标严格 Clippy、git diff --check 通过。初次沙箱运行受私有 DACL 限制，改用独立用户目录。独立静态增量复核通过。全工作区及跨平台 CI 待本批 PR，Desktop 延期，真实数据 NOT RUN。
