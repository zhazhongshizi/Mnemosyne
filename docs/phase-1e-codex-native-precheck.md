# Phase 1E · Windows Codex 官方 App 原生合成预检

2026-12-10，负责人接受**限定范围 PASS**。范围为项目级 MCP、人工拒绝写入、逐次批准合成写入、撤权后的独立只读交接及清场。只读调用逐次人工点击未得到独立确认。

## 基线和隔离

- Windows x86_64。安装的 Codex App 包版本为 `26.1201.5006.0`，内置 CLI `0.174.0-alpha.17`，独立 CLI `0.173.0`。预检运行在 App 的本地聊天中。
- 源码基线为 `1f023c182befb3906a78bb4dc6099e9c0dce4507`。复用 [Antigravity 原生试用](phase-1e-native-real-trial.md)的 Windows 二进制，复制后 SHA-256 为 `388a32933c03483664f55c2a288582b87726bcfbc0ba9121f813688471ba41e5`。两基线间运行源码与锁定依赖无差异。
- 负责人在独立 PowerShell 启动服务。使用全新私有 NTFS 数据与运行目录、单合成项目、`127.0.0.1` 回环以及 Windows Credential Manager。普通凭据采用独立主体，启动后不到 780 秒由服务端强制失效。停写线为 12 分钟，停机线为 15 分钟。

## 观察和对账

| 验收项 | 结果 | 证据 |
| --- | --- | --- |
| 拒绝写入 | PASS | 负责人报告在 App 点击拒绝；官方聊天工具记录显示唯一一次 `memory_write` 失败。独立只读 MCP 回查为 0 条记录、无 checkpoint。 |
| 逐次批准写入 | PASS | 负责人报告分别批准 `memory_write` 与 `session_checkpoint`。官方聊天记录显示两次调用顺序正确、参数匹配、各成功一次。独立回读恰有两条记录，均为 rev 1，匹配正文哈希、写方主体和 `agent_report` / `unverified`。checkpoint 引用实际记忆 ID 和 rev 1，绑定独立合成提交 `00c91d6f5eadd68963cbe0545f0a3a12037485f6`。 |
| 独立只读恢复 | PASS | 撤销写方项目授权及凭据后，在同一个测试文件夹切换独立服务名、只读凭据并新开聊天。进程记录显示 Codex 拉起了不同的桥进程。官方聊天记录显示 `daemon_health → project_context → memory_get × 2 → memory_search` 均完成，该回合只记录了这五次工具调用。新聊天凭项目 ID 和检索线索，读回同一实例、`read` 权限、合成提交、未事先给出的记忆标记和下一步，中文检索命中 1 条。只读审批以所见工具轨迹归档，逐次人工点击保留为未确认。 |
| 安全停机与核销 | PASS | 两个普通授权已收回，凭据已撤销。对原实例执行 `token revoke`，持久化停机回执的失败列表为空。独立确认 `status=stopped`（退出码 6）、`stop=not_running`，端点、WAL、SHM 均已消失。三个本轮凭据槽的 `CredReadW` 均为 `1168`，精确释放两个空闲桥后本轮进程数为 0。启动后 564 秒已验证停机和凭据核销。 |
| 资源采样 | PASS | 停机前采样 WAL 1,396,712 B、数据及运行目录 1,434,123 B、剩余磁盘超过 1 GiB。采样均在 16 MiB WAL、64 MiB 总占用预算内。 |

停机核对最初把 `token revoke` 的正常响应状态 `revoked` 按 `stopped` 检查。后续用原实例停机回执、独立状态和定点凭据核销确认结果，未重发撤销命令。

## Codex 工作区信任登记

项目级配置位于 `.codex/config.toml`。即使上层是历史已信任的空合成项目，App 为本轮工作区打开文件夹时仍要求确认。负责人点击信任后，Codex 在用户级 `config.toml` 中登记了该工作区的精确信任项。此后复核的用户级配置摘要相同。写方撤权后复用这个已信任文件夹开独立只读聊天，省掉第二次信任登记。清场时仅禁用本轮项目 MCP 并移除有效选择器，保留负责人点击产生的信任记录。

[脱敏结构化证据](evidence/phase-1e-codex-native-precheck-windows.sanitized.json)保留验证口径、工具终态和清场状态，省略本机路径、聊天 ID、端口、凭据选择器及原始截图。负责人随后单独批准并验收 [Codex → Antigravity 原生真实交接](phase-1e-cross-vendor-handoff.md)，范围限于单向受控交接。整体 Phase 1D/1E 仍为 PARTIAL。
