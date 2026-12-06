# Phase 0 最终收尾与准入准备报告

> 报告日期：2026-12-06  
> 承接基线：Codex 初始提交 `d5f6cd5d74aafa66116c17cd88c36f6c76be5891` + Antigravity 独立交叉审查修复  
> 历史报告完整保留：[Phase 0 验收报告（Codex）](phase-0.md) · [Phase 0 独立交叉审查报告](phase-0-review.md)

---

## 1. 收尾结论

Phase 0 的全部**本地工程收尾任务**已完成并通过当前环境允许的全部检查与回归测试，变更已提交至本地 Git 分支 `main`（未创建远端仓库、未推送、未提前进入 Phase 1）。

**当前门禁状态：继续停留于 Phase 0，等待负责人授权创建私有 GitHub 仓库并触发三平台原生 CI + Audit 作业，同时审定剩余四份 `proposed` ADR。**

---

## 2. 已落地的负责人批准决策与收尾变更

### 2.1 已定案的 ADR（状态：`accepted`）

1. **[ADR-001 平台基线](adr/001-platform.md)**：
   - 保持 Windows x86_64、Linux x86_64、macOS ARM64 为 Tier 1。
   - Linux Tier 1 CI runner 从 `ubuntu-22.04` 迁移至 **`ubuntu-24.04`**，并将 CI 运行环境与未来发行包的 glibc 兼容基线解耦。
   - macOS ARM64 通过 GitHub Actions 原生 ARM64 runner（`macos-15`）验证，不以交叉编译替代。
2. **[ADR-006 本地通信与凭据管理](adr/006-security.md)**：
   - 保留受认证的本机 loopback HTTP 服务，并将 **`mnemosyne mcp` stdio 薄桥**确立为标准接入方式之一。
   - 优先使用 OS 安全凭据存储（Windows Credential Manager / macOS Keychain / Linux Secret Service），明确无桌面 Linux 的替代策略（`$XDG_RUNTIME_DIR` 或 `0700` 数据目录下的用户独占 `0600` 凭据文件、或受控进程环境变量；禁止写入项目文件/命令行参数/日志）。
   - WSL2 跨边界优先采用 WSL2 Interop 调用 Windows 原生薄桥（`mnemosyne.exe mcp`），不改防火墙、不改 WSL 网络模式、不扩大监听地址；Daemon 始终为数据库唯一所有权主体。
   - 本阶段仅定案设计，**未提前实现**生产级 stdio 薄桥与 OS 凭据库。
3. **[ADR-007 工程规范与依赖治理](adr/007-release.md)**：
   - 确立 **`MIT OR Apache-2.0`** 双许可证，新增根目录 [LICENSE-MIT](../LICENSE-MIT) 与 [LICENSE-APACHE](../LICENSE-APACHE)，并在 [Cargo.toml](../Cargo.toml) 与 [crates/probe/Cargo.toml](../crates/probe/Cargo.toml) 声明。
   - Rust Edition 2024，初始工具链固定为已验证的 `1.96.0`，MSRV 严格依据依赖与实测结果确定（当前 `1.96`），不宣称未经验证的更低版本。
   - 新增根目录 [deny.toml](../deny.toml)，配置 `cargo-deny`（Tier 1 三目标、许可白名单、禁止未知源与通配符、禁止 yanked、重复版本告警）并在 CI 接入 `cargo-deny` 与 `cargo-audit`。
   - 第三方 GitHub Actions 全部以完整 40 位 Commit SHA 锁定。

### 2.2 代码复核与 CI 工作流更新

- **未提交代码回归复核**：逐行复核 [crates/probe/src/main.rs](../crates/probe/src/main.rs)（`NeverSessionManager`、Unix `SIGTERM` + `SIGINT` 优雅关停、2 项单测）与 [tests/probe.mjs](../tests/probe.mjs)（401/403/404/405/413 负向安全检查、`antigravity()` 退出关闭 `stdin`、`finally` 清理防竞态、可选 `--agy-turn`），确认无回归、`Cargo.lock` 无意外改动。
- **[.github/workflows/native.yml](../.github/workflows/native.yml)**：
  - `probe` 矩阵覆盖 `windows-2022`（`x86_64-pc-windows-msvc`）、`ubuntu-24.04`（`x86_64-unknown-linux-gnu`）、`macos-15`（`aarch64-apple-darwin`）。
  - 明确区分 **Action 自身运行时**与**测试所用 Node.js 运行时**：
    - `actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803`（v6.1.0，Action 运行时：`node24`）
    - `actions/setup-node@249970729cb0ef3589644e2896645e5dc5ba9c38`（v6.5.0，Action 运行时：`node24`），显式安装并校验测试用 **Node.js 24 LTS** 运行 `tests/probe.mjs`。
  - 新增独立 `audit` 作业（`ubuntu-24.04`），使用 `taiki-e/install-action@18101caa61cb89118e2ee749786f33c6d1f8a8cb`（v2.90.9，`composite` Action，默认校验 checksum，零 Node 运行时依赖）安装并运行 `cargo deny check` 与 `cargo audit`。

---

## 3. 剩余四份 `proposed` ADR 待负责人确认事项

以下四份 ADR 严格保持 **`proposed`** 状态（未擅自批准），进入 Phase 1 前建议负责人确认其关键边界：

1. **[ADR-002 单服务与本地传输](adr/002-transport.md)**：
   - 确认每数据目录单例锁原语与陈旧锁清理规则（跨平台文件锁 + 进程存活探测）以及端点发现文件的路径与权限（Unix `0600` / Windows 当前用户独占 ACL）。
   - 确认与已批准 ADR-006 的衔接：Phase 1 `mnemosyne mcp` stdio 薄桥连接本机 Daemon HTTP 端点的重连、错误透传与版本协商边界。
2. **[ADR-003 SQLite 驱动、恢复和检索](adr/003-storage.md)**：
   - 确认 Phase 1 优先验证 `rusqlite`（bundled SQLite + FTS5 + 在线备份 API + 专用 DB 线程/有界通道）的决策门槛。
   - 确认中文无空格文本与代码符号检索策略（如 FTS5 `trigram` / `unicode61` + 精确/子串回退）及 WAL `busy_timeout` / checkpoint 策略。
3. **[ADR-004 项目身份、证据和删除](adr/004-identity.md)**：
   - 确认认证主体（principal）与项目范围授权的令牌粒度（单用户本机主令牌 + 显式项目授权表，还是按客户端/项目签发 scoped token）。
   - 确认“归档（逻辑删除）”与“清除历史（物理删除）”对审计 `events` 表和 `checkpoints` 的联动语义（保留脱敏 tombstone 还是彻底抹除）。
4. **[ADR-005 客户端能力及降级](adr/005-adapters.md)**：
   - 确认 Phase 1 插件打包与命名规范需满足实测约束：Antigravity 插件工具全名 `mcp_<plugin>_<server>_<tool>` ≤ 64 字符、原生插件 `hooks.json` 置根目录、Hook 命令调用编译产物避免 Windows `cmd /c` 引号差异。
   - 确认 Codex App Server 依赖 `experimentalApi: true` 时的回退路线（仅限测试驱动或 Phase 4 适配器按能力探测降级）。

---

## 4. 验收状态分类清单（PASS / FAIL / NOT RUN / DEFERRED）

### 4.1 PASS（已在本机 Windows x86_64 实测通过）

- **Rust 静态与编译检查**（Windows x86_64，`rustc 1.96.0` `x86_64-pc-windows-msvc`）：
  - `cargo fmt --all -- --check`
  - `cargo check --workspace --locked`
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`
- **Rust 单元测试**：`cargo test --workspace --locked`（2 passed, 0 failed：`require_hex_encoded_256_bit_token`、`probe_health_returns_instance_uuid`）。
- **MCP 协议与 HTTP 安全负向测试**：`node tests/probe.mjs`（Node `v24.22.2`）——双 Wire 客户端返回一致 UUID；缺失/空/错误/重复 `Authorization` → `401`；非法/null `Origin` 与非法/`localhost` `Host` → `403`；`GET`/`DELETE` → `405`；未匹配路径 `/other` → `404`；超 16 KiB 请求体 → `413`。
- **双官方客户端共享本地探针实测**：
  - 模型无关复测：`node tests/probe.mjs --codex "<codex.exe>" --agy "<agy.exe>"`（Codex CLI `0.173.0` + Antigravity CLI `1.5.25`）。
  - Antigravity 真实模型工具调用（[交叉审查报告](phase-0-review.md) 第 6 节）：`node tests/probe.mjs --codex "<codex.exe>" --agy "<agy.exe>" --agy-turn`（ACP v1 + 标准 `session/request_permission` 审批后调用 `mcp_probe_probe_health`，与 Wire/Codex 返回同一实例 UUID），以及 Headless `-p --output-format stream-json` + 工作区插件 + `agy plugin validate --strict --json` + `AGENTS.md` / Skill / `SessionStart` Hook 实测。
- **元数据、许可与工作区清洁度核验**：
  - `cargo metadata --locked` 核验 `mnemosyne-probe` 为 `MIT OR Apache-2.0`，全部 112 个传递依赖均满足 [deny.toml](../deny.toml) 许可白名单（`MIT`、`Apache-2.0`、`BSD-3-Clause`、`Unicode-3.0`），`Cargo.lock` 无变动。
  - 工作区敏感信息扫描（零凭据/令牌/个人目录/用户名/机器名泄露）；所有文档相对链接校验 0 断链；历史报告 [docs/phase-0.md](phase-0.md) 与 [docs/phase-0-review.md](phase-0-review.md) 完整保留。

### 4.2 FAIL

- **本轮无 FAIL 项。**
  - 注：WSL2 NAT 模式下从 Linux guest 直接 `curl 127.0.0.1:<windows_port>` 不通属操作系统 NAT 网络架构固有行为（已在 [phase-0.md](phase-0.md) 与 [phase-0-review.md](phase-0-review.md) 记录），方案已通过 ADR-006（WSL2 Interop 调用 Windows 原生薄桥）定案，未视为回归缺陷。

### 4.3 NOT RUN（受当前环境或授权边界限制）

- **GitHub Actions 三平台原生 CI（`probe` 作业）**：`windows-2022`、`ubuntu-24.04`、`macos-15` 尚未运行（无远端仓库与 Actions Run ID，待负责人授权建仓并推送）。
- **GitHub Actions 与本机供应链审计（`audit` 作业：`cargo deny check`、`cargo audit`）**：本机未预装 `cargo-deny` / `cargo-audit`（按规范未擅自安装全局工具），待 CI 运行或授权本机安装后取证。
- **Linux x86_64 与 macOS ARM64 原生构建、单测、Unix `SIGTERM` 关停与 Smoke Test**：当前仅在 Windows x86_64 实测，其余两平台待原生 CI Runner 执行。
- **Antigravity Desktop App UI 与 Codex Desktop App UI 直接挂载探针**：需用户授权修改桌面配置或人工 UI 审批。
- **纯 WSL2 原生构建与测试**：当前 WSL2 发行版未安装 Rust/Node 工具链。
- **Antigravity ACP `session/cancel` 取消与配额边界、AGY `PreToolUse`/`PostToolUse`/`Stop` Hook、Codex 插件/Hook 加载**。

### 4.4 DEFERRED（明确推迟至后续阶段，严禁 Phase 0 提前实现）

- **Phase 1**：单逻辑 Daemon、生产级 `mnemosyne mcp` stdio 薄桥、OS 安全凭据存储与无桌面 Linux `0600` 凭据回退实现、WSL2 Interop 桥与路径规范化映射、SQLite/FTS5/迁移/一致性热备、Hyper header 超时与 TCP 连接上限、结构化脱敏审计日志、共享记忆 CRUD/修订冲突/项目隔离。
- **Phase 2**：自动工作记忆 Hooks（调用编译产物避免跨平台 shell 转义差异）、交接 Skill、去重/归档策略。
- **Phase 3**：语义检索、Embedding Provider（CPU / 可选 NPU）、索引重建与融合检索。
- **Phase 4**：多 Agent 任务/消息调度、租约/fencing、Codex/AGY 正式 Adapter 与隔离 Git worktree。
- **Phase 5**：可选 Tauri GUI、跨平台安装包、老 glibc 发行构建矩阵、代码签名、macOS 公证与更新渠道。

---

## 5. Git 工作区清洁度与提交说明

- 本地未追踪的原始压缩包 `mnemosyne-planning.zip` 继续保留在本地目录且**未纳入 Git 提交**。
- 全部 Phase 0 代码、ADR、许可证、`deny.toml`、CI 工作流与文档变更均已清理检查并提交至本地 `main` 分支；未配置远端、未推送、未发布。

---

## 6. GitHub 私有仓库与三平台原生 CI 验收准备

当前仓库状态：`git remote -v` 为空；本机已安装 `gh` CLI 且已处于已登录状态（具备 `repo` 与 `workflow` 权限），但依据 `AGENTS.md` 与任务授权边界，**未经负责人明确批准未执行建仓或推送**。

### 负责人授权后可执行的操作（两种方式任选其一）

- **方式 A（由负责人显式授权本 Agent 执行）**：回复确认私有仓库名称（例如 `Mnemosyne`）与所属账号/组织并明确授权“创建私有仓库、推送 `main` 并跟踪 Actions 运行”，本 Agent 将立即执行并把实际 Run ID、Runner 架构与三平台结果回填至本文与 [compatibility.md](compatibility.md)。
- **方式 B（负责人手动执行）**：
  ```sh
  gh repo create Mnemosyne --private --source=. --remote=origin --push
  gh run list --workflow=native.yml
  gh run watch
  ```

### 待回填的三平台原生 CI 实跑记录表

| 作业 / 平台 | Runner 标签 | 期望 Host | Actions Run ID | 结果 |
|---|---|---|---|---|
| `probe` / Windows x86_64 | `windows-2022` | `x86_64-pc-windows-msvc` | *待运行回填* | **NOT RUN** |
| `probe` / Linux x86_64 | `ubuntu-24.04` | `x86_64-unknown-linux-gnu` | *待运行回填* | **NOT RUN** |
| `probe` / macOS ARM64 | `macos-15` | `aarch64-apple-darwin` | *待运行回填* | **NOT RUN** |
| `audit` / 依赖与许可审计 | `ubuntu-24.04` | `x86_64-unknown-linux-gnu` | *待运行回填* | **NOT RUN** |

> 取得上述 4 项作业全部绿灯证据并由负责人确认剩余 4 份 ADR（002/003/004/005）后，即可正式批准进入 **Phase 1（共享记忆 MVP）**。
