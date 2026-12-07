# Phase 1D · 双官方客户端集成

本阶段只使用独立临时 Git 仓库、受保护的合成数据目录、同一环回 Daemon 和独立普通 Agent。两家 Runtime 各自使用其原生登录和审批。项目授权来自 Daemon 的凭据主体和 grant。MCP 进程的 cwd、厂商会话、项目名或模型输出均不授予访问权。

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

`node plugins/phase-1d-smoke.mjs --mnemosyne "<absolute binary>" --prepare-desktop` 会创建新的隔离测试目录、两份项目级配置和 `operator.json`。该文件列出本地命令参数、工作区、项目 ID 及非秘密选择器。默认测试凭据有效四小时，准备结束时主动停止 Daemon。测试前用文件里的命令及前置参数运行 `start`；若凭据过期，重新准备一份隔离夹具即可。无须修改用户全局 MCP。

- 使用合成项目 A 的两个独立 Git 工作区。Codex App 打开 Codex 工作区中的 `.codex/config.toml` 配置，使用 App 自己的受信任项目流程。在本地新会话里从 MCP 列表确认 `mnem`。交互验收保留 `default_tools_approval_mode = "prompt"`。如当前构建只认全局配置，记录项目级失败并停在需要选择的配置变更处。
- Antigravity App 打开 Antigravity 工作区。使用项目中准备的插件，在 Customizations → Installed → MCP Servers 核对 `mnem_mem` 和工具。若只认全局 MCP，不创建全局条目，先记录差异。保留正常 App 权限提示，只对指定的 Mnemosyne 工具进行该次批准。
- Codex App 新会话提示词：在项目 A 只调用 Mnemosyne。取项目上下文。写入标题为 `Desktop relay task` 的 working 记忆，正文填写操作者选定的临时随机标记、两个小整数与下一步“求和并另存结果”。用 `session_checkpoint` 关联该条记忆的实际 ID 与 revision，填写 completed、remaining，使用新幂等键、当前代次，`git_sha` 和 `evidence_ref` 设为 null。记录 App 中实际工具终态。
- Antigravity App 全新会话提示词：在项目 A 用 `project_context`、`memory_search`（搜索 `Desktop relay task`）和 `memory_get` 恢复 checkpoint，报告项目、revision 和来源。完成从原记忆恢复的任务，写入 `Desktop relay result` 并记录新 checkpoint，关联结果修订，写明下一步为确认结果。不要向此会话提供随机标记、整数、答案或先前对话。
- 用同一前导参数执行 `stop`、`start`。Codex App 再开全新本地会话，通过工具重新读取最新 checkpoint 和 `Desktop relay result`，确认标记和计算结果。按当前 revision 只调用一次 `memory_update`，随后用 `memory_history` 核对保留修订 1、新增修订 2、两种来源。
- 保留两侧 App 版本、配置作用域、连接状态、工具完成、是否显示权限卡、拒绝操作和重启后的历史核对记录。截图和日志只保留合成证据，不公开账号信息。若需要测试取消，可在独立的只读回合使用 App 的停止按钮，再进行新读请求，分别记录断连和恢复。未知写入先只读对账。
- 退出两个测试会话、撤销测试选择器并停服务。若曾在 App 中建立仅测试用的项目条目，可通过 App 的正常移除项目操作清理该条目。原有项目和账户继续使用各自设置。

[Codex MCP 项目配置与 App 指引](https://developers.openai.com/codex/mcp) · [Antigravity App MCP 管理](https://antigravity.google/docs/mcp/) · [Antigravity 官方 ACP](https://antigravity.google/docs/cli/acp/)

## 自动复测

Node.js 24，使用绝对可执行文件路径。以不带官方客户端参数的调用执行 CI 的合成协议验证。

```sh
cargo build --locked -p mnemosyne-cli
node plugins/phase-1d-smoke.mjs --mnemosyne "<binary>"
node plugins/phase-1d-smoke.mjs --mnemosyne "<binary>" --codex "<codex>" --agy "<agy>"
node plugins/phase-1d-smoke.mjs --mnemosyne "<binary>" --codex "<codex>" --agy "<agy>" --models
node plugins/phase-1d-smoke.mjs --mnemosyne "<binary>" --codex "<codex>" --agy "<agy>" --official-edges
```

`--models` 使用官方客户端已有的登录，仅发送一次有界的合成交接流程，不指定模型和订阅档位。Codex CLI 使用 `--ignore-user-config` 与 ephemeral 会话，批准范围限定为当回合指定的 Mnemosyne 工具，并限制 shell 为只读、拒绝 shell 升权。Antigravity 通过标准 ACP 只批准当前会话、预先列明的工具、`allow_once`。运行中断或失败需要先对账。每次重新运行创建全新的合成环境，绝不重播先前环境的写请求。

`--official-edges` 使用合成数据再做一次双官方客户端同修订竞争和 ACP 取消。收到 Antigravity 对 memory_update 的正式权限请求时，发出 Codex App Server 直接更新并同时批准 Antigravity 单次调用。ACP 取消使用只读工具的审批屏障，发送 session/cancel 后回复 cancelled，核验模型回合终态，最后由独立 ACP 进程与新会话再次读取。

## 验证与独立审查

| 层级 | 结果 | 证据 |
|---|---|---|
| Windows x86_64，Rust 1.96.0、Node 24.22.2 | PASS | 格式、锁定 workspace check、独立 Storage、Clippy、全工作区 81 项及 Phase 0 Wire 探针。WSL2 原生 Windows 薄桥目录映射和生产工具清单 PASS。测试更新覆盖 1C.3 新增的归档、恢复、搜索、软删除和 checkpoint，仍比较完整清单 |
| 官方 CLI 双向模型 handoff | PASS | Codex `0.173.0` 写入与手动 checkpoint；Antigravity `1.5.25` ACP v1 的全新会话通过五次标准单次审批完成 context/search/get/write/checkpoint，写回未出现在其提示词中的随机标记和正确运算。停机再启动后实例 UUID 改变，最新 checkpoint 留在同一数据目录。全新 Codex CLI 会话检索、读回、更新，再读历史，核对修订 `[2, 1]` 与两主体来源。模型证据来自各客户端工具事件，最终状态由独立只读 Agent 回查 |
| Wire 身份与并发 | PASS | 独立 principal、Agent、逻辑 session；A 的 Agent 即使 cwd 位于 B 仍只得 A 授权。B 只授对照主体。只读主体写入拒绝，普通 MCP 无管理和 Purge。两条薄桥对同一 revision 同时更新，一个成功、另一个冲突且报告当前 revision。撤 grant 后原连接及新连接都拒绝，旧凭据拒绝，错误代次拒绝；已有时钟恢复专测实际旋转代次、验证旧代次和旧凭据 |
| 取消与未知提交 | 部分 PASS | 既有 stdio 测试验证 MCP 取消、断开及禁止发送后自动重播。独立业务 smoke 有意丢弃已发送写入的客户端回执，只读确认后重启，在同一授权、代次及有效窗口中明确用原键原参取回回执并确认仅一条修订。官方客户端写入送达后取消、原会话内重连及提交回执丢失 NOT RUN |
| 双官方客户端同修订竞争 | PASS | Codex App Server 直接调用与 Antigravity ACP 模型发起的写入都基于 revision 1。Antigravity 经单次审批收到 CONFLICT，独立历史核对只有 Codex 提交的 revision 2 |
| Antigravity ACP 取消和重连 | PASS（派发前） | 标准 session/cancel 在 project_context 审批处取消，官方回合返回 cancelled，无工具完成事件。关闭旧进程后启动新的 ACP 进程及会话，实际模型再次调用同一项目的 project_context。Codex CLI 的确定性取消 NOT RUN |
| Windows Codex App `26.1201.5006.0`、Antigravity App `2.38.0.0` | NOT RUN | 已生成分开的项目配置与独立凭据。Codex App 的真实信任／授权需要操作者完成，Antigravity App 窗口已启动但无法通过当前自动化激活。MCP 挂载、UI 审批、模型手动交接仍需照桌面步骤实测 |
| Linux / macOS 官方客户端 | NOT RUN | 待对应平台 App 和 CLI 实机。托管原生 CI 只提供平台协议和应用层证据 |
| Phase 1D 原生 CI / cargo-deny / cargo-audit | PASS | [Run 47808956815](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815)，实际 checkout 为 [3d274382b703bc14e2ba92afbe9b700d716ff187](https://github.com/zhazhongshizi/Mnemosyne/commit/3d274382b703bc14e2ba92afbe9b700d716ff187)。[Windows x86_64 146594107396](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815/job/146594107396)、[Linux x86_64 146594107378](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815/job/146594107378)、[macOS ARM64 146594107650](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815/job/146594107650) 的 fmt、locked check、独立 Storage、Clippy、workspace test、Wire probe、合成业务 stdio 与基准均通过。[依赖审计 146594106957](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47808956815/job/146594106957) 的 cargo-deny 和 cargo-audit 双通过 |
| 完整 Hooks、自动采集、真实数据、旧快照恢复及线上恢复 | DEFERRED | 延后至相应阶段审批和专项独立验证 |

Windows 第一次 Workspace 回归曾因 WSL2 测试仍固定 1C.2 工具清单失败，更新精确期望项后通过，实际 WSL2 Interop 也已通过。Codex 非交互试跑曾因默认 MCP 工具审批不可交互而停止，最终以官方会话级单工具批准复测通过。

Phase 1C.3 独立终审中的备份防回退、旧授权和凭据失效治理、真实恢复与断电、完整路径 TOCTOU、OS 钥匙串及非默认文件系统、容量预算、共享 BM25 统计边界、物理删除治理等限制继续适用。[Phase 1C.3 独立终审](phase-1c3-final-review.md)

本分支停在 Dots Astra High 的独立复核门禁。建议完成 Windows 两个 App 的项目级挂载、UI 审批及实际双向恢复，并由审查者核对跨平台客户端缺口后，再决定 Phase 1E 准入。真实数据、旧快照及线上恢复仍须单独授权。
