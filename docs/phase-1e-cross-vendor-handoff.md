# Phase 1E · Windows Codex → Antigravity 原生真实记忆交接

2026-12-10，负责人接受**限定范围 PASS**。本轮实测方向为 **Codex 写入 → Antigravity 只读恢复**。反方向原生真实交接未执行。

## 固定基线和边界

| 项目 | 实测 |
| --- | --- |
| Git 与二进制 | `1f023c182befb3906a78bb4dc6099e9c0dce4507`，Windows x86_64。复用此前 [Antigravity 原生试用](phase-1e-native-real-trial.md)的二进制，副本 SHA-256 `388a32933c03483664f55c2a288582b87726bcfbc0ba9121f813688471ba41e5` |
| 官方客户端 | Codex App `26.1201.5006.0` 通过项目 TOML，Antigravity App `2.39.0.0` 通过新工作区插件，两边均用各自的 stdio 桥 |
| 服务 | 独立外部 PowerShell 启动单一 Daemon，使用全新私有 NTFS 数据与运行目录、单项目、认证回环和 Windows Credential Manager。Codex 为 `write`，Antigravity 为独立 `read` |
| 内容与预算 | 负责人批准一条非敏感开发经验及一个检查点进入双方模型上下文。12 分钟停写，普通凭据在启动后 780 秒前硬失效，15 分钟内停机。限 1 条经验和 1 条 checkpoint，WAL ≤ 16 MiB，数据及运行目录 ≤ 64 MiB，磁盘剩余 ≥ 1 GiB |

## 审批、接收和停机

| 步骤 | 证据 |
| --- | --- |
| Codex 写入 | 起始项目有 0 条记录。负责人确认 `project_context` 弹出审批卡，以及 `memory_write` 和 `session_checkpoint` 分别获批准。官方 Codex 聊天记录显示三次预期调用完成，核对了实际参数。独立服务回读恰有两条记录，410 B 正文的 SHA-256、写方主体、rev 1、检查点引用与真实 Git SHA 均匹配。先撤销写方项目授权及凭据，再进行接收。 |
| Antigravity 盲读 | 全新工作区加载独立插件，操作者确认先对 `daemon_health`，再对 `project_context`、两次 `memory_get` 和 `memory_search` 逐次人工批准。新 Gemini 聊天凭项目 ID、工具步骤和检索线索，读回同一实例、`read` 权限、Git SHA、写方来源和 `agent_report` / `unverified`，并正确复述正文里的核对顺序。搜索命中 2 条，对应经验和检查点。结果来自操作者提供的 App 输出截图，内容和命中数与独立服务回读匹配。 |
| 独立身份与资源 | 进程核对显示 Codex 与 Antigravity 各自拉起不同的 stdio 桥，使用各自选择器。Antigravity 读后独立回查仍为 2 条。停机前采样 WAL 1,400,832 B，数据及运行目录 1,438,243 B，剩余磁盘超过 1 GiB。 |
| 撤权与停机 | 已撤销两个普通项目授权及凭据。原实例的 `token revoke` 返回 `revoked`，持久化停机回执匹配且无失败。独立核对 `status=stopped`（退出码 6）、`stop=not_running`、端点和 WAL/SHM 已消失。三套专用槽位 `CredReadW=1168`。精确释放本轮空闲测试桥后进程数为 0。分别在启动后 623 秒确认停机回执、646 秒完成状态与凭据检查。 |

## Codex 用户级配置只读对账

| 候选来源 | 可确认事实与边界 |
| --- | --- |
| 工作区信任登记 | [上轮合成预检](phase-1e-codex-native-precheck.md)亲见 App 要求信任，负责人点击后新增该精确工作区的用户级条目。本轮复用同一已信任工作区，开始前该条目已存在，事后仍在。没有新增信任操作的证据，不能把本轮摘要差异归因给上轮已确认的登记。 |
| 客户端自行写入或更新 | 本轮结束时的文件写入时间落在 Daemon 启动后约 169 秒、首个本轮 Codex 聊天创建前约 4 秒。安装包复核仍为 `26.1201.5006.0`。时间接近客户端操作，单凭时间和安装包版本无法识别是客户端自行保存、运行时更新，还是其他写入。 |
| 其他配置变化 | 比对所见全局 MCP 服务名集合一致，且没有本轮测试服务名。Codex 项目配置已按试用前的副本恢复，Antigravity 测试 MCP 已禁用。之后该用户级文件又有较新的写入时间，现有相邻备份无一匹配所记录的试用前摘要。未能取得 Sysmon 通道记录，Security 文件审计通道不可访问。缺少匹配的前镜像或作者审计，**具体字段和写入来源均未确认**。只读对账未修改或还原用户级配置。 |

[脱敏结构化证据](evidence/phase-1e-cross-vendor-handoff-windows.sanitized.json)保留审批证据类型、结果、时间和核销状态。公开件省略正文、标题、原始截图、机器路径、用户配置内容、客户端聊天 ID 及本机实例和凭据标识。

## 验收边界

Phase 1D/1E 整体仍为 PARTIAL。此轮覆盖一次受监督的 Windows App 单向真实交接，使用新建试用项目。Antigravity → Codex 真实反向交接、恢复和长时运行未执行。Codex 用户级配置差异归因待确认，参见[风险登记](phase-1e-risk-register.md)。有限自举、正式自举、长期无人值守、实际受管与旧快照/线上恢复及 Phase 2 仍维持原有门禁。
