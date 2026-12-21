# Mnemosyne

Mnemosyne 让不同厂商的 Agent 在用户授权下共享本地项目记忆。[Phase 1C.3](docs/phase-1c3.md)已独立通过合成数据验收，并保留历史合并到 `main`。本阶段覆盖项目隔离检索、记忆归档／删除、证据核验、手动 checkpoint 和受控长停恢复。Phase 1D 已[完成限定范围验收](docs/phase-1d.md#主线合并收尾)并保留历史合并到 `main`：Windows 双官方 CLI 与双 Desktop App 的合成记忆交接主流程通过；其余平台与边缘场景仍为 NOT RUN / PARTIAL。真实数据、旧快照及线上恢复仍为 **NO-GO**。

Phase 1E 已合并限定合成安全加固、普通 Agent 凭据签发对账及依赖维护。Windows 已分别完成[无模型 MCP 受控试用](docs/phase-1e-controlled-real-trial.md)、[Antigravity App 原生真实试用](docs/phase-1e-native-real-trial.md)、[Codex App 合成预检](docs/phase-1e-codex-native-precheck.md)、`1f023c1` 上首次 **Codex 写入 → Antigravity 只读恢复**的单向原生真实交接（反方向未执行，[脱敏报告](docs/phase-1e-cross-vendor-handoff.md)）、同一私有 NTFS 持久化库的[跨启动与 26.46h 隔夜只读验证](docs/phase-1e-persistence-verification.md)（合成数据、正常停机）、`91acc0d` 上[首次有限真实自举](docs/phase-1e-limited-bootstrap.md)（写入阶段保留 `PASS WITH PROCEDURAL DEVIATION`，记录 Turbo 审批偏离），以及 `d9c92b5` 上对同一保留真实库的[跨停机只读恢复](docs/phase-1e-real-db-readonly-recovery.md)（全程 `Request Review` 逐次审批、业务记录零变更，限定范围 PASS，不覆盖首次写入偏离）。

[PR #11](https://github.com/zhazhongshizi/Mnemosyne/pull/11) 合并了限定合成范围的写入许可证（SQLite v13、控制 1.4）。[PR #12](https://github.com/zhazhongshizi/Mnemosyne/pull/12) 仅加固 CLI 测试就绪判定。历史 Windows 失败及后续 CI 见[阶段记录](docs/phase-1e.md#写入许可证与测试就绪判定)。[ADR-010](docs/adr/010-project-discovery.md) 的 `project_list` 已合入（PR #13）。B 批限定合成验收通过。Windows Codex CLI／Desktop 加载生成配置通过，桌面逐次审批及拒绝通过；Antigravity 在 B 批仅验证仓外导出、校验、直连和独立无秘密探针。Antigravity 自动安装关闭；Linux/macOS 官方客户端 NOT RUN。 [脱敏验收记录](docs/phase-1de-b-windows-local-acceptance.md)。

C 批在 Windows 三款官方客户端的限定合成验收通过：Codex CLI 需手动重载 MCP，Codex Desktop 需同工作区新开会话；Antigravity App 在硬截止后可由原会话下一次调用按需拉桥，空闲组的新桥触发动作未确认。三个参数仍默认关闭。 [C 批验收档案](docs/phase-1de-c-windows-local-acceptance.md)。

[B.1](docs/phase-1de-b1-windows-local-acceptance.md) 验证 Windows Antigravity 显式安装与只读恢复。工作区插件槽仍须独占，启动时自动安装保持关闭。agy CLI/ACP 会话未验收。

**[D 批 Windows 双 App 交接](docs/phase-1de-d-windows-local-acceptance.md)限定范围 GO**。在人工监督的隔离合成项目中，Codex 写入 → Antigravity 盲读、推导并写回 → Codex 新会话盲读，D1–D4 全部 PASS。D3 补齐显式写方插件，D4 正文摘要 4/4 匹配。整体 Phase 1D/1E 仍为 PARTIAL，未开放真实写入。

整体 Phase 1D/1E 仍为 **PARTIAL**。异常断电恢复、Linux/macOS 真实试用、开放真实写入、正式自举、长期无人值守、恢复及 Phase 2 维持原有门禁。实际受管恢复按决策 A 保持关闭。[Phase 1E 阶段记录](docs/phase-1e.md)

- [Phase 1C.3 独立终审](docs/phase-1c3-final-review.md) · [主线合并收尾](docs/phase-1c3.md#主线合并收尾)
- [Phase 1C.2 记忆事务](docs/phase-1c2.md) · [Claude 独立审查原件](docs/phase-1c2-review.md) · [Phase 1C.1 项目身份与授权](docs/phase-1c1.md) · [1C.1 独立复核](docs/phase-1c1-review.md)

- [本机运行、客户端验证与 CI](docs/development.md)
- [Phase 1B 守护进程与安全通信验收报告](docs/phase-1b.md) · [Phase 1A 存储与检索验证报告](docs/phase-1a.md)
- [Phase 0 验收报告](docs/phase-0.md) · [交叉审查报告](docs/phase-0-review.md) · [Phase 0 收尾报告](docs/phase-0-final.md)
- [平台与客户端兼容性](docs/compatibility.md)
- [架构决策记录](docs/adr/README.md) · [威胁模型](docs/security.md) · 许可证：[MIT + NO CLAUDE (MITNC-1.0)](LICENSE)。本版本仅按此协议授权，排除 Anthropic 及协议列明的关联方。此前已发布的版本沿用各自的许可。
- [架构基线](PLAN.md) · [开发规范](AGENTS.md)
