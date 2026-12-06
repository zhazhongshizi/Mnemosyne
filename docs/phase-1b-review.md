# Mnemosyne Phase 1B 独立安全与并发审查

**结论：Phase 1B 可作为可信本机的基础设施验证验收。Phase 1C 条件 Go，仅限负责人批准后使用合成数据；真实数据写入、恢复和 Purge 目前 No-Go。** 未发现已证实的 Critical 问题。此结论不是对未知运行时风险的排除，也不批准任何架构变更。

## 证据与边界

- GPT-6.2 Astra（高）审查 Windows 本地与 GitHub 同一提交 `e73099f8c0a76d87d223369def27cc3b7a7823bb`。阅读 PLAN、AGENTS、七份 ADR、Phase 1A/1B、security、compatibility，并对照源代码、现有测试、工作流和提交 `4f36d8f`、`ae6c04c`、`e73099f`。下列行号对应该快照。
- 独立核对 [Actions Run 47641314757](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47641314757)：Windows x64、Linux x64、macOS ARM64 原生矩阵及依赖审计全绿。矩阵包含 fmt、check、Clippy、锁定依赖的测试、协议探针和 Phase 1A 存储基准。未触发重跑；依赖审计和原生 CI 不等于应用安全验收。
- 本轮 Windows 本机独立临时构建目录中，以 `--offline --locked` 执行 `mnemosyne-storage` 的 `sqlite_validation::dedicated_worker_thread_executes_all_requests` 正常路径：退出码 0，1 项通过、9 项过滤。下列缺陷来自静态审查，不宣称经动态复现；未编写漏洞复现测试或运行针对性利用，未使用真实记忆数据。
- 既有 [Phase 1B 报告](phase-1b.md) 验证了 Windows 11 25H2 + Arch WSL2 默认 NAT/DrvFs 下，Python MCP 客户端启动 Windows 薄桥、协议往返、同实例 UUID 和正常 EOF；不是对所有 WSL 配置、原生 Linux 二进制、跨用户权限或官方客户端的证明。WSL 测试在缺少环境时提前返回（`apps/mnemosyne/tests/wsl2_interop.rs:89–97`）。

## 已确认的正确实现

- Daemon 默认仅监听 127.0.0.1；Host、Origin 与 Bearer 认证位于业务处理前。HTTP/1 有头部时限、连接上限，认证后有处理器并发与超时保护，MCP 请求体有上限（`crates/daemon/src/lib.rs:198–271, 445–481, 530–579`）。这些边界不应被解释成所有慢请求体或输出排水都有统一时限。
- 正常启动持有 OS 排他锁才接触数据库及发现文件，PID 只用于诊断；正常关停停止接收连接并尝试排水、移除端点、关闭存储和释放锁。CLI stop 已补等待锁释放（`crates/daemon/src/lib.rs:400–443, 622–639`；`apps/mnemosyne/src/main.rs:329–367`）。
- 自动凭据由系统随机源生成，Debug 脱敏，端点文件不含令牌。CLI 不把令牌放进 argv，薄桥直连本地 TCP、不走系统 HTTP 代理、无数据库依赖；普通 401 最多重新发现和取凭据一次；发送后结果不确定的 tools/call 不自动重放（`crates/platform/src/credentials.rs:24–117`；`crates/protocol/src/lib.rs:90–139`；`apps/mnemosyne/src/main.rs:283–300`；`crates/bridge/src/http_client.rs:44–131`；`crates/bridge/src/stdio_bridge.rs:557–614`）。
- 1B 只有 daemon_health 工具，明确报告项目 CRUD 尚未开放。实例 Bearer 是可信本机控制权，不是 Agent、管理员或项目的独立身份；同一 OS 用户能接触的资源不能靠此机制互相隔离（`crates/daemon/src/mcp_server.rs:21–41`；`crates/daemon/src/lib.rs:142–148, 495–517`）。

## 缺陷与修复建议

### Critical

未证实任何 Critical 项。

### High

1. **显式运行目录缺少数据目录隔离。** `crates/platform/src/paths.rs:64–103` 与 `crates/daemon/src/lib.rs:400–417, 520–522, 622–639`：数据目录锁不保护共用的显式运行目录。多实例配置共享该目录时，发现记录和文件凭据可能串扰，退出清理也可能影响另一实例。现有多数据库测试未覆盖这个配置。建议按稳定数据库身份划分运行子目录，或拒绝重叠；发布、发现、清理与 CLI 状态统一核对目标归属。
2. **凭据轮换、撤销、重启缺少一致的提交边界。** `crates/daemon/src/lib.rs:230–245, 285–345`；`crates/platform/src/credentials.rs:168–184, 218–245, 267–276`。持久写入、内存生效、端点发布不是同一串行过程；部分失败或并发可能令组件状态不一致。环境覆盖独立于服务；钥匙串删除错误未传播，不能将内存失效等同于持久撤销。建议串行化管理变更，在执行时核对代次，定义重启与部分失败恢复，分开报告内存状态和持久化结果，并明确旧凭据在途语义。
3. **stdio 限帧与在途请求没有完整硬上限。** `crates/bridge/src/stdio_bridge.rs:159–218, 220–324`。长度检查发生在整行读取后，有界队列也不等于已派生任务与积压输出有界；阻塞输出会拖慢事件循环。建议读取过程中强制字节预算，限制任务、在途 ID 和缓冲，在输出背压下仍能取消与退出，明确重复 ID 所有权。
4. **存储关停可能无进展或误报成功。** `crates/storage/src/worker.rs:318–348, 396–429`；`crates/daemon/src/lib.rs:624–639`。关闭依赖普通有界队列且部分关闭结果未传播；已有锁释放检查无法独立证明 WAL checkpoint 成功或退出有界。正常工作线程测试已通过，但不覆盖这些边界。建议独立关闭信号、有序停止接收与排空、保留 checkpoint/join 结果、避免析构无限阻塞。不要把 checkpoint 失败解释成已提交事务丢失。
5. **真实库恢复前缺少兼容性预检。** `crates/storage/src/backup.rs:188–220, 242–254`；`crates/storage/src/migration.rs:125–155`。恢复检查结构完整性与外键，但在覆盖当前库前未验证应用身份、允许的 schema 版本和迁移账本。既有损坏备份测试不覆盖结构完好但不兼容的备份。建议只读预检，必要时先在隔离副本迁移并验证，不兼容时原库保持不变。未开放恢复时不妨碍合成数据开发。

### Medium

- **权限检查与实际打开未绑定同一文件对象。** `crates/platform/src/fs_sec.rs:85–130, 137–217, 512–603`；`crates/platform/src/lock.rs:34–53`；`crates/platform/src/credentials.rs:331–343`。叶项拒绝符号链接/重解析点，不能据此证明所有祖先可信或消除 TOCTOU。Windows DACL 检查未建立完整的 owner、继承保护与 ACE 语义保证；Unix 检查有效 UID 和组/其他权限，不等于强制精确 0700/0600。改名发布原子性也不是跨文件系统的断电持久性承诺。建议以可信目录句柄打开并验证同一个对象；未完成前，真实数据只允许受管默认目录或验收过的目录。Windows FFI 看到 CloseHandle、LocalFree 的 RAII 和对齐说明，未证实内存越界或释放缺陷；资源释放正确不等于 ACL 语义完整。
- **取消、重握手、401 的业务语义未完全建立。** `crates/bridge/src/stdio_bridge.rs:273–324, 361–439, 600–652`；`crates/bridge/src/http_client.rs:81–131`；`crates/protocol/src/lib.rs:118–139`。本地取消可抑制回复，但不保证上游已停止、连接已回收或已提交事务撤销；握手缓存与实例关联还需收紧，端点元数据不是目标进程身份证明。建议按实例串行发布明确协商成功的状态，并用守卫管理连接任务。只允许业务前认证层产生可安全重读的 401；权限不足用 403。PostSend 中断、超时或取消均保留「结果未知」，不自动重放。
- **慢请求体、连接数、并发、响应排水是不同约束。** `crates/daemon/src/lib.rs:247–271, 513–579` 的 handler permit 与时限不是全链路证明。把管理和业务路由的体处理、取消、排水范围写进契约，并记录每条边界的运行证据。

### Low

- `crates/platform/src/credentials.rs:61–67, 279–328`；`crates/bridge/src/http_client.rs:85–103` 产生额外的字符串、缓冲和 header；固定数组擦除不保证副本全清。未观察到主动记录 Bearer；建议标记敏感 header，控制副本寿命，清理后台错误、路径和代理诊断的外露范围（`crates/daemon/src/lib.rs:274–315`；`crates/bridge/src/control.rs:128–154`）。
- Windows 后台启动的继承标志设置结果未检查（`crates/platform/src/process.rs:9–55`）；可以在明确允许的句柄列表设计中完善。尚，不构成已证实的令牌泄露。

## 尚未确认、可延期

- 未独立验证：自定义目录和挂载的完整 ACL/UID/reparse 语义、慢请求体和输出拥塞后的端到端释放、跨重启的凭据异常恢复、真实 Agent 的重握手及取消。不要把 CI 绿或本机正常用例写为这些场景通过。
- WSL 路径映射是转换，不是授权（`crates/platform/src/wsl.rs:65–206`）；宿主薄桥使用当前 Windows 用户权限，不另建安全边界。不要依赖某次 DrvFs 权限拒绝来保证跨 OS 不共写。生产部署禁止两个 OS 直接打开同一 WAL 库；见 [SQLite WAL 文档](https://www.sqlite.org/wal.html)。
- 可按发布目标延期：额外 WSL 发行版与网络模式、WSL 原生 Rust 构建、Tier 2、桌面 GUI 接入、桌面解锁钥匙串交互、签名、Hooks、向量与调度；仍标记 unknown，不能替代 Tier 1 既定要求。

## Phase 1C 准入条件

1. **基础设施先收口。** 隔离运行目录，定义可恢复的凭据生命周期，设作业及缓冲硬上限，报告真实关停状态。真实恢复前必须有兼容预检；未验收的自定义目录只用合成数据。
2. **权限先于业务。** 受控注册项目/工作区，由服务绑定和撤销凭据，按 `principal_id → project grant` 做授权。HTTP 与 stdio 使用同一授权逻辑。Agent 不获实例管理、轮换其他凭据或 Purge 权限；客户端自报 ID、cwd 及 WSL 路径都不能当授权事实。先验证不同主体和 A/B 项目隔离，再开放 CRUD。
3. **CRUD、CAS 与幂等必须原子。** 服务生成业务 ID；在同一事务比较 `expected_revision`，更新修订、索引、审计与幂等记录。按 ADR-004 区分项目、主体、操作与幂等键，记录请求摘要和保留期限；同键同参返回原结果，同键异参明确冲突。断连后由调用者显式查询或用同一键重试，不由传输层重放。证据来源与验证状态分开，Agent 自述不是验证。
4. **检索、归档、删除与 Purge。** trigram 与短词回退始终由服务限制在授权项目、有效状态和资源预算内。归档/软删保留历史但退出默认召回；Purge 仅由本机管理员确认，覆盖主表、修订、索引和内部副本，并保留不含正文的 tombstone。恢复旧备份可能带回旧内容，需明示且由管理员确认；不能承诺擦除外部备份或物理介质。
5. **发布证据。** 三平台原生 CI 持续通过。用明确版本的两个官方客户端，在已验证环境各开新会话，完成隔离项目内双向读写、重启恢复和授权闭环。分别记录系统、客户端、传输及结果；其余组合保留未验状态。

**最终建议：** 让负责人决定是否先以合成数据规划或验证 1C。不需要推翻 SQLite/FTS 选型，也不用提前做桌面 UI 或多 Agent 编排。上述门禁通过前不接真实数据。本次不修改生产代码、不提交、不推送、不进入 1C。

