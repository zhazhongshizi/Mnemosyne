# Phase 0 独立交叉审查与补充验收报告

> 审查日期：2026-12-06  
> 审查基线：commit `d5f6cd5d74aafa66116c17cd88c36f6c76be5891`、`PLAN.md`、`AGENTS.md`  
> 原验收报告保留于 [docs/phase-0.md](phase-0.md)（未覆盖）

---

## 1. 总体评价

Codex 完成的 Phase 0 基线（`d5f6cd5`）**工程克制、边界清晰、诚实度高**：严格遵守 Phase 0 范围，未提前构建空壳 crate、SQLite、向量引擎、GUI 或多 Agent 调度器；安全默认值（仅绑定 IPv4 loopback、恒时 Bearer 比较、强制 Host/Origin 校验、16 KiB 请求体上限、并发信号量与 5 秒超时）设计扎实；原验收报告对“配置/ACP 连接成功 ≠ 模型工具调用成功”以及托管 CI 未运行的披露准确。

经独立代码审计、锁依赖与 `rmcp 3.12.1` 源码核验、官方文档核对以及 Windows x86_64 实测补充验证，本轮发现 **1 项高危 CI 阻塞缺陷**、**4 项中危实现/测试/文档缺陷**与 **若干 Phase 1 架构/ADR 风险项**。除需要项目负责人裁决的平台基线与架构决策外，所有已核实的 Phase 0 缺陷均已修复并附实测回归证据。

在 Antigravity 专项验证方面，本轮在**未修改任何全局配置、未读取/提取厂商凭据、未绕过官方权限审批**的前提下，通过官方 `agy 1.5.25` 完成了 **ACP 真实模型回合调用 `probe_health`** 与 **Headless `-p` 工作区插件调用 `probe_health`** 两条实测闭环，实证 Codex App Server、Antigravity ACP、Antigravity Headless 与 Wire 客户端均可访问同一受认证 Rust 探针并返回完全一致的实例 UUID；同时实测验证了 `AGENTS.md`、Skill、Plugin 校验器与 `SessionStart` Hook 的真实行为，纠正了文档中关于工作区 `.agents/mcp_config.json` 与插件工具名长度上限的关键偏差。

**门禁结论：仍停留在 Phase 0，暂不进入 Phase 1。** 原因：三个 Tier 1 平台的 GitHub Actions 原生 runner 仍为 `NOT RUN`（无远端仓库与 Actions run 证据），且 7 份 ADR 均为 `proposed`（含 `ubuntu-22.04` 即将退役、许可证与静态凭据注入策略等需负责人拍板的事项）。

---

## 2. 已确认的正确设计

经独立审阅源码、[`rmcp 3.12.1`](https://docs.rs/rmcp/3.12.1/rmcp/) `streamable_http_server/tower.rs` 与 `Cargo.lock`，以下设计确认合理且应保留：

1. **Workspace 极简化与许可证纯净**：仅包含单一可运行 crate `crates/probe`（`resolver = "3"`、`edition = "2024"`、`rust-version = "1.96"`），无空壳目录。经 `cargo metadata --locked` 核验全部 112 个传递依赖均为宽松许可证（MIT / Apache-2.0 / BSD-3-Clause / Unlicense / Zlib / Unicode-3.0），无 GPL/AGPL-only 传染性依赖。
2. **协议与传输边界清晰**：直接采用官方 Rust SDK `rmcp =3.12.1`（精确锁版本）提供无会话状态的 Streamable HTTP（`legacy_session_mode(false)`、`json_response(true)`），同一进程由启动时生成的 UUID v4 标识，不混淆服务实例身份、MCP 会话 ID 与厂商会话 ID。
3. **HTTP 防护层实测有效**：
   - `guard` 中间件先于 `rmcp` 服务执行，未认证请求立即返回 `401`（不消耗并发信号量、不读取请求体、不返回 CORS 头）。
   - `rmcp` 层按 `with_allowed_hosts([address.to_string()])` 严格限定为 `127.0.0.1:<port>`（连 `localhost:<port>` 亦拒绝返回 `403`），配合 `enforce_origin_validation()` 拒绝任何携带 `Origin`（含 `Origin: null`）的跨源请求。
   - `with_max_request_body_bytes(16 * 1024)` 在流式读取阶段强制执行（不依赖 `Content-Length`），超限返回 `413`。
4. **跨平台核心洁癖**：`crates/probe/src/main.rs` 零 OS 专有硬编码路径/盘符/shell 拼接；`tests/probe.mjs` 仅依赖 Node 标准库，使用 argv 列表拉起进程并隔离临时目录。
5. **未来扩展性评估（Phase 1–4 演进基础）**：
   - 当前 `StreamableHttpService` + `axum::Router` 结构易于在 Phase 1 演进为 `apps/daemon`，将领域服务（`crates/core` / `crates/storage` / `crates/memory`）注入 `Arc<AppState>`，并使 `mnemosyne mcp` stdio 薄桥与 HTTP 入口共享同一领域与鉴权逻辑。
   - 保持 `crates/probe` 无 SQLite、无厂商 SDK 依赖，可确保 Phase 1 单写入者（专用 DB 线程 + 有界通道）和 Phase 4 Adapter 边界不被早期耦合污染。

---

## 3. 发现的问题及严重程度

### 3.1 高危（High）

| 编号 | 位置 | 问题描述与影响 | 处理状态 |
|---|---|---|---|
| **H-1** | `.github/workflows/native.yml:22` | 锁定 `actions/checkout@11bd7190...`（**v4.2.2**，基于 `node20`）。Node.js 20 已于 2026-04 EOL，GitHub 托管 runner 已于 **2026-09-23 移除 Node.js 20** 并强制转向 Node 24。该工作流一旦推送到 GitHub，会在第一个 step 直接失败，阻塞全部三平台 Tier 1 CI 门禁。 | **已修复**（升级锁定至 `v6.1.0` / Node 24） |

### 3.2 中危（Medium）

| 编号 | 位置 | 问题描述与影响 | 处理状态 |
|---|---|---|---|
| **M-1** | `.github/workflows/native.yml:15`、`docs/adr/001-platform.md` | `ubuntu-22.04` 托管镜像已于 **2026-09-17 进入正式弃用期**，将于 **2027-04-17 彻底退役**。继续将其作为长期 Tier 1 runner 存在排队延迟与数月后断档风险。因涉及 ADR-001 Linux 最低基线（glibc 2.35 vs 2.39），未经负责人确认不得擅自变更。 | **待负责人确认**（已在建议中列出迁往 `ubuntu-24.04` 或容器化构建发行版方案） |
| **M-2** | `crates/probe/src/main.rs:100,112` | (1) 已禁用会话（`legacy_session_mode(false)`）却仍实例化 `LocalSessionManager`（分配无用会话表），应使用 `rmcp` 专用的 `NeverSessionManager` 在类型层保证无状态；(2) 优雅关停仅监听 `ctrl_c()`（`SIGINT`），忽略 Unix `SIGTERM`，导致 Linux/macOS 上 `child.kill()` 或系统服务管理器停止进程时 `shutdown.cancel()` 不会执行（在 Phase 1 接入 SQLite WAL 后将影响安全落盘）。 | **已修复** |
| **M-3** | `tests/probe.mjs:126-195` | (1) 仅测 `{ Authorization: '' }`（空值头），未测完全缺失 `Authorization`、重复 `Authorization` 头、`Origin: null`、`Host: localhost:<port>`、非 POST 方法（`GET`/`DELETE` → `405`）及未匹配路径（`404`）；(2) `antigravity()` 未调用 `child.stdin.end()`，在 Windows 上直接 `child.kill()` 易遗留 `--process-per-session` 孤儿 worker；(3) `finally` 清理对已退出子进程无 `exitCode`/`signalCode` 判空，存在竞态挂起风险。 | **已修复** |
| **M-4** | `docs/compatibility.md:29-30` | 原文档称“CLI 支持工作区 `.agents/mcp_config.json`、`serverUrl` 与 headers”。经 `agy 1.5.25` 实测：(1) `agy mcp list` **不识别**独立 `.agents/mcp_config.json`，工作区级 MCP 需经 `.agents/plugins/<name>/mcp_config.json` 打包；(2) 官方推荐键已为 `url`（兼容旧键 `serverUrl`）；(3) 插件工具名按 `mcp_<plugin>_<server>_<tool>` 拼接且受 **64 字符硬上限**限制，超长会静默丢弃工具。 | **已修复文档** |

### 3.3 低危与 Phase 1 架构技术债（Low / Advisory）

| 编号 | 位置 | 问题描述与建议 |
|---|---|---|
| **L-1** | `crates/probe/src/main.rs`、`docs/security.md` | `axum::serve` 未配置 HTTP/1.1 header 读取超时与 TCP 并发连接上限（Slowloris / FD 耗尽风险，仅靠请求级信号量与 5 秒 handler 超时保护）。Phase 0 威胁模型已将其列为残余风险，Phase 1 Daemon 必须显式配置 hyper header timeout 与连接上限。 |
| **L-2** | `crates/probe/src/main.rs:61-71` | 服务端内嵌测试专用 `x-mnemosyne-probe-receipt` 旁路日志逻辑，且仅检查 `status == 200`（不区分 `initialize` / `tools/list` / `tools/call`）。Phase 1 正式 Daemon 应移除测试专用魔术头，改为结构化脱敏审计日志（含方法名与 `correlation_id`）。 |
| **L-3** | `.github/workflows/native.yml` | 原工作流未显式校验 runner 上的 Node.js 主版本（`docs/development.md` 要求 Node 22+）。**已修复**（新增 `node -v` ≥ 22 断言）。 |
| **L-4** | `docs/adr/001`–`007` 审查 | 7 份 ADR 篇幅极精简（每份仅 7 行），缺少 `PLAN.md §11.1` 要求的“约束/后果/验收门槛细节”及若干关键盲区，详见第 3.4 节。 |

### 3.4 七份 ADR 独立审计结论

1. **ADR-001（平台与分发）**：遗漏 `ubuntu-22.04` 2026-09 弃用 / 2027-04 退役时间表；未明确 Linux 发行版是否采用 `ubuntu-24.04`（glibc 2.39）或 musl / 容器化旧 glibc 构建。
2. **ADR-002（单服务与传输）**：未明确 Windows / Linux / macOS 的单例锁实现原语（如 `fd-lock` / 文件锁 + 存活探测防陈旧锁）及端点发现文件权限（Unix `0600` / Windows ACL）；未给出 WSL2 NAT 模式下零防火墙跨边界方案（见第 7 节）。
3. **ADR-003（SQLite 与检索）**：倾向 `rusqlite`（bundled SQLite + FTS5 + 在线备份）合理，但未明确“中文无空格分词”的技术候选（如 FTS5 `trigram` tokenizer、`unicode61` + 精确/子串回退，或自定义分词器），以及 WAL `busy_timeout` 与检查点（`PRAGMA wal_checkpoint`）策略。
4. **ADR-004（身份、修订与删除）**：未定义认证主体（principal）与项目授权令牌的映射关系（单全局令牌 vs 按客户端/项目签发 scoped token），也未明确“硬删除/物理清除”对审计 `events` 表和历史 `checkpoints` 的联动边界（保留脱敏 tombstone 还是彻底抹除）。
5. **ADR-005（客户端能力）**：缺少 Antigravity 工具命名 64 字符上限、原生插件 `hooks.json` 必须位于插件根目录（不可放 `hooks/hooks.json`）、Windows Hook 经 `cmd /c` 执行导致引号转义差异等实测约束；也未覆盖 Codex App Server `experimentalApi: true` 依赖风险（非稳定 API 变更时需回退标准 MCP 或 CLI）。
6. **ADR-006（安全与输入）**：**存在一项重要 Phase 1 盲区**——Codex 支持 `bearer_token_env_var` 避免凭据落盘，但 Antigravity 的 `mcp_config.json` 若采用 HTTP 静态 `headers`，会把明文 bearer 写入配置文件。ADR-006 应明确：Phase 1 中 Antigravity 应优先使用薄 stdio 桥（`mnemosyne mcp`）从 OS 凭据存储动态读取令牌，而非在 JSON 中明文保存长期令牌。
7. **ADR-007（工具链与发布）**：`rust-toolchain.toml` 锁死 `1.96.0` 且 `rust-version = "1.96"`，需确认这是“开发锁定版”还是“长期 MSRV 承诺”；此外 `PLAN.md` 提及的依赖安全审计（如 `cargo-audit` / `cargo-deny`）尚未在 ADR-007 中定案。

---

## 4. 已完成的修复

遵循“仅修复经验证的 Phase 0 缺陷、不做无关重构、不改变核心架构”原则，本轮实施了以下最小修复：

1. **[.github/workflows/native.yml](../.github/workflows/native.yml)**：
   - 将 `actions/checkout` 从已失效的 `v4.2.2`（Node 20）更新为 SHA 锁定的 `v6.1.0`（`d23441a48e516b6c34aea4fa41551a30e30af803`，Node 24）。
   - 在原生环境检查步骤中补充 `node -v` 存在性与主版本 ≥ 22 校验。
2. **[crates/probe/src/main.rs](../crates/probe/src/main.rs)**：
   - 将 `LocalSessionManager` 替换为 `NeverSessionManager`，在类型层保证无状态且消除无用会话表分配。
   - 新增跨平台 `shutdown_signal()`，在 Unix 上同时处理 `SIGINT` 与 `SIGTERM` 触发 `shutdown.cancel()`。
   - 扩充 Rust 单元测试（覆盖 65 字符/尾随空格/大小写十六进制令牌及 `Probe::probe_health()` 返回值）。
3. **[tests/probe.mjs](../tests/probe.mjs)**：
   - 补齐负向安全与协议边界断言：完全缺失 `Authorization`（`401`）、重复 `Authorization` 头（`401`）、`Origin: null`（`403`）、`Host: localhost:<port>`（`403`）、`GET /mcp` 与 `DELETE /mcp`（`405`）、`POST /other`（`404`）。
   - 修复 `antigravity()` 退出时未关闭 `stdin` 导致潜在孤儿 worker 的问题，并修复 `finally` 清理对已退出子进程的竞态挂起。
   - 新增可选开关 `--agy-turn`（默认关闭，保持 `--agy` 零模型消耗），用于在已登录本机复现一次真实 ACP `session/prompt` 模型调用 `probe_health` 与 UUID 核对（通过标准 ACP `session/request_permission` 仅放行 `probe_health`）。
4. **[docs/compatibility.md](compatibility.md)**、**[docs/development.md](development.md)**、**[README.md](../README.md)**：同步补充 Antigravity 实测证据、配置/命名约束与交叉审查报告入口；完整保留原 [docs/phase-0.md](phase-0.md)。

---

## 5. 实际测试证据

### 5.1 三平台 Tier 1 验收矩阵

| 平台 | 实际 runner / 环境 | 原生编译 | 单元测试 | MCP 协议与安全测试 | Smoke / 客户端测试 |
|---|---|---|---|---|---|
| **Windows x86_64** | 本机 Windows x64（`rustc 1.96.0` `x86_64-pc-windows-msvc`、`node v24.22.2`）；GitHub `windows-2022` **NOT RUN** | **PASS**（本机 `fmt`/`check`/`clippy -D warnings`） | **PASS**（本机 2/2 passed） | **PASS**（本机 `node tests/probe.mjs`，覆盖双 Wire 客户端 + 全部 401/403/404/405/413 边界） | **PASS**（本机 Codex CLI `0.173.0` + AGY CLI `1.5.25` 共用同实例，含模型回合 UUID 一致） |
| **Linux x86_64** | GitHub `ubuntu-22.04`（无远端仓库，无 Actions run ID） | **NOT RUN** | **NOT RUN** | **NOT RUN** | **NOT RUN** |
| **macOS ARM64** | GitHub `macos-15`（无远端仓库，无 Actions run ID） | **NOT RUN** | **NOT RUN** | **NOT RUN** | **NOT RUN** |
| **WSL2（互操作专项）** | 本机 `archlinux`（Linux 6.18.33.2-microsoft-standard-WSL2 x86_64，无 rustc/cargo/node，`wslinfo --networking-mode` = `nat`） | **NOT RUN**（未安装工具链） | **NOT RUN** | **NOT RUN** | 跨边界 NAT `127.0.0.1` 不通（已复核环境，未改动防火墙/网络模式） |

### 5.2 本机回归命令与结果（Windows x86_64，2026-12-06）

- `cargo fmt --all -- --check` → **PASS**（exit 0）
- `cargo check --workspace --locked` → **PASS**（exit 0）
- `cargo clippy --workspace --all-targets --locked -- -D warnings` → **PASS**（exit 0）
- `cargo test --workspace --locked` → **PASS**（2 passed; 0 failed）
- `node tests/probe.mjs` → **PASS**（`PASS two wire clients returned the same instance UUID; auth, Host, Origin, method and size checks passed`）
- `node tests/probe.mjs --codex "<codex.exe>" --agy "<agy.exe>"` → **PASS**（模型无关模式：Codex 返回参考 UUID，AGY 完成 `mcp list`、ACP v1 协商、`session/new` 与服务端认证回执）
- `node tests/probe.mjs --codex "<codex.exe>" --agy "<agy.exe>" --agy-turn` → **PASS**（同一 Rust 探针进程下，Wire、Codex App Server 与 AGY ACP 真实模型回合三者返回完全一致的实例 UUID）

---

## 6. Antigravity 专项验证结果

全部测试在 Windows x86_64、`agy 1.5.25`、使用本机既有官方登录态（`agy models` 验证可用）且**不修改任何全局配置**的隔离临时 Git 工作区中完成：

| 验证项 | 结果 | 实测证据与技术细节 |
|---|---|---|
| **ACP 会话建立与能力协商** | **PASS** | `agy acp --stdio --process-per-session` 返回 `protocolVersion: 1`、`agentInfo: Antigravity ACP Server 1.5.25`、`mcpCapabilities.http: true`、`sessionCapabilities: {resume, close, load, list, additionalDirectories, fork}`，列出 4 种官方 `authMethods`。 |
| **ACP 模型主动调用 `probe_health` 与 UUID 核对** | **PASS** | 在 `session/new` 注入同一探针 HTTP MCP 端点及短期 Bearer 后发送单次最小 `session/prompt`。运行时触发标准 ACP `session/request_permission`（目标 `mcp_probe_probe_health`，选项 `allow_once`/`reject_once`），放行后模型完成调用（`status: completed`），探针记录 3 次 200 OK 认证请求（`initialize` / `tools/list` / `tools/call`），模型回复 UUID 与 Wire 客户端、Codex App Server **完全一致**（例如实测实例 `4bfd55aa-654c-48e5-a359-cd4cb75d1342`）。 |
| **Antigravity CLI Headless 模式（`-p`）** | **PASS** | 使用 `agy -p ... --output-format stream-json --print-timeout 90s --settings '{"permissions":{"allow":["mcp(*)"]}}'`（仅当前会话生效、不落盘、未使用 `--dangerously-skip-permissions`），`exit 0`，发出结构化 NDJSON 事件（`init` / `step_update` / `result`），模型主动懒加载 schema 并调用插件内 `probe_health`，返回与 Wire 一致的实例 UUID（实测 `898eb957-91c4-4417-9a49-64ff8b7d1a95`，服务端 3 次 200 OK 回执）。 |
| **Plugins 与 `agy plugin validate`** | **PASS** | 工作区 `.agents/plugins/mnem/`（含 `plugin.json`、`mcp_config.json`、`skills/`）通过 `agy plugin validate --strict --json`（exit 0）。实测发现关键约束：(1) 插件 MCP 工具按 `mcp_<plugin>_<server>_<tool>` 命名且总长上限 **64 字符**；(2) `plugin.json` 缺少 `version` 会在 `--strict` 下报 warning；(3) 原生插件 `hooks.json` 须置于插件根目录。 |
| **Skills 与 `AGENTS.md`** | **PASS** | Headless 实测中，模型按渐进式披露主动 `read_file` 读取 `.agents/plugins/mnem/skills/probe-guide/SKILL.md`；工作区根目录 `AGENTS.md` 中的 canary 规则在 Headless 回复中直接生效。 |
| **Hooks（`SessionStart`）** | **PASS** | 工作区 `.agents/hooks.json` 的 `SessionStart` 命令型 Hook 在 `agy -p` 启动时实际执行，收到完整 camelCase stdin JSON（含 `conversationId`、`workspacePaths`、`cwd`、`hookEventName`、`transcriptPath`、`artifactDirectoryPath`、`modelName`、`lastUserInput`、`rootConversationId`），并通过 `injectSteps[].systemMessage` 成功将内容注入会话并被模型读取。同时实测发现 Windows 经 `cmd /c` 执行 Hook 时复杂内联引号易被破坏，Phase 2 应固定调用二进制或独立脚本文件。 |
| **工作区独立 `.agents/mcp_config.json`** | **发现差异** | 实测 `agy mcp list` 未识别工作区 `.agents/mcp_config.json`；工作区级 MCP 应通过 `.agents/plugins/<name>/mcp_config.json` 打包，全局级使用 `~/.gemini/config/mcp_config.json`。 |
| **Antigravity App 接入可行性** | **架构可行 / UI 实测 NOT RUN** | Antigravity Desktop `2.38.0.0` 与 CLI 共用同一 Customization 发现体系（`~/.gemini/config/mcp_config.json`、工作区 `.agents/plugins/`、`AGENTS.md`）与统一本机认证层。当前桌面会话已直接证明根目录 `AGENTS.md` 自动加载及多路 MCP 服务正常挂载。但将 `mnemosyne-probe` 实际挂入桌面 App UI 需要修改全局 `~/.gemini/config/mcp_config.json` 或重载桌面工作区插件，**需要用户明确授权后执行**，当前保持 `NOT RUN`。 |

---

## 7. WSL2 NAT 模式通信边界与跨平台解决方案

实测确认当前本机 WSL2（`archlinux`，内核 `6.18.33.2-microsoft-standard-WSL2`）处于 `nat` 网络模式（guest `172.21.83.75`，默认网关 `172.21.80.1`）。在 NAT 模式下，WSL2 的 `127.0.0.1` 仅限 Linux VM 内部环回，无法访问 Windows 宿主 `127.0.0.1:<port>`。

遵循“**禁止自动监听 `0.0.0.0`/非环回网卡、禁止擅自修改 Windows 防火墙或 WSL 网络模式、禁止跨 OS 直接共用 SQLite WAL 文件**”的安全边界，提出分级、可维护的跨平台方案：

1. **模式 A（默认首选）：同环境运行**
   - 纯 Windows Agent 全部连 Windows Daemon；纯 WSL2 研发场景在 WSL2 内运行独立 Linux Daemon（使用 Linux 本地文件系统，禁止置于 `/mnt/c`）。零跨边界复杂度。
2. **模式 B（推荐跨边界方案，零防火墙/零公网暴露）：WSL2 Interop `stdio` 薄桥（`mnemosyne.exe mcp`）**
   - WSL2 原生支持通过 `binfmt_misc` + HVSocket/9P 通道直接启动 Windows PE 可执行文件并双向管道转发 `stdin`/`stdout`。
   - WSL2 内的 MCP 客户端配置 stdio 命令为宿主 `mnemosyne.exe mcp`（或轻量包装脚本）：`mnemosyne.exe` 实际运行在 **Windows 宿主网络命名空间**，直接通过 `http://127.0.0.1:<port>/mcp` 访问 Windows 单例 Daemon，并从 Windows 凭据存储读取令牌。
   - **安全与维护优势**：Daemon 保持纯 `127.0.0.1` 绑定；**无需修改 Windows 防火墙、无需切换 WSL 网络模式、无需暴露端口**；仍维持单一 Windows Daemon 唯一 SQLite 写入者；只需在 PAL 边界完成路径映射（如调用 `wslpath -w` / 规范化工作区注册表，不以绝对路径做跨环境项目主键）。
   - 对于 WSL 内仅支持 HTTP 的客户端，可在 WSL 内运行本机环回中继（监听 WSL `127.0.0.1:<ephemeral>`，底层经同一 interop stdio 管道或 `AF_VSOCK` 转发至 Windows 宿主桥），同样零防火墙改动。
3. **模式 C（用户显式可选）：WSL2 `networkingMode=mirrored`**
   - Windows 11 22H2+ 用户如自愿在 `%USERPROFILE%\.wslconfig` 开启 `networkingMode=mirrored` 并重启 WSL，则 Windows 与 WSL2 共享 `127.0.0.1` 环回；Mnemosyne 仅在 `doctor` 中检测并记录当前模式，绝不自动改写用户 `.wslconfig`。

---

## 8. 尚未验证的事项

以下项目在本轮受环境或授权边界限制，严格标记为 **`NOT RUN`**：

1. **GitHub Actions 三平台原生 runner 实跑**：`windows-2022`、`ubuntu-22.04`、`macos-15` 均无远端仓库推送与运行记录（推仓需用户授权）。
2. **Linux x86_64 与 macOS ARM64 真机/原生测试**：包括 Unix `SIGTERM` 优雅关停、文件权限与符号链接行为。
3. **Antigravity Desktop App UI 与 Codex Desktop App UI 直接接入 `mnemosyne-probe`**：需用户授权修改桌面 MCP 配置或人工在 UI 中添加并审批工具调用。
4. **Antigravity ACP `session/cancel` 取消语义与配额耗尽行为**、**AGY `PreToolUse`/`PostToolUse`/`Stop` Hook 退出语义**、**Codex 官方插件/Hook 加载**。
5. **纯 WSL2 原生构建测试**：当前 `archlinux` 发行版未安装 Rust/Node 工具链，本轮未私自安装。
6. **高并发 `429 Too Many Requests` 与 5 秒 `408 Request Timeout` 压测**（探针已实现逻辑，未在 `probe.mjs` 中构造人为阻塞测试）。

---

## 9. Phase 1 准入建议

**建议结论：有条件阻塞（Hold at Phase 0），满足以下 2 项前置条件后即可进入 Phase 1。**

### 进入 Phase 1 前必须完成（Blocking Gates）

1. **取得三平台原生 CI 绿灯证据**：经用户授权创建/关联 GitHub 仓库并推送后，触发 `.github/workflows/native.yml`，取得 Windows x64、Linux x64、macOS ARM64 三个原生作业的真实通过记录并回填 `docs/compatibility.md`。
2. **项目负责人确认关键 ADR 决策**：
   - **ADR-001**：确认 Linux Tier 1 CI runner 是否直接迁往 `ubuntu-24.04`（规避 `ubuntu-22.04` 2027-04 退役），以及是否要求兼容旧 glibc。
   - **ADR-006**：确认 Phase 1 Antigravity 接入采用薄 stdio 桥（`mnemosyne mcp`）以彻底避免 Bearer 令牌明文写入 `mcp_config.json`。
   - **ADR-007**：确认仓库开源许可证、长期 MSRV 策略与依赖审计工具选型（如 `cargo-audit` / `cargo-deny`）。

### 可并行或带入 Phase 1 初期完成（Non-Blocking Follow-ups）

- 在用户授权下完成一次 Antigravity Desktop App 与 Codex Desktop App 实机接入 `mnemosyne-probe` 的 UI 留证。
- 在 Phase 1 拆建 `crates/storage` 前，先补全 ADR-002（单例锁/端点发现/WSL interop 桥）、ADR-003（中文 FTS5/精确回退策略）与 ADR-004（scoped token 与硬删除边界）的详细设计。
