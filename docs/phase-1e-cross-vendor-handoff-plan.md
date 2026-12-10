# Phase 1E · Windows Codex → Antigravity 受控真实记忆交接方案

**本方案已在 2026-12-10 经批准执行。** 实测见[脱敏交接报告](phase-1e-cross-vendor-handoff.md)。以下是这次单向 Windows 试用的操作口径。每次真实试用均须负责人确认内容允许进入 Codex 与 Gemini 的模型上下文，并在场明确批准启动。

## 内容批准

负责人批准了一条源自 [Codex 合成预检](phase-1e-codex-native-precheck.md)的非敏感操作经验与一个检查点。检查点绑定启动时核验的实际 Git SHA，只引用写入回执的记忆 ID 和 revision。在服务端保留 `agent_report` 与 `unverified` 来源状态。正文、标题及答案只给 Codex 写入会话。Gemini 的新会话只获得项目 ID、工具步骤和检索线索。两家模型分别处理写入或读回的内容，数据库与 MCP 传输留在本机。公开报告只保留脱敏的计数、来源、版本、SHA 和核对结果。

## 两个客户端怎么操作

1. **开跑前。** 复用已经信任的空 Codex 测试工作区，确认项目目录和本次隔离数据库的路径相互独立。保留原用户级配置，若 App 要求重新登记信任，暂停等待负责人决定。给 Antigravity 准备一个全新空工作区，使用 `.agents/plugins/<短插件名>/` 下的现有插件格式，插件名和 MCP server 键各用本轮独有的短 kebab-case 名称。不要在 Antigravity 已打开的持久化试用项目中操作。工作区不忽略 `.agents/`，允许几秒异步初始化。核对客户端安装版本与 [Codex 预检](phase-1e-codex-native-precheck.md)和 [Antigravity 原生试用](phase-1e-native-real-trial.md)相符，变更另记待验证。
2. **启动。** 负责人从开始菜单单独开 PowerShell，用固定哈希的 `mnemosyne.exe`、全新的显式私有 NTFS 数据和运行目录启动唯一 Daemon。操作端核对祖先路径、保护 DACL、回环、原实例 ID、`os-keyring` 后端和预置停机命令，再创建一个新项目、登记两个工作区。Codex 取得该项目的普通 `write` 授权，Antigravity 取得独立的 `read` 授权。配置只传各自的公开凭据选择器，密钥留在 Windows Credential Manager。两条 stdio 桥均使用这一实例，管理员凭据留在外部操作端。
3. **Codex 写。** 项目 `.codex/config.toml` 只启用本次 MCP，工具列表限定当前步骤，`default_tools_approval_mode = "prompt"`，由用户审批。负责人在这个工作区新开本地聊天，贴入已批准的正文与检查点指令。检查每张卡的项目、正文或引用，逐次批准 `project_context`、`memory_write` 和 `session_checkpoint`。正文写为 `kind=experience`。两项写入各执行一次，用当前 `write_generation` 与各自幂等键。模型收到成功回执后才提交下一步。
4. **先收回写权限。** 操作端用独立只读桥从服务端对账，确认恰有一条经验和一条 checkpoint，核对正文哈希、写方来源、实际 Git SHA、记忆 ID 和修订引用。撤销 Codex 写方的授权和凭据，确认撤权后才进行接收。Codex 写入聊天在此结束。
5. **Antigravity 读。** 负责人打开新测试工作区，关闭 Turbo，选择 **Request Review**，等待插件加载后新开 Gemini 聊天。先单独调用 `daemon_health` 并确认这张只读审批卡与同一实例，再发送读回指令，只给项目 ID 和检索词。展开 **Tool arguments** 逐次核对并批准 `project_context`、两个 `memory_get` 和 `memory_search`。要求 Gemini 报告检查点 SHA、记录来源、从正文恢复的核对顺序和检索命中数。比较 App 的实际工具结果与独立回读。
6. **关场。** 结束两个测试聊天，撤销 Antigravity 授权和凭据，禁用本次 Codex 配置并退出本次 Antigravity 工作区。对已核对的实例执行 `token revoke`，预期命令回执为 `revoked`，实际停机由原实例的 shutdown 回执和独立状态确认。核对端点、WAL、SHM 和三个专用凭据槽，只释放本轮确认为空闲的桥进程。全过程不对其他试用数据库进行操作。

## 时间、预算和判定

- 启动前准备好目录、回环目标、提示词、项目级配置和收尾命令。以端点的 `started_at_unix_ms` 统一计时，12 分钟停写、普通凭据必须在 780 秒前由服务端失效、15 分钟内人工监督停机。启动后签发时按剩余窗口计算 TTL。
- 单项目、最多 1 条经验和 1 条 checkpoint。启动前及写后、停机前采样，WAL 不超过 16 MiB，数据与运行目录合计不超过 64 MiB，磁盘剩余至少 1 GiB。写入数量由操作端回读核对，时间和磁盘阈值由人工监督。
- 遇到审批卡缺失、参数变化、工具越界、版本或实例不匹配、桥身份不符、预算或时间不足，暂停后续调用，按原实例安全收尾。提交结果不明时只读对账，保留未知项，避免自动重发或换键。若鉴权或停机结果不明，保留本轮目录和准确状态。
- 通过需要记录两边工具次序与逐次人工决定，核对恰好两条记录、正确正文和来源、真实提交 SHA、独立只读恢复与零只读写入，并取得原实例停机、三个凭据槽已消失及本轮零残留进程的证据。

本方案只适用于已批准的单次受控交接，复用现有 CLI 与官方客户端配置。有限自举、正式自举、恢复、长期无人值守及 Phase 2 维持原有门禁。
