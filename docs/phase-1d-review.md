# Phase 1D 第一批独立复核：官方客户端共享工作记忆

**决定（2026-12-07 UTC）：PARTIAL。允许在隔离合成夹具继续 1D；不批准整阶段验收、合并 main 或进入 1E。真实数据、旧快照及线上恢复继续 NO-GO。** 原生协议/业务测试和依赖审计有可独立核验的执行记录。Windows 双官方 CLI 的开发者实测有明确版本、工具和持久化结果，探针设计也能区分真正交接和提示词复述；可审材料尚不能独立坐实全部工具轨迹。两个 Windows Desktop App 未验，不能用 CLI 或窗口启动顶替。本报告未发现足以从本增量确认的生产凭据泄漏或服务端越权；这不等于全面安全保证。

## 冻结范围与证据等级

- 基线 `main=caaac3b31e3e355a07a8bb7c3bd08d6c4b0c4e68`；复核分支 `codex/phase-1d-client-integration`，冻结头 [accaa0d7cad19e4c70a2a99632ebcc151ce49821](https://github.com/zhazhongshizi/Mnemosyne/commit/accaa0d7cad19e4c70a2a99632ebcc151ce49821)。[三提交增量](https://github.com/zhazhongshizi/Mnemosyne/compare/caaac3b31e3e355a07a8bb7c3bd08d6c4b0c4e68...accaa0d7cad19e4c70a2a99632ebcc151ce49821)：13 个文件；新增客户端模板、探针、手册，调整 CI、兼容矩阵与 WSL2 测试清单，未变更业务 Rust 实现、数据库 schema 或依赖锁。
- 核对 [运行 47808956815](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815) 作业步骤和原始日志。四个作业 **实际 checkout 均是 `3d274382b703bc14e2ba92afbe9b700d716ff187`，不是冻结头**。[其后差异](https://github.com/zhazhongshizi/Mnemosyne/compare/3d274382b703bc14e2ba92afbe9b700d716ff187...accaa0d7cad19e4c70a2a99632ebcc151ce49821) 仅 `docs/phase-1d.md`（+4/-1）。下文代码行号按冻结头；`smoke` 指 [plugins/phase-1d-smoke.mjs](https://github.com/zhazhongshizi/Mnemosyne/blob/accaa0d7cad19e4c70a2a99632ebcc151ce49821/plugins/phase-1d-smoke.mjs)。
- 依据：`AGENTS.md`、`PLAN.md` §11.2/1D 准入、ADR-002/004/005/006、身份与 stdio 相关源代码、变更文件、[开发者报告](phase-1d.md) 及 [兼容矩阵](compatibility.md)。仅复核增量，不重复签发 1C.3。独立检查在云端进行；未接入 Windows、读取厂商私有会话或认证资料、使用模型额度、改动运行配置或运行攻击复现。
- **PASS** = 有可复核的执行证据，或明确注明仅静态结论；**PARTIAL** = 仅一层、开发者记录或覆盖不完整；**NOT RUN** = 该组合/行为未经实测。该 Run 的 artifacts 列表为空；其三端 smoke 命令均只传 `--mnemosyne`，没有 `--models`、`--official-edges` 或桌面测试。缺少独立可读的模型执行回执，不代表开发者没跑。

## 哪些能力已经证明

| 项目 | 独立判断 | 最直接的证据及其边界 |
|---|---|---|
| CI 与审计 | **PASS** | [Windows x86_64 146594107396](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815/job/146594107396)、[Linux x86_64 146594107378](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815/job/146594107378)、[macOS ARM64 146594107650](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815/job/146594107650)：原生 host、fmt、locked check、Storage 单包、Clippy、workspace test、Wire、合成业务 stdio、基准均成功；Rust 测试计数分别 81/80/80。三份日志均有业务 smoke 的 PASS。[审计 146594106957](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815/job/146594106957) 的 cargo-deny、cargo-audit 成功。Windows 的 WSL2 测试无发行版会提前返回（`apps/mnemosyne/tests/wsl2_interop.rs:90–96`），单个“ok”不等于该 runner 有真实 WSL2；本机 WSL2 实测是执行者记录。 |
| 传输、凭据与项目权限 | **PASS（模板静态＋合成 Wire）** | 两套配置都只传绝对二进制/目录及独立选择器，无 Bearer、管理密钥、厂商会话复制或 shell 字符串。`apps/mnemosyne/src/main.rs:113–124,252–272` 明确区分 Agent 与 admin；`crates/bridge/src/stdio_bridge.rs:193–195,239–242,394–403` 走 stdio JSON-RPC，Agent 读取自己的受保护凭据，不回退管理员。smoke:176–216,245–254,597–631 实测不同 principal/Agent/session、A 授权即使 cwd 在 B 仍有效、请求 B 拒绝、A 只读拒写、Purge 不暴露、撤 grant 后新旧连接拒绝、撤证拒绝。B 有真实合成诱饵。不能说每种官方前端都跑过这些负例；同一 OS 用户的任意文件访问不受 MCP grant 隔离。 |
| 官方接入形态与安装 | **PARTIAL** | Codex CLI `0.173.0`：隔离 TOML 驱动 App Server 的工具发现/直接调用（smoke:260–297）；模型测试走 `exec` 的按回合配置，不加载可选插件。兼容包装目录与[OpenAI 打包说明](https://developers.openai.com/plugins/build/plugins)一致，实际从包装加载 **NOT RUN**。Antigravity CLI `1.5.25`：工作区包装 strict 校验是执行者记录（smoke:299–314）；ACP 模型另起进程，通过 `session/new` 的 stdio 参数直连（388–446），并不是包装被模型加载。[Google 插件说明](https://antigravity.google/docs/build-plugins/)区分插件名和服务器名。两种 CLI 路线都不等于桌面挂载、真实 UI 审批或会话接管。 |
| 新会话交接、重启与历史 | **开发者 PASS；独立 PARTIAL** | smoke:469–535。只有首个 Codex 收到随机 UUID、运算数和末步指令。AGY 在新临时 Git 目录/ACP 会话，只获得项目、检索线索和操作目标；没有标记、算数输入或答案。第三回合为与首轮不同的 Codex ephemeral thread，没有直接给出标记、答案或 `CONFIRMED`。读回核验 A、两主体来源、AGY 结果含标记及正确和，重启前后 instance 不同而 checkpoint ID 不变，最后历史恰为修订 2/Codex、1/AGY 的 `agent_report`。这是回读 Daemon 状态的强设计，不是两个提示互相抄答案；不足见 D1。 |
| 并发与 CAS | **Wire PASS；官方路径 PARTIAL** | 两条普通桥用同一 expected_revision 同时更新，正好一胜；失败侧结构化 `-32009`、current_revision=2，历史两条来源正确（176–216）。官方边界探针在 AGY 模型请求批准时并发派发 Codex **App Server 直接**写，并读历史判唯一胜者（538–567）；不是“两家模型同时写”，也非双 Desktop。执行者记录 Codex 胜；该分支不是 CI 执行证据。 |
| 取消、断连、未知提交 | **分层 PARTIAL** | 三端 CI 日志含 `stdio_bridge_never_replays_in_flight_tools_call_and_supports_cancellation`、`caller_cancellation_rolls_back_pre_commit_and_skips_queued_work`、`post_commit_cancellation_preserves_commit_and_supports_idempotent_replay`，以及业务 smoke：主动不消费一次写回执，搜索对账，重启后同主体/代次、原键原参手动取回同一回执，仅一条修订（217–244）。这是丢弃消费端回执，不是厂商真实网络故障。AGY 报告为只读审批栅栏**派发前**取消并观察 cancelled，而后用全新进程/会话读回（409–425,450–455,569–573）。Codex 官方确定性取消、厂商写入派发后取消/丢回执、原 session 内恢复、两个 App 的 Stop 均 **NOT RUN**。 |
| Windows Desktop；Linux/macOS 官方客户端 | **NOT RUN / unknown** | 已安装 Windows Codex App `26.1201.5006.0`、AGY App `2.38.0.0` 的版本与窗口情况来自执行者；本轮没有 UI 挂载、握手、工具实际执行、审批/拒绝或模型交接证明。Linux/macOS 仅验证原生核心/stdio，没有任一厂商 CLI 或 App 的运行证据。 |

## 需要修补的验收缺口（不是已证实的生产漏洞）

1. **D1 · 高 / 阻断“独立模型交接 PASS”**。smoke:327–385 允许集合是七种 relay 工具，而 `expected` 判据只要求所需名称出现；额外工具/命令事件记录但不导致失败，不保证请求次数或对应引用。read-only sandbox 不等于无文件读取。ACP:394–465 按会话和工具名择 `allow_once`，非预期请求尝试拒绝，但正常结束不要求每个预期调用均有匹配审批，重复调用可再批准；不识别的完成事件不会成为失败。结果回读有效，却不能排除额外通道，也不能单凭摘要证明“五次批准”。**修补**：使验收按具体 runtime 的结构化事件限定 server、工具、会话、次数和业务终态，对额外执行失败关闭；按 call ID 关联审批与完成；核对实际读取的 checkpoint 引用/修订和两个方向的回读。保留脱敏摘要（被测 SHA、版本、会话别名、方法/次序、允许/拒绝、checkpoint/修订/来源关系、标记和算数校验布尔值、instance 变化、退出码）。不存原始聊天、账户、令牌、路径或全量日志。若 runtime 不能完整观测，保留 PARTIAL，不补造证据。
2. **D2 · 中 / 计划与探针未完全对齐**。`PLAN.md:351–360` 要求 checkpoint 带 Git SHA、冲突处理后两种意图可追溯。smoke:478–486,496–503 与桌面手册选择 `git_sha=null`；fixture 只 git init，协议允许 null（`crates/storage/src/memory/checkpoint.rs:40–45`），但不是完成计划验收。smoke:538–565 明确禁止在冲突后重试，证明没有静默覆盖，不证明后续人工调和。**修补**：使用仅合成历史的固定提交验证 SHA、completed、remaining 与引用；将冲突回执作为两方可追溯证据，另验人工重读协调后的新意图/修订与历史，绝不自动重放或换键。客户端对不可信内容的“仅作数据”验收亦未由本增量提供独立记录，不把提示词禁止 shell 当执行保证；既有路径、恢复专项不在本次重做。
3. **D3 · 中 / 最小授权与权限证据的措辞**。smoke:609–619 给“reader”项目 A 的 read、B 的 write 以播种；641 对同一主体换发凭据并未撤 B grant。因此它是 **A 的独立只读观察者**，不是只具备读权的全局主体，也非 A/B 隔离失效。建议 B 诱饵用不同播种主体或完成后撤 B 授权，并在重签后核对对 A 的 read、对 B 无授权。官方 CAS 的历史回读用参赛 Codex 的直接连接（539,556），不是此 reader；可另以 A 只读主体复核。不要把 CLI 的每工具回合批准设置描述成用户点过一次 UI。
4. **D4 · 中 / Desktop 及未知提交的操作证据**。夹具生成后主动停服务，两个新 Git 工作区注册到同一项目 A；分离写凭据、A 只读 reader，四小时 TTL；`operator.json` 含选择器和路径而非 Bearer（smoke:576–622）。这是可用的准备动作，成功路径故意保留目录和有效凭据；Node 文件 mode 不是 Windows ACL 验证。手册要以用户本机受保护临时目录为前提，并提示过期夹具也要清理。单纯在 App 的停止按钮结束生成，不足以判定已派发写操作回滚。先完成下面 UI 闭环，再将每阶段独立登记；同会话恢复和厂商真实丢回执保持 unknown，不能用新进程读回顶替。
5. **D5 · 低 / 文档维护**。`PLAN.md` 页首、1D 状态行和文末仍称“尚未开始/等待安排”，与分支 README、1D 报告不符；将来可更新为“第一批部分复核、等待桌面证据”，不是“整阶段完成”。模板是示例，实跑配置由生成器重建；若对外宣称模板本身被测，补结构等价检查或从同一模板生成。此项不阻断合成桌面准备。

## 给操作者：Windows 解锁后怎样取得可用证据

1. **准备而不改全局**：只用新合成夹具、受保护文件后端、绝对二进制路径。按 `operator.json` 的 command/common_args 启动并核对 status/doctor；四小时凭据过期就重新准备，不复制真实配置、令牌或厂商聊天。分别从两个新工作区打开 App，记录精确版本、项目级信任、服务发现、工具列表；若只认全局配置就停在此处记录，不替用户修改。只信任这次合成工作区。
2. **先验证审批，再交接**：用无写入的读请求显式拒绝一次，核对没有成功结果；重新请求，仅批准本次指定工具。Codex 新会话在 A 写操作者随机标记、数字和下一步，checkpoint 指向实际 ID/修订，带合成 Git SHA。AGY 全新会话仅给 A 和标题，不给标记、数字、结果、旧对话；通过工具回读后计算、另存、写第二个 checkpoint。保留脱敏的 UI 审批、工具终态与来源，不记录秘密。
3. **重启回读、收尾**：用同一参数 stop/start；记录 instance 变化，再开全新 Codex 会话从 A 自己找回结果，按当前 revision 更新一次，用 history 和 A 只读主体复核两主体、修订 1→2。只读轮可取消再重新读取，区分“被拒”“派发前取消”“断线后新会话正常”；未知写入先只读对账，不自动重发。退出两 App，撤销本次三个选择器及授予的 grants，stop/status；只清理确认属于这次的项目入口和隔离目录。记录每一步 PASS/FAIL/NOT RUN，失败也有价值。

**准入决定：** 三平台合成 Wire、CAS/幂等与审计结果可保留。优先补 D1、D2 和 Windows 两 App 的脱敏记录；其他不能测的官方客户端/取消组合明确标 unknown，任何裁剪验收范围须由负责人决定。本轮不实施修复、不合并、不启动 1E。[1C.3 留下的边界](phase-1c3-final-review.md)（完整路径 TOCTOU、系统钥匙串/非默认文件系统、备份防回退、真实断电与恢复、共享检索统计及删除治理等）不因本轮 CI 转绿而关闭。真实数据、旧快照及线上恢复一律另行审批。
