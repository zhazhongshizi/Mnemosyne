# Mnemosyne

Mnemosyne 让不同厂商的 Agent 在用户授权下共享本地项目记忆。[Phase 1C.3](docs/phase-1c3.md)已独立通过合成数据验收，并保留历史合并到 `main`。本阶段覆盖项目隔离检索、记忆归档／删除、证据核验、手动 checkpoint 和受控长停恢复。Phase 1D 已[完成限定范围验收](docs/phase-1d.md#主线合并收尾)并保留历史合并到 `main`：Windows 双官方 CLI 与双 Desktop App 的合成记忆交接主流程通过；其余平台与边缘场景仍为 NOT RUN / PARTIAL。真实数据、旧快照及线上恢复仍为 **NO-GO**。

Phase 1E 限定合成安全加固（`308d789`，基于已[独立终审](docs/phase-1e-final-review.md)的 `7ece556`）、普通 Agent 凭据签发对账（`0927352`）及 `serde` 依赖维护/文档同步（`d968b36`，[CI 48468073718](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48468073718) 4/4 PASS）已合并至 `main`。2026-12-09 在 `0927352` 上通过首次 Windows 单项目无模型 MCP 受控真实试用（[脱敏报告](docs/phase-1e-controlled-real-trial.md)）；2026-12-10 在 `d968b36` 上经两轮合成预检后通过首次 Windows Antigravity App（`2.39.0.0`）单项目受控原生真实记忆试用（**CONDITIONAL SCOPE PASS**，见[原生真实试用报告](docs/phase-1e-native-real-trial.md)与[Phase 1E 阶段记录](docs/phase-1e.md)）。整体 Phase 1D/1E 仍为 **PARTIAL**，实际受管恢复按 A 保持关闭；Codex 原生真实接入、Linux/macOS 真实试用、旧快照恢复、线上恢复、长期无人值守、正式自举及 Phase 2 仍 **NO-GO**。

- [Phase 1C.3 独立终审](docs/phase-1c3-final-review.md) · [主线合并收尾](docs/phase-1c3.md#主线合并收尾)
- [Phase 1C.2 记忆事务](docs/phase-1c2.md) · [Claude 独立审查原件](docs/phase-1c2-review.md) · [Phase 1C.1 项目身份与授权](docs/phase-1c1.md) · [1C.1 独立复核](docs/phase-1c1-review.md)

- [本机运行、客户端验证与 CI](docs/development.md)
- [Phase 1B 守护进程与安全通信验收报告](docs/phase-1b.md) · [Phase 1A 存储与检索验证报告](docs/phase-1a.md)
- [Phase 0 验收报告](docs/phase-0.md) · [交叉审查报告](docs/phase-0-review.md) · [Phase 0 收尾报告](docs/phase-0-final.md)
- [平台与客户端兼容性](docs/compatibility.md)
- [架构决策记录](docs/adr/README.md) · [威胁模型](docs/security.md) · 许可证：[MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE)
- [架构基线](PLAN.md) · [开发规范](AGENTS.md)
