# Mnemosyne

Mnemosyne 是一个本地优先、跨平台、与模型厂商解耦的 Agent 共享工作记忆与协作中间层，让 Codex、Antigravity 等不同官方客户端在用户授权下共享项目记忆，不替代官方 Runtime，也不修改第三方客户端。

## 当前状态（2026-12-26）

- **代码基线**：PR #26 合并提交 `fd18bcf`（PR 头 `139be00`），SQLite `v14`、控制协议 `1.5`、端点 schema `2`。已合入 Phase 1C.3 合成核心、Phase 1D 限定主流程，以及 Phase 1D/1E 的 A/B/B.1/C/D 与 E.1–E.3d 合成交付（含 `project_list`、受控写保护与短期许可证、工作区配置、`stdio` 桥生命周期、定向启停与只读概览、`daily` 单端/同库双端只读停启与换证对账）。
- **最新验收与 CI**：
  - **E.3d Windows 双端 Desktop 人工验收（PASS，隔离合成 `file`）**：在 `fd18bcf` 上完成 Codex Desktop `26.1218.6710.0` 与 Antigravity Desktop `2.43.0.0` 同工作区盲读、人工拒绝 `memory_list` 及拒绝后批准 `project_context` 三项实测，并与合成验收矩阵分列证据等级；见[脱敏人工报告](docs/phase-1de-e3d-desktop-windows.md)与[合成验收矩阵](docs/phase-1de-e3d-synthetic-acceptance.md)。
  - **PR #26 远端 CI**：[Run 51545955447](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/51545955447)（头 `139be00`）整体 `failure`——Windows (`windows-2022`)、Linux (`ubuntu-24.04`) 与依赖审计 `success`，macOS ARM64 (`macos-15`) 因 runner 容量不足 `cancelled`。负责人仅对 #26 给予单次豁免，**原生 macOS ARM64 验证仍缺**。
- **现行门禁（未放行）**：
  - 整体 **Phase 1D / 1E 仍为 PARTIAL**，历史限定验收结论与偏离记录原样保留。
  - E1 实际受管恢复按[决策 A](docs/phase-1e-recovery-decision.md) **保持关闭**；**Phase 2–5 未批准**（无实现授权）。
  - 异常断电恢复、旧快照/线上恢复、Linux/macOS 官方客户端与原生钥匙串实测、开放真实写入、正式自举与长期无人值守维持原有门禁。

## 接下来

优先让两个 Desktop 在已有项目根读取同一份真实记忆。当前双读者仅支持 `file`，历史库也缺少可直接复用的停机交接。下一步建议并行做旧库离线预检与 Windows Credential Manager 合成验证，尚未授权真实接入。

## 文档导航

- **路线与规划**：[产品路线修订稿](docs/product-roadmap.md) · [项目开发计划（PLAN）](PLAN.md) · [开发代理规范（AGENTS）](AGENTS.md) · [下一阶段开发任务](docs/next-developer-tasks.md)
- **近期试用与调研**：[有限只读真实试用方案](docs/limited-readonly-trial.md) · [记忆与协作机制调研](docs/memory-collaboration-research.md)
- **运维、兼容与架构**：[本机运行、运维与 CI](docs/development.md) · [平台与客户端兼容性](docs/compatibility.md) · [架构决策记录（ADR-001～012）](docs/adr/README.md) · [威胁模型](docs/security.md)
- **阶段记录与验收归档**：
  - [Phase 1E 安全验收、E.1–E.3d 交付与真实试用索引](docs/phase-1e.md) · [风险登记](docs/phase-1e-risk-register.md)
  - [Phase 1D 双官方客户端集成](docs/phase-1d.md) · [D 批 Windows 双 App 合成交接](docs/phase-1de-d-windows-local-acceptance.md) · [E.3d Windows 双端 Desktop 人工验收](docs/phase-1de-e3d-desktop-windows.md)
  - 早期阶段基线：[Phase 1C.3](docs/phase-1c3.md)（[独立终审](docs/phase-1c3-final-review.md)）· [Phase 1C.2](docs/phase-1c2.md)（[独立审查](docs/phase-1c2-review.md)）· [Phase 1C.1](docs/phase-1c1.md)（[独立复核](docs/phase-1c1-review.md)）· [Phase 1B](docs/phase-1b.md) · [Phase 1A](docs/phase-1a.md) · [Phase 0](docs/phase-0.md)
- 早期复核：[1B 加固](docs/phase-1b-hardening.md) · [Phase 0 交叉审查](docs/phase-0-review.md) · [Phase 0 收尾](docs/phase-0-final.md)

## 许可证

许可证：[MIT + NO CLAUDE (MITNC-1.0)](LICENSE)。本版本仅按此协议授权，排除 Anthropic 及协议列明的关联方。此前已发布的版本沿用各自的许可。
