# Phase 1E · 安全验收与自举准备（开发中）

本轮基线 `962bcb2382c7af498bb11ab8426be2aaf4978f0e`。风险与历史证据见[登记](phase-1e-risk-register.md)。这些证据仅用新建的合成库和凭据。Phase 1E 未验收、未合并。真实记忆、既有快照、线上恢复和真实自举继续 **NO-GO**。

## E1 已验证的有限合成流程

在 Linux x86_64 云端、原生 ext4 隔离锚点、Rust/Cargo 1.96.0，用当前源码和锁定依赖执行：

```sh
bash tests/native-ext4-recovery.sh <绝对路径的隔离-ext4-锚点>
```

脚本只接受显式目录路径；从同一源码树用 Cargo 构建 Storage 测试产物，按 Cargo 的 JSON 构建产物记录取出唯一匹配的测试二进制，再运行 Platform 的专用原生测试。只在锚点下创建随机合成夹具目录，并检查原生 Linux 内核报告的挂载类型和已打开文件描述符对应的挂载 ID。锚点与夹具不能指向真实应用数据；测试不扫描、读取、启动或修改既有真实数据库。若缺缓存，先按仓库原流程准备锁定的依赖；若挂载不支持，保留 NOT RUN，不能改用模拟替代。

- 两个独立合成项目生成保留内容、手动 checkpoint 引用、另一项目的已清除记忆、旧权限和凭据。关闭 Storage 后核对没有遗留 WAL/SHM/listed journal；精确摘要封存，模拟丢失的只有测试造出的活动文件。原始封存件字节不变。
- Storage 子进程校验封存摘要，生成隔离候选；候选事务将代次和权限前推、重建 FTS、保留有界无正文结果及防重放状态。
- 两次实际 Linux 子进程退出均释放同一把本机 OS 排他锁（不展开析构）：先持锁持久化 pending 后退出（77），再由另一个进程同目录发布候选并同步、尚未写 Open 即退出（78）。两次重启均先看到 pending，夹具仍拒绝启动，即使后一个窗口已出现健康的新活动文件。在切换前的候选与切换后的活动文件都用绑定确切 SHA 的只读 SQLite 检查实际准备收据、操作 ID、代次及安全时间下界；两份证据一致才完成见证。随后 Storage 子进程重新打开，验证保留内容、checkpoint、旧凭据、grant、废弃代次及仍在窗口的旧请求均未错误生效。
- Purge 的独立合成回归验证：恢复的无正文结果随修订清除，仍有效的作用域 HMAC 在同一事务内保留并从清除时计算防重放期限。越过旧恢复窗口后，保留期内仍拒绝该旧键。旧请求从未被实际执行或变成新写入。
- 本轮本机结果：完整 ext4 子进程夹具 **PASS**；独立的 ext4 同锁和状态机探针 **PASS**；受影响两包 Clippy（`--offline --locked --all-targets -- -D warnings`）与对应 Rustfmt **PASS**。三平台编译、常规回归和依赖审计以各固定提交的 CI 核对为准，不能替代专用 ext4 证据。

## 仍不具备的能力

夹具中的待处理拒绝不是 `RunningDaemon::start` 的实际启动门禁，分支没有真实恢复入口。Linux ext4 结论仅限该定义明确的原生夹具；实际文件系统掉电、宿主 VFS 与祖先路径端到端绑定、生产时钟来源、受审管理权限与单例启动连接、Windows/macOS/WSL2 恢复仍 NOT RUN / 未启用。合成子进程退出不等同模拟 I/O 故障、虚拟机断电或真实物理断电。

剩余 E2/E3/E4 见[风险登记](phase-1e-risk-register.md)。Phase 1D 延期的厂商模型项目未重跑。

### 实际启动的临时拒绝门禁

当前版本在 Daemon 持有对应排他锁后、处理端点及建立 SQLite worker 前，识别本机恢复见证或 SQLite 文件中的受管应用标记。存在任一信号即拒绝走普通启动，StorageWorker 独立拒绝直接打开受管标记库；通用备份恢复仍只接受合成验证库。持久标记用于区分格式，不单独证明安装身份，也不宣告恢复支持。

故障路径通过 Linux x86_64 / Rust 1.96.0 的 `cargo test --offline --locked -p mnemosyne-daemon --test managed_startup_boundary`：无见证的测试受管库搬移后仍安全拒绝，原 DB 字节不变、不产生新 SQLite sidecar；单独见证既无法让 Daemon 新建数据库、端点或凭据，也无法让直接 StorageWorker 从已知 Daemon 库路径创建新库；普通未受管 Daemon 启停重开不受影响。当前尚无真实受管入组或打开流程。未来只允许新建隔离合成目录，安装 UUID 须同时绑定 SQLite 与独立见证，并核验稳定管理员、读出的时间下界和代次。旧版本可能在拒绝陌生 application ID 之前尝试打开 SQLite/WAL，不能在受管路径使用旧程序或其他执行器；不声称对已安装旧版本可补上门禁。若受管标记、目录见证及其他可信状态同时毁损，不能仅靠现存路径认出是哪次安装。

### E2 操作说明

工作区正常搬移后的管理查找/登记由当前 HTTP 控制层返回通用 409。管理员需保存原工作区 ID，确认确实搬移后，用原 ID 显式解绑，再把新路径绑定到预期项目；不依路径或新目录推断权限。对已搬移的同一对象不自动改库，也不允许另一项目覆盖原登记。此次证据来自 Linux 原生目录搬移、PAL 规范化与 Storage 契约回归；实际 HTTP/CLI 演练、Windows 联接和 WSL 映射实机及完整路径 TOCTOU 仍 NOT RUN。
拒绝可能仍会创建普通目录或更新锁诊断；不承诺完全零文件系统写入。官方备份文件输出仍须在未来启用受管流程前清点并禁用写入受管命名空间。

[E1 运行入口未决设计](phase-1e-recovery-decision.md) · [E4 合成自举筹备](phase-1e-synthetic-bootstrap.md)

在目录存在受管见证时，直接 StorageWorker 对 `mnemosyne.db` 的常见 ASCII 大小写形式同样先拒绝；Linux 合成普通拼写变体未创建文件。此范围不等于全部文件系统别名或 VFS 同对象保护，实际受管启动按负责人已批准的 A 继续关闭。

**E4 模型无关合成协议演练 PASS**。从当前源码构建实际 CLI，以 `--rehearse-1e` 执行明确手动 checkpoint 交接、独立观察和隔离清理；模型调用 0。不报告人均节省人工或用量，未涉及正式客户端、真实自举或任何恢复。复现命令、操作计数和界限见[演练记录](phase-1e-synthetic-bootstrap.md)。

### E3 · 合成 Purge 提交后进程中断

Linux x86_64 / Rust 1.96.0：`cargo test --offline --locked -p mnemosyne-storage --test crash_recovery committed_purge_remains_reconcilable_after_process_exit -- --exact` PASS。在独立合成子进程内，正常 SQLite 只读快照使已提交 Purge 的 WAL TRUNCATE 返回 BUSY，随后进程在保持两个句柄且未返回业务结果的情况下直接退出。父进程重开前确认 WAL 有未截断帧；重开后，墓碑只读核对、删除后的正文/修订/索引/回执缺失、唯一 Purge 审计、旧键拒绝、同项目对照记忆及再次截断均得到验证，没有重做 Purge。该测试补充已验收的优雅停机版本，不代表物理断电、文件系统故障、HTTP/客户端实际丢回执、其他原生平台、真实快照恢复或设备擦除。
