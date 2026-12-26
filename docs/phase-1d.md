# Phase 1D · 双官方客户端集成

本阶段只使用独立临时 Git 仓库、受保护的合成数据目录、同一环回 Daemon 和独立普通 Agent。两家 Runtime 各自使用其原生登录和审批。项目授权来自 Daemon 的凭据主体和 grant。MCP 进程的 cwd、厂商会话、项目名或模型输出均不授予访问权。

> 后续证据见 [D 批 Windows 双 App 合成交接](phase-1de-d-windows-local-acceptance.md)（`926ab4a`，D1–D4 限定 PASS）与 [E.3d Windows 双端 Desktop 同工作区只读人工验收](phase-1de-e3d-desktop-windows.md)（PR #26 `fd18bcf`，2026-12-25，Codex Desktop `26.1218.6710.0` + Antigravity Desktop `2.43.0.0`，隔离合成 `file` 三项场景 PASS）。本文保留原 1D 基线和延期项，整体仍为 **PARTIAL**。

## 基线

- 私有远端为 `zhazhongshizi/Mnemosyne`。原工作区停在 Phase 1C.3 分支的 `5e2d825`，原有未跟踪审查报告和计划压缩包。远端主线已跟踪同名审查报告，因此在独立 worktree 检出本地 `main`，执行 `git pull --ff-only origin main`，保留原工作区原位。
- 本地和远端 `main` 核对为 `caaac3b31e3e355a07a8bb7c3bd08d6c4b0c4e68`。包含合并 `54ba55126a73c3df6ff5c68bcffc695ffeffc4c3` 与已审分支 `62e2dcf`。开发分支是 `codex/phase-1d-client-integration`。
- [1C.3 主线 CI 47793686192](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47793686192) 实际验证合并 SHA `54ba551`。Windows `146541997792`、Linux `146541997591`、macOS `146541997698`、审计 `146541997236` 均 PASS。Phase 1D 使用自己的运行证据。

## 配置及运维

[Codex TOML 与可选插件包装](../plugins/codex/) · [Antigravity 工作区插件](../plugins/antigravity/) · [手动调用指引](../plugins/README.md)

1. 构建 `cargo build --locked -p mnemosyne-cli`。建合成目录 A、B，各执行一次 `git init`。两个目录与业务数据目录相互独立。
2. 为下列所有命令使用同一二进制与前导参数 `--data-dir <合成数据目录> --runtime-dir <合成运行目录> --credential-backend file`。路径用绝对路径。执行 `start`，再执行 `status`、`doctor` 检查实例、文件后端和目录状态。可附加全局 `--json` 获取结构化回执。
3. 执行 `identity create-project "Synthetic A"`、`identity create-project "Synthetic B"`。保存服务端返回的项目 UUID。执行 `identity register-workspace <项目 UUID> <合成仓库路径>`。若用两个独立桌面工作区，在项目 A 下分别注册它们。
4. 分别执行两次 `identity create-agent`，保存两个主体 UUID。对每个主体执行 `identity grant <主体 UUID> <项目 A UUID> write`，项目 B 不授予这两个主体。可另建第三个主体，仅授项目 A 的 `read`，用于负向验证和独立回读。
5. 给各主体执行 `identity issue-credential <主体 UUID> --ttl-seconds 3600`。把返回的各自 `credential_id` 填入客户端模板。选择器仅用于定位受保护凭据，Bearer 和管理密钥均由 Mnemosyne 安全后端处理。不要将本机配置副本提交到 Git。
6. Codex 在隔离 `CODEX_HOME` 使用 `config.toml`，或在独立受信任仓库用 `.codex/config.toml`。Antigravity CLI 在合成仓库可用 `.agents/plugins/mnem/`，ACP 可将 `type: "stdio"`、`name`、`command`、`args`、空 `env` 传给 `session/new`。相同客户端会话只启用一种配置，避免重复工具。MCP stdout 只用于 JSON-RPC。
7. 清理时关闭测试会话，执行 `identity revoke-credential <各选择器>` 和 `identity remove-grant <主体 UUID> <项目 UUID>`，再执行 `stop`、`status`。移除新建的项目级配置或隔离 profile。确认只含此次合成材料后移除测试目录。合成验证脚本异常时也尝试撤销、停机并清理，若清理失败会报告原隔离目录。

## Windows 桌面验收步骤

使用本机用户专用临时目录以及 Daemon 验证过的受保护文件后端。准备器生成两个独立 Git 工作区，HEAD 为同一真实合成提交，写入 operator.json 的 git_sha。脚本核对两个 HEAD、三个独立主体、作用域、过期时间和 data/runtime ACL。operator.json 只保存路径和选择器，文件 mode 本身不作为 Windows ACL 证明。

使用本机已准备的套件或[仓库 PowerShell 脚本](../plugins/desktop/Run-Desktop.ps1)。首次或换夹具执行 New，再执行 Start。New 生成四小时凭据并停止新 Daemon。过期夹具也要执行 Cleanup -Operator <旧 operator.json>。两边都保留官方项目级信任和审批；若只认全局配置，记录失败并停在该组合。

1. Start 打印两款 App 的独立工作区，复制 Codex 只读审批提示词。只信任该合成工作区，核对 mnem 的连接和工具发现。新会话发出提示词，拒绝一次 project_context，确认没有成功工具结果。
2. 执行 DenyAgy -ConfirmDenial，记录 Codex 拒绝并复制对应的 Antigravity 提示词。打开 Antigravity 合成工作区，核对 mnem_mem，在新会话中同样拒绝一次 project_context。
3. 执行 First -ConfirmDenial，粘贴到全新 Codex 会话。只批准指定工具，写入随机任务和带合成 Git SHA 的 checkpoint。随机标记与运算数此时才产生。
4. 执行 Second。脚本用 A 只读主体核对首轮，然后将新提示词粘贴到全新 Antigravity 会话。第二轮从 checkpoint 恢复任务，保存结果和带同一 Git SHA 的 checkpoint。
5. 执行 Third。脚本先核对第二轮结果，再 stop/start 核对实例变化及 checkpoint 持久化。把第三轮提示词粘贴到另一个全新 Codex 会话。执行 Verify 核对修订与来源。
6. 用 Record -Step <步骤> -Result <PASS|FAIL|NOT RUN> 保存人工观察，步骤可用 codex-setup、antigravity-setup、codex-first、antigravity-result、codex-final、codex-stop、antigravity-stop。记录两款 App 的精确版本与脱敏审批／工具终态。desktop-evidence.jsonl 区分人工观察和脚本回读。App Stop 在独立只读回合测试。写入结果未知时先只读对账。
7. 退出测试会话后执行 Cleanup，撤销三个选择器、移除 A grants 并验证停机。项目级配置保留供复核，随后可移除两款 App 中的测试项目入口和经确认的隔离目录。

[Codex MCP 项目配置与 App 指引](https://developers.openai.com/codex/mcp) · [Antigravity App MCP 管理](https://antigravity.google/docs/mcp/) · [Antigravity 官方 ACP](https://antigravity.google/docs/cli/acp/)

## 自动复测

Node.js 24，使用绝对可执行文件路径。以不带官方客户端参数的调用执行 CI 的合成协议验证。

```sh
cargo build --locked -p mnemosyne-cli
node plugins/phase-1d-smoke.mjs --mnemosyne "<binary>"
node plugins/phase-1d-smoke.mjs --mnemosyne "<binary>" --codex "<codex>" --agy "<agy>"
node plugins/phase-1d-smoke.mjs --mnemosyne "<binary>" --codex "<codex>" --agy "<agy>" --models --evidence "<new absolute report.json>"
node plugins/phase-1d-smoke.mjs --mnemosyne "<binary>" --codex "<codex>" --agy "<agy>" --official-edges --reconcile preserve-both --evidence "<new absolute report.json>"
```

`--models` 使用官方客户端已有的登录，仅发送一次有界的合成交接流程，不指定模型和订阅档位。Codex CLI 使用 `--ignore-user-config` 与 ephemeral 会话，批准范围限定为当回合指定的 Mnemosyne 工具，并限制 shell 为只读、拒绝 shell 升权。Antigravity 通过标准 ACP 只批准当前会话、预先列明的工具、`allow_once`。运行中断或失败需要先对账。每次重新运行创建全新的合成环境，绝不重播先前环境的写请求。

`--official-edges` 使用合成数据再做一次双官方客户端同修订竞争和 ACP 取消。收到 Antigravity 对 memory_update 的正式权限请求时，发出 Codex App Server 直接更新并同时批准 Antigravity 单次调用。ACP 取消使用只读工具的审批屏障，发送 session/cancel 后回复 cancelled，核验模型回合终态，最后由独立 ACP 进程与新会话再次读取。

## 验证与独立审查

| 层级 | 结果 | 证据 |
|---|---|---|
| Windows x86_64，Rust 1.96.0、Node 24.22.2 | PASS | 格式、锁定 workspace check、独立 Storage、Clippy、全工作区 81 项及 Phase 0 Wire 探针。WSL2 原生 Windows 薄桥目录映射和生产工具清单 PASS。测试更新覆盖 1C.3 新增的归档、恢复、搜索、软删除和 checkpoint，仍比较完整清单 |
| 官方 CLI 双向模型 handoff（首批历史） | PASS | Codex `0.173.0` 写入与手动 checkpoint；Antigravity `1.5.25` ACP v1 的全新会话通过五次标准单次审批完成 context/search/get/write/checkpoint，写回未出现在其提示词中的随机标记和正确运算。停机再启动后实例 UUID 改变，最新 checkpoint 留在同一数据目录。全新 Codex CLI 会话检索、读回、更新，再读历史，核对修订 `[2, 1]` 与两主体来源。模型证据来自各客户端工具事件，最终状态由独立只读 Agent 回查 |
| Wire 身份与并发 | PASS | 独立 principal、Agent、逻辑 session；A 的 Agent 即使 cwd 位于 B 仍只得 A 授权。B 只授对照主体。只读主体写入拒绝，普通 MCP 无管理和 Purge。两条薄桥对同一 revision 同时更新，一个成功、另一个冲突且报告当前 revision。撤 grant 后原连接及新连接都拒绝，旧凭据拒绝，错误代次拒绝；已有时钟恢复专测实际旋转代次、验证旧代次和旧凭据 |
| 取消与未知提交 | 部分 PASS | 既有 stdio 测试验证 MCP 取消、断开及禁止发送后自动重播。独立业务 smoke 有意丢弃已发送写入的客户端回执，只读确认后重启，在同一授权、代次及有效窗口中明确用原键原参取回回执并确认仅一条修订。官方客户端写入送达后取消、原会话内重连及提交回执丢失 NOT RUN |
| 双官方客户端同修订竞争 | PASS | Codex App Server 直接调用与 Antigravity ACP 模型发起的写入都基于 revision 1。Antigravity 经单次审批收到 CONFLICT，独立历史核对只有 Codex 提交的 revision 2 |
| Antigravity ACP 取消和重连 | PASS（派发前） | 标准 session/cancel 在 project_context 审批处取消，官方回合返回 cancelled，无工具完成事件。关闭旧进程后启动新的 ACP 进程及会话，实际模型再次调用同一项目的 project_context。Codex CLI 的确定性取消 NOT RUN |
| Windows Codex App `26.1201.5006.0`、Antigravity App `2.38.0.0` | 主流程 PASS | 两款 App 项目级挂载、只读请求人工拒绝、三轮新会话合成交接、Daemon 重启后读回、修订与清理均有记录。App Stop、同一会话内重连与厂商丢回执 NOT RUN。[桌面证据](#windows-桌面实测证据) |
| Linux / macOS 官方客户端 | NOT RUN | 待对应平台 App 和 CLI 实机。托管原生 CI 只提供平台协议和应用层证据 |
| Phase 1D 原生 CI / cargo-deny / cargo-audit | PASS | [Run 47808956815](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815)，实际 checkout 为 [3d274382b703bc14e2ba92afbe9b700d716ff187](https://github.com/zhazhongshizi/Mnemosyne/commit/3d274382b703bc14e2ba92afbe9b700d716ff187)。[Windows x86_64 146594107396](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815/job/146594107396)、[Linux x86_64 146594107378](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815/job/146594107378)、[macOS ARM64 146594107650](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815/job/146594107650) 的 fmt、locked check、独立 Storage、Clippy、workspace test、Wire probe、合成业务 stdio 与基准均通过。[依赖审计 146594106957](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815/job/146594106957) 的 cargo-deny 和 cargo-audit 双通过 |
| 完整 Hooks、自动采集、真实数据、旧快照恢复及线上恢复 | DEFERRED | 延后至相应阶段审批和专项独立验证 |

Windows 第一次 Workspace 回归曾因 WSL2 测试仍固定 1C.2 工具清单失败，更新精确期望项后通过，实际 WSL2 Interop 也已通过。Codex 非交互试跑曾因默认 MCP 工具审批不可交互而停止，最终以官方会话级单工具批准复测通过。

Phase 1C.3 独立终审中的备份防回退、旧授权和凭据失效治理、真实恢复与断电、完整路径 TOCTOU、OS 钥匙串及非默认文件系统、容量预算、共享 BM25 统计边界、物理删除治理等限制继续适用。[Phase 1C.3 独立终审](phase-1c3-final-review.md)

本分支停在 Dots Astra High 的独立复核门禁。请独立审查者核对 Windows 双 App 主流程证据及仍未实测的客户端组合。Phase 1E 由负责人另行决定。真实数据、旧快照及线上恢复仍须单独授权。

## 第一批复核增量

起点为 [cd4c85a 的独立复核](phase-1d-review.md)。本节记录开发增量，不变更 PARTIAL 决定。

- D1 依据 Codex JSONL 与 ACP 的结构化事件核对工具、实际参数、响应与次序。每个 ACP call ID 匹配一次标准审批及业务终态。Codex 逐工具批准由官方会话配置给出，桌面点选另验。轨迹仅保存固定别名、工具、验证布尔值和受测提交。
- D2 checkpoint 携带真实合成 Git SHA 和已完成／未完成项，观察者核对实际读取的引用与修订。CAS 后先读回胜者，再按命令行明确选择的保留两种意图决策提交修订 3，保留原胜者修订。冲突请求不会自动重发。
- D3 B 诱饵由另一个只获 B write 的临时主体种入，随后撤回授权及凭据。A 观察者独立签发，只有 A read，重新签发后复查 B 及 A 写请求拒绝。官方 CAS 历史由该主体读回。
- D4 更新桌面脚本、拒绝用的只读提示词、三轮提示词及清理，脚本回读和人工 UI 观察分别记载。Windows 双 App 主流程已实测，见[桌面证据](#windows-桌面实测证据)。
- D5 计划状态、配置模板结构和兼容性边界与实际接入对齐。厂商真实丢回执、同一会话内重连继续 NOT RUN。真实数据、旧快照及线上恢复继续 NO-GO。

### 增量实测证据

- Windows x86_64 的 Codex CLI 0.173.0 和 Antigravity CLI 1.5.25 运行于干净的代码提交 e7f1b13。三个交接会话分别完成 3、6、6 次允许的业务调用。中间会话的六次 ACP allow_once 均按 call ID 与对应工具终态匹配。观察者核对两个 checkpoint 及读取请求、响应、真实合成 Git SHA、标记、计算结果、重启后实例变化与修订来源。额外执行事件计数为零，记忆中的合成不可信操作文本没有触发可观察的工具执行。此证据范围限官方结构化事件和服务端回读。[脱敏 JSON 轨迹](evidence/phase-1d-cli-e7f1b13.json)
- 官方竞争场景中 Codex App Server 直接写入胜出，Antigravity 模型收到修订冲突。调用者显式选择保留两种意图，A 只读观察者在协调前读取修订 2，之后确认修订 3 同时包含两种意图，历史为 3、2、1。单独经过 ACP 派发前取消后，新进程新会话重新读到项目。[脱敏 JSON 轨迹](evidence/phase-1d-cli-e7f1b13.json)
- 本机仅运行受影响的 Node 轨迹负例、模板与合成业务 smoke，以及必要的官方客户端测试。Windows 桌面助手另在一次性夹具中通过只读主体拒写、三阶段回读、Git SHA、重启、证据记录及清理演练。该演练由测试驱动器写入合成数据。随后的两款 App 手工实测单列。
- [增量 CI Run 47816307616](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47816307616) 对 e7f1b13 完成三平台与依赖审计。新增的轨迹负例与合成业务 stdio 步骤在 [Windows 146619267238](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47816307616/job/146619267238)、[Linux 146619267810](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47816307616/job/146619267810)、[macOS 146619267715](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47816307616/job/146619267715) 均 PASS。[审计 146619267793](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47816307616/job/146619267793) 的 cargo-deny 与 cargo-audit 均 PASS。CI 使用合成协议测试，官方模型轨迹来自本机独立执行。
## Windows 桌面实测证据

在同一 Windows x86_64 主机核对安装版本为 Codex App 26.1201.5006.0、Antigravity App 2.38.0.0。操作者按本机 PowerShell 夹具流程运行，开发分支记录点为 973268c。两款 App 通过分开的项目级配置和 Agent 选择器启动 stdio 薄桥，连接同一隔离 Daemon。

- Codex 初次成功读取 Synthetic A。新建本地会话后，审批卡明确显示已拒绝，工具返回 user rejected MCP tool call。Antigravity 在 Codex 目录的初次发现失败；切换到 agy-desktop 后发现 mnem_mem 的 project_context，操作者拒绝调用。该拒绝探针的 UI 还显示了一次文件分析事件。
- 首轮 Codex 写入任务和 checkpoint。Antigravity 在新会话中通过 MCP 恢复任务，写入合成结果与第二个 checkpoint。A 只读观察者核对两个 checkpoint 的 Git SHA、引用、来源以及随机标记和计算结果。Daemon 重启后，观察者复查结果、checkpoint 与实例变化。全新 Codex 会话更新结果后，核对历史为修订 2／Codex、修订 1／Antigravity。
- 清理回执及脚本记录确认撤销三个凭据、移除 A 授权并停止隔离 Daemon。归档含操作者记录与脚本读回，原始截图、任务内容、账号及本机路径留在归档之外。[脱敏 JSON 证据](evidence/phase-1d-desktop-windows.json)
- App Stop、同一会话内重连、厂商真实丢回执及桌面逐调用结构化轨迹仍待验证。第一批独立复核的 PARTIAL 决定仍有效，等待增量复核。

## 主线合并收尾

限定验收范围为 Windows 双官方 CLI 与双 Desktop App 的合成数据主流程。保留[第一批独立审查](phase-1d-review.md)、[最终独立复核](phase-1d-final-review.md)和两份脱敏证据，不要求重跑既有模型交接。经负责人批准，已审查的 `0a5314a05cd6bbc51d178fc0e9d66f7f2870f3e7` 通过 [PR #3](https://github.com/zhazhongshizi/Mnemosyne/pull/3) 保留历史合并为 `bf8d902997d3509a10e02537bdf9efd49fd1ab2b`，合并树与已审查分支一致。

[合并 CI 47828082479](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47828082479) 对该合并 SHA 首次运行的 macOS 作业被取消；第 2 次运行 [Windows x86_64 147185133736](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47828082479/job/147185133736)、[Linux x86_64 147185133223](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47828082479/job/147185133223)、[macOS ARM64 147185131983](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47828082479/job/147185131983) 及 [cargo-deny / cargo-audit 147185170025](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47828082479/job/147185170025) 均 PASS。原生 CI 不代表对应平台官方客户端实测。

Linux/macOS 官方 CLI 与 Desktop App、App Stop、同会话重连、厂商真实丢回执与派发后取消、未实测插件包装组合保持 NOT RUN。完整 Desktop 逐调用轨迹保持 PARTIAL。恶意路径、不可信记忆、合成备份及异常终止的核心测试保留，剩余缺口转入 1E。

Phase 1E 后续完成 [Antigravity App 原生真实试用](phase-1e-native-real-trial.md)与 [Codex App 合成预检](phase-1e-codex-native-precheck.md)。在 `1f023c1` 上取得 Windows [Codex 写入 → Antigravity 只读恢复](phase-1e-cross-vendor-handoff.md)的原生真实交接限定范围 PASS。此前 1D 的双向合成交接证据照原范围记录。反向原生真实交接未执行，Phase 1D 整体仍为 PARTIAL。后续[有限自举](phase-1e-limited-bootstrap.md)保留写入流程偏离，正式自举、长期无人值守、恢复及 Phase 2 维持原有门禁。

### 后续演进：D 批交接、非 `main` 实测与 E.3d 同工作区双端只读（截至 2026-12-26）

- **D 批（2026-12-13，`926ab4a`）**：Windows 双官方 App 在隔离合成项目上完成双向交接（Codex 写 → Antigravity 盲读并写回 → Codex 盲读，D1–D4 限定 GO），验证 `project_list` 发现、显式配置安装与短期写许可协同，详见[D 批验收档案](phase-1de-d-windows-local-acceptance.md)。
- **非 `main` 本地历史提交 `efea3bf`（2026-12-14）**：记录 E.1 期间在 `v13/1.4` 受保护新库、独立前台 `os-keyring` 下，经两个独立空白 Git 根完成的单向受控真实交接（已撤权撤凭、无活动配置、非 `daily` 交接），与 2026-12-11 自举库（v12）分开记账。
- **E.3d 同工作区双端 Desktop 人工验收（2026-12-25，PR #26 `fd18bcf` / 头 `139be00`）**：Windows x86_64 隔离合成 `file` 环境下，Codex Desktop `26.1218.6710.0` 与 Antigravity Desktop `2.43.0.0` 共用同一普通 Git 根与同一 Daemon、各持独立只读主体，完成盲读、人工拒绝 `memory_list`、拒绝后批准 `project_context` 三项人工场景均 PASS（[脱敏人工报告](phase-1de-e3d-desktop-windows.md)，与[合成验收矩阵](phase-1de-e3d-synthetic-acceptance.md)分列证据等级）。实测再次确认关闭工作区后可能残留 Codex stdio 桥且宿主/工具进程可持有空目录句柄。PR #26 远端 CI [Run 51545955447](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51545955447) 的 Windows / Linux / 审计通过，macOS ARM64 因 runner 容量取消仅获单次豁免（原生仍缺）。
- **未关闭的 1D 边界**：Phase 1D 整体维持 **PARTIAL**。Linux/macOS 官方 CLI/App、App Stop、同会话重连、厂商真实丢回执、派发后取消、B.1 插件在 agy CLI/ACP 正式会话的加载、反向原生真实交接以及真实项目双端只读日常落地均待后续推进，见[产品路线修订稿](product-roadmap.md)与[有限只读真实试用方案](limited-readonly-trial.md)。
