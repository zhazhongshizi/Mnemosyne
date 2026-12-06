# Phase 0 最终收尾与 GitHub CI 验收报告

> 报告日期：2026-12-06  
> 承接基线：Codex 初始提交 `d5f6cd5d74aafa66116c17cd88c36f6c76be5891` → Phase 0 收尾提交 `fe6789e9168e0b25b4c1c67a981e333e9a07d6ab`  
> 私有仓库：`https://github.com/zhazhongshizi/Mnemosyne`（Private）  
> 历史报告完整保留：[Phase 0 验收报告（Codex）](phase-0.md) · [Phase 0 独立交叉审查报告](phase-0-review.md)

---

## 1. 最终结论

**Phase 0 技术验收门禁已全部达成（4/4 原生 CI 与审计作业首次运行全绿）。**

- Windows x86_64、Linux x86_64、macOS ARM64 三个 Tier 1 原生 GitHub Actions runner 均已完成源码构建、格式化检查、Clippy（`-D warnings`）、Rust 单元测试与 `tests/probe.mjs` 协议/安全 smoke test，无交叉编译替代，无历史失败重试。
- `audit` 作业通过 `cargo deny check`（`advisories ok, bans ok, licenses ok, sources ok`）与 `cargo audit`（扫描 113 个依赖包、0 漏洞）。
- 负责人批准的 3 项 ADR（`001`、`006`、`007`）已落盘为 `accepted`；剩余 4 份 ADR（`002`、`003`、`004`、`005`）继续保持 `proposed`，**未擅自批准、未提前进入 Phase 1**。

---

## 2. 已落地的负责人批准决策与工程变更

### 2.1 已定案的 ADR（状态：`accepted`）

1. **[ADR-001 平台基线](adr/001-platform.md)**：保留 Windows x86_64、Linux x86_64、macOS ARM64 为 Tier 1；Linux CI 迁至 `ubuntu-24.04` 并与未来发行包 glibc 基线解耦；macOS ARM64 经原生 ARM64 runner（`macos-15`）验证。
2. **[ADR-006 本地通信与凭据管理](adr/006-security.md)**：保留受认证本机 HTTP 端点；将 `mnemosyne mcp` stdio 薄桥确立为标准接入路径之一；优先使用 OS 安全凭据存储并明确无桌面 Linux 的 `0600` 凭据文件/环境变量替代策略；WSL2 优先经 Interop 调用 Windows 原生薄桥（`mnemosyne.exe mcp`）；Daemon 保持数据库唯一所有权（Phase 0 仅定案设计，不提前实现生产薄桥）。
3. **[ADR-007 工程规范与依赖治理](adr/007-release.md)**：`MIT OR Apache-2.0` 双许可证（[LICENSE-MIT](../LICENSE-MIT)、[LICENSE-APACHE](../LICENSE-APACHE)、[Cargo.toml](../Cargo.toml)、[crates/probe/Cargo.toml](../crates/probe/Cargo.toml)）；Rust Edition 2024、初始工具链固定为 `1.96.0`、MSRV 严格依据依赖与实测结果；根目录 [deny.toml](../deny.toml) + CI `cargo-deny`/`cargo-audit`；第三方 GitHub Actions 全量 40 位 Commit SHA 锁定。

### 2.2 CI 工作流核验（[.github/workflows/native.yml](../.github/workflows/native.yml)）

- 全部第三方 Actions 均使用完整 Commit SHA 锁定，并明确区分 Action 自身运行时与测试 Node.js 运行时：
  - `actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803`（v6.1.0，Action 运行时：`node24`）
  - `actions/setup-node@249970729cb0ef3589644e2896645e5dc5ba9c38`（v6.5.0，Action 运行时：`node24`；显式配置测试用 **Node.js 24 LTS**）
  - `taiki-e/install-action@18101caa61cb89118e2ee749786f33c6d1f8a8cb`（v2.90.9，`composite` Action，默认开启校验和验证，用于安装 `cargo-audit` 与 `cargo-deny`）
- 只读仓库权限（`contents: read`），无付费 Runner，无真实 AI 账户 CI Secrets。

---

## 3. GitHub 托管 CI 实测证据

- **Actions Run ID**：`47615585272`
- **运行链接**：`https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47615585272`
- **被测 Commit SHA**：`fe6789e9168e0b25b4c1c67a981e333e9a07d6ab`
- **历史 CI 失败记录**：无（首次推送即 4/4 全部通过，无修复重试）

| 作业 | Runner 标签与实测镜像 | 实测 `rustc` Host / 架构 | 测试 Node.js | 关键实测输出 | Job ID / 结果 |
|---|---|---|---|---|---|
| `probe` — Windows x86_64 | `windows-2022`（镜像 `20261129.381.1`，Runner `2.338.2`） | `x86_64-pc-windows-msvc` | `v24.22.3` | `fmt`/`check`/`clippy -D warnings` 通过；`cargo test` `2 passed; 0 failed`；`node tests/probe.mjs` `PASS two wire clients...` | `145974865145` · **PASS** |
| `probe` — Linux x86_64 | `ubuntu-24.04`（镜像 `20261129.29.1`，Runner `2.338.2`） | `x86_64-unknown-linux-gnu` | `v24.22.3` | `fmt`/`check`/`clippy -D warnings` 通过；`cargo test` `2 passed; 0 failed`；`node tests/probe.mjs` `PASS two wire clients...` | `145974865120` · **PASS** |
| `probe` — macOS ARM64 | `macos-15`（镜像 `macos-15-arm64` `20261130.0572.1`，Runner `2.338.2`） | `aarch64-apple-darwin` | `v24.22.3` | `fmt`/`check`/`clippy -D warnings` 通过；`cargo test` `2 passed; 0 failed`；`node tests/probe.mjs` `PASS two wire clients...` | `145974865205` · **PASS** |
| `audit` — 依赖与许可审计 | `ubuntu-24.04`（Runner `2.338.2`） | Linux x86_64 | N/A（`composite`） | `cargo deny check`: `advisories ok, bans ok, licenses ok, sources ok`；`cargo audit`: 加载 1617 条通告、扫描 113 个依赖，0 漏洞 | `145974864963` · **PASS** |

---

## 4. 验收状态分类清单（PASS / FAIL / NOT RUN / DEFERRED）

### 4.1 PASS — 托管 CI（三平台原生 Runner + Audit）

- **Windows x86_64（`windows-2022`）**：原生编译、格式化、Clippy（`-D warnings`）、Rust 单测（2/2）、Wire MCP 协议与 401/403/404/405/413 负向安全 smoke test 全通过（Run `47615585272` / Job `145974865145`）。
- **Linux x86_64（`ubuntu-24.04`）**：原生编译、格式化、Clippy（`-D warnings`）、Rust 单测（2/2）、Wire MCP 协议与负向安全 smoke test 全通过（Run `47615585272` / Job `145974865120`）。
- **macOS ARM64（`macos-15-arm64`）**：原生 Apple Silicon 编译、格式化、Clippy（`-D warnings`）、Rust 单测（2/2）、Wire MCP 协议与负向安全 smoke test 全通过（Run `47615585272` / Job `145974865205`）。
- **供应链与许可审计（`audit`）**：`cargo deny check` 与 `cargo audit` 全通过（Run `47615585272` / Job `145974864963`）。

### 4.2 PASS — 本机实测（Windows x86_64 真机）

- **本机构建与协议测试**：Windows x86_64（`rustc 1.96.0`、`node v24.22.2`）运行全部 5 步基础检查通过。
- **双官方客户端共享同一本地探针实测**：
  - Codex CLI `0.173.0`（App Server）与 Antigravity CLI `1.5.25`（ACP v1 模型无关模式与 `--agy-turn` 真实模型回合，经标准 ACP `session/request_permission` 放行 `mcp_probe_probe_health`）均访问同一 Rust 探针并返回一致实例 UUID（详见 [phase-0-review.md](phase-0-review.md) 第 5–6 节）。
  - Antigravity CLI Headless `-p --output-format stream-json` + 工作区插件（`agy plugin validate --strict --json` 通过）+ `AGENTS.md` + Skill + `.agents/hooks.json`（`SessionStart`）实测通过。
- **仓库清洁度核验**：推送前扫描全部 Git 提交历史，确认不含 `mnemosyne-planning.zip`、无凭据/令牌/个人路径泄露（0 命中），`Cargo.lock` 无漂移，81 处文档相对链接 0 断链。

### 4.3 FAIL

- **本轮无 FAIL 项**（托管 CI 首次运行 4/4 通过，无历史失败；本机回归全部通过）。
  - 注：此前验证的 WSL2 NAT 模式下 guest 直接 `curl 127.0.0.1:<windows_port>` 失败属 WSL2 NAT 隔离特性，已通过 ADR-006（WSL2 Interop 原生薄桥）定案规避。

### 4.4 NOT RUN（仍未验证的事项）

- **Linux x86_64 与 macOS ARM64 真机官方客户端（Codex / Antigravity）实测**：托管 CI 仅验证原生构建、单测与 Wire 协议 smoke test，不含厂商账号或官方客户端实测。
- **Antigravity Desktop App UI 与 Codex Desktop App UI 直接挂载探针**：需人工在桌面端配置或授权修改全局配置。
- **纯 WSL2 原生构建与测试**：当前本机 WSL2 发行版未安装 Rust/Node 工具链。
- **Antigravity ACP `session/cancel` 取消与配额边界、AGY `PreToolUse`/`PostToolUse`/`Stop` Hook、Codex 插件/Hook 加载**。
- **本机直接运行 `cargo-deny` / `cargo-audit`**（已在托管 CI `audit` 作业中实跑通过；本机未预装且未擅自安装全局工具）。

### 4.5 DEFERRED（明确推迟至后续阶段）

- **Phase 1**：单逻辑 Daemon、生产级 `mnemosyne mcp` stdio 薄桥、OS 安全凭据存储与无桌面 Linux `0600` 凭据回退实现、WSL2 Interop 桥与路径规范化映射、SQLite/FTS5/迁移/一致性热备、Hyper header 超时与 TCP 连接上限、结构化脱敏审计日志、共享记忆 CRUD/修订冲突/项目隔离。
- **Phase 2–5**：自动工作记忆 Hooks、语义检索与可选加速后端、多 Agent 协作调度与隔离 worktree、可选 Tauri GUI、跨平台安装包与发行签名/老 glibc 矩阵。

---

## 5. 剩余四份 `proposed` ADR 待负责人确认事项

以下四份 ADR 仍保持 **`proposed`** 状态，进入 Phase 1 前建议负责人拍板：

1. **[ADR-002 单服务与本地传输](adr/002-transport.md)**：每数据目录单例锁原语与陈旧锁清理规则、受保护端点发现文件路径/权限（Unix `0600` / Windows ACL），以及 `mnemosyne mcp` 薄桥重连与版本协商细节。
2. **[ADR-003 SQLite 驱动、恢复和检索](adr/003-storage.md)**：确认优先验证 `rusqlite`（bundled SQLite + FTS5 + 在线备份 + 专用 DB 线程/有界通道）、中文无空格文本与代码符号检索策略（如 FTS5 `trigram` / `unicode61` + 精确/子串回退）及 WAL checkpoint 策略。
3. **[ADR-004 项目身份、证据和删除](adr/004-identity.md)**：认证主体与项目授权令牌粒度（主令牌 + 项目授权表 vs scoped token），以及“归档”与“物理清除历史”对审计 `events` 表和 `checkpoints` 的联动语义。
4. **[ADR-005 客户端能力及降级](adr/005-adapters.md)**：将 Antigravity 实测硬约束（插件工具全名 ≤ 64 字符、原生插件 `hooks.json` 置根目录、Hook 调用编译产物）纳入 Phase 1/2 插件契约，并确认 Codex App Server `experimentalApi` 变更时的回退策略。
