# 本地开发与复测

在仓库根目录运行。构建需要 Rust 1.96.0、平台原生链接器，以及首次下载锁定依赖的网络条件。安装 rustup 后会按根目录工具链文件选择 rustfmt 和 Clippy。协议及客户端测试另需 Node.js 22 或更新版本，只使用 Node 标准库。

```sh
cargo fmt --all -- --check
cargo check --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
node tests/probe.mjs
cargo run --release --locked -p mnemosyne-storage --example phase1a_bench
```

测试脚本从 Cargo 的 JSON 输出获得二进制路径，生成一次性的随机 bearer，启动一个子进程。两个独立协议客户端分别执行初始化、发现工具与调用，再比较两个实例 UUID。测试也覆盖未认证、错误凭据、Host、Origin 和请求大小。脚本结束时关闭测试进程。自动化需要本机 TCP 双向访问；受限沙箱可能拒绝连接。

## 从 Codex 官方 runtime 复测

```sh
node tests/probe.mjs --codex "<Codex 原生可执行文件路径>"
```

必须传入原生可执行文件或 PATH 上的原生命令。脚本使用临时工作目录和独立 CODEX_HOME、进程级 MCP 配置；依次执行 App Server initialize、mcpServerStatus/list、临时只读 thread/start、mcpServer/tool/call，核对 UUID。未创建模型 turn。Windows 上的 npm 包装脚本可以通过包内自带的原生程序替代。失败信息按操作返回，真实桌面 UI 需单独验收。[App Server 协议](https://learn.chatgpt.com/docs/app-server)

## 与 Antigravity CLI 共用同一实例

```sh
node tests/probe.mjs --codex "<Codex 原生可执行文件路径>" --agy "<agy 原生可执行文件路径>"
```

也可以只传 `--agy`。默认情况下脚本不发送 `session/prompt`（零模型消耗、无需账号登录）：脚本为 `agy` 创建临时用户目录和项目，使用独立 MCP 配置运行 `agy mcp list`，随后通过 `agy acp --stdio --process-per-session` 协商 ACP v1 和 HTTP 能力，在 `session/new` 中传入同一地址和认证头，并核对 Rust 服务发出的固定回执。

若本机已完成官方 `agy` 登录且希望用一次最小模型回合验证真实工具调用与 UUID 一致性，可追加 `--agy-turn`：

```sh
node tests/probe.mjs --codex "<Codex 原生可执行文件路径>" --agy "<agy 原生可执行文件路径>" --agy-turn
```

`--agy-turn` 使用当前用户已登录的官方 `agy` 认证，发送单次最小 `session/prompt`，仅在标准 ACP `session/request_permission` 请求目标为 `probe_health` 时返回 `allow_once`，并断言工具调用完成且返回与参考客户端/Codex 一致的实例 UUID。

## Phase 1B 本地守护进程、CLI 与 `mnemosyne mcp` 薄桥

使用临时隔离数据目录即可在本机体验完整单实例生命周期、凭据轮换与 `stdio` 薄桥（无需任何 AI 账号）：

```sh
cargo run --locked -p mnemosyne-cli -- --data-dir ./tmp-dev-data --json start
cargo run --locked -p mnemosyne-cli -- --data-dir ./tmp-dev-data --json status
cargo run --locked -p mnemosyne-cli -- --data-dir ./tmp-dev-data --json doctor
cargo run --locked -p mnemosyne-cli -- --data-dir ./tmp-dev-data --json token rotate
cargo run --locked -p mnemosyne-cli -- --data-dir ./tmp-dev-data --json stop
```

Phase 1C.1 起，可信本机管理员使用 `mnemosyne --data-dir <数据目录> mcp --admin-probe` 复测 Phase 1B 探针。为 Agent 签发独立测试凭据后，配置 `mnemosyne --data-dir <数据目录> mcp --agent-credential <凭据选择器>`。两个模式都只在 stdout 输出 JSON-RPC。WSL2 可经 Interop 调用宿主二进制。见[身份管理命令和授权范围](phase-1c1.md#管理与-agent-接口)。

Phase 1B.1 起，`--runtime-dir` 指定基址，CLI、Daemon 和薄桥根据相同数据目录在基址下选择同一子目录。升级前用旧版停止旧实例，随后使用新版启动。如果 `stop` 超时或没有匹配的停机回执，CLI 报告结果未知。检查点失败时保留 WAL 文件。用 `cargo test --locked -p mnemosyne-storage --test hardening` 复测关闭、异常和恢复预检边界。

### E.1a 运行摘要与指定实例停机（仅隔离合成）

仅在可信本机、操作者独占且确认本轮只使用一对固定目录时使用。下例中 `D`、`R` 分别代表已有私有数据目录和运行基址的绝对路径，`A` 来自本轮可信启动回执或前台公告。不可从待核验端点复制 UUID 充当独立证据。必须显式选择 `file`，不接受管理令牌环境覆盖。以下命令不会创建目录、启动服务或处理授权。

```text
mnemosyne --data-dir D --runtime-dir R --credential-backend file status --summary
mnemosyne --data-dir D --runtime-dir R --credential-backend file --json status --summary --expect-instance A
mnemosyne --data-dir D --runtime-dir R --credential-backend file stop --expect-instance A
```

- 第一条只做本地观察。第二条验证同一目标的认证响应与存储健康。摘要退出 0 仅表示当次已确认运行，不保证跨宿主存活。未观察到运行者返回 6，未确认、冲突或失败返回 1，参数错误返回 2。JSON v1 分开报告当前状态和指定实例的 `expected_shutdown`。新模式参数错误和运行时初始化失败均使用固定原因，不回显错误入参或系统报错；JSON 模式只输出单个对象。
- 第三条仅向 A 发送停机请求。只有同一实例明确标记的分派前 401 才允许复核后重读一次凭据。丢回包或中断后只用第二条对账，禁止重发停机。退出 0 要求 ACK、锁释放和同目录同实例无失败回执。普通停机不会删除管理秘密或撤销普通授权。
- [发布锁](../crates/platform/src/endpoint/publication.rs)只提供附加本地证据。使用文件凭据的 Daemon 在首次发布和轮换时，先在受保护的临时端点对象上取得排他锁，持有同一句柄跨过原子替换，替换成功后再释放旧对象。若文件系统不能提供发布锁，原发现机制仍可用，定向命令按未知处理。Unix 使用文件锁，Windows 使用 [LockFileEx](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-lockfileex) 锁定读取上限之外的一个字节，依赖现有 windows-sys 的 Win32_System_IO 功能。观察者只尝试共享锁，不能互相冒充发布者。数据目录单例仍由 `daemon.lock` 决定。端点 v2、控制 1.4、SQLite v13 和原命令保持兼容。
- 旧版 Daemon、换过运行基址的旧端点、发布锁不可核实等情况按未知处理，不凭锁忙取密或试连。不要改用旧命令试探不明端口。文件锁不能验证本机恶意进程、证明历史基址唯一或消除最后一次检查后端口被复用的竞态。使用前须确认本轮的独占条件。

### E.1b 便捷后台启动（仅隔离合成）

沿用上面的 D、R 和 file 限制。已有空目录首次使用 `start --checked --init-empty`，保存 `ready` 返回的 UUID A。用 `start --checked --expect-instance A` 只确认已有实例。定向停机后，已获准复用的合成库可用 `start --checked --restart-after A`，保存新的 UUID。详见[启动条件、对账与宿主限制](phase-1de-e1b-checked-start.md)。

### E.2 集中只读状态（仅隔离合成）

在同一独占可信本机合成前提下，用单个非终端 JSON v1 对象通过标准输入查询一次指定实例 `A`、项目 `P`、已登记原生工作区 `(W, Root)` 与普通 Agent 主体 `S` 的当前证据，避免路径与身份进入命令行历史或错误回显。禁止混用 `--data-dir`、`--runtime-dir`、`--credential-backend`（含显式 `auto`），不持久保存目标，也不调用任何 MCP 工具。PowerShell 7 合成示例：

```powershell
$q = @{
  version = 1; data_dir = $D; runtime_dir = $R; backend = 'file'
  expected_instance = $A; project_id = $P; workspace_id = $W
  workspace_root = $Root; principal_id = $S
}
$q | ConvertTo-Json -Compress | mnemosyne --json overview --stdin
```

- 退出码 `0`（`complete`）仅表示规定观测完整，`3`（`partial`）表示目标已核实但存在未证实或角色不一致项，`1`（`unavailable`）表示目标或服务端采样未完成，`2`（`invalid`）表示参数或输入格式错误。健康快照、单事务服务端事实与本地配置布局校验并非同一时点，不是后继写入资格保证；客户端加载、审批、旧 `stdio` 桥存活与实际凭据持有固定为 `unknown`。
- E.2 为非撤销 `os_keyring` 端点复用同一发布锁证据，但仅在本命令只读通道内接受 `backend = "os_keyring"`；E.1a/E.1b 的 `--summary`、`stop --expect-instance` 与 `start --checked` 仍只接受 `file`。本机自动化测试仅使用隔离合成数据与受控 provider 边界，不触碰真实系统钥匙串或真实数据库。详见[集中只读状态合同记录](phase-1de-e2-overview.md)。

## Phase 0 探针单独启动和停止

用密码学随机数生成器创建 32 字节并编码为 64 个十六进制字符，将其作为进程环境变量 `MNEMOSYNE_PROBE_TOKEN`。PowerShell 7 示例：

```powershell
$env:MNEMOSYNE_PROBE_TOKEN = [Convert]::ToHexString([Security.Cryptography.RandomNumberGenerator]::GetBytes(32))
cargo run --locked -p mnemosyne-probe
```

在 POSIX shell 中可用 `export MNEMOSYNE_PROBE_TOKEN="$(openssl rand -hex 32)"` 后运行同一 Cargo 命令。程序 stdout 第一行为本机 `http://127.0.0.1:<port>/mcp`。将同一地址分别提供给客户端，认证头采用 `Bearer <该进程的令牌>`。Ctrl+C 停止服务，然后清除测试环境变量。新启动会产生新地址和新实例 UUID；请同时生成新令牌。

## 按批次验收

1. **本地验证**。开发和复审期间先跑改动涉及的测试。同一子阶段的多轮修复可集中验收，最终候选按上方命令和改动范围完成适用检查。
2. **独立审查**。Reviewer 可直接查看本机工作树、分支或提交差异。按 [PLAN.md](../PLAN.md) 要求固定审查提交，复审优先看增量，无需每轮都跑远端 CI。
3. **远端 CI**。独立审查通过后，在授权范围内创建正式 PR 或将 Draft 转为 Ready，通常每批执行一次完整验证。记录被测 SHA 和 Run/Job ID。PR 默认验证与目标分支的试合并结果。完整 CI 通过且最终合并内容与被测内容一致时，直接复用结果。若目标分支变化导致合并内容不同，需验证新的集成版本。
4. **真实客户端验收**。按阶段要求单独记录实际平台、客户端版本和操作结果。CI 中的合成测试不能替代客户端实测。四类证据分别记入已有验收记录，未执行项标 `NOT RUN`，不重复生成报告。各子阶段仍遵循原有验收要求。

## 三平台 CI 与依赖审计

分支或标签的 `push` 不触发工作流，直接推送或合并到 `main` 也无需添加 `[skip ci]`。PR 创建、重开、更新头分支或转为 Ready 时触发工作流。Draft 跳过两个作业，不占用测试 runner。正式 PR 更新会取消同一 PR 的过时运行，不影响其他 PR。手动 `workflow_dispatch` 每次独立执行完整验证，不为归档结果单独触发。

遇到临时 runner 故障，优先只重跑失败作业。若测试确实失败，先定位原因并修复，再对新候选做本地回归和远端验证。

[原生工作流](../.github/workflows/native.yml) 遵循 [ADR-001](adr/001-platform.md) 与 [ADR-007](adr/007-release.md)：

- **三平台原生矩阵（`probe`）**：在 `windows-2022`、`ubuntu-24.04`、`macos-15` 原生 runner 上分别校验 `rustc` host、显式配置测试用 Node.js 24 LTS（与 GitHub Actions 自身的 `node24` 运行时解耦），并运行格式化、检查、Clippy、全量单测/集成测试（覆盖 Phase 1B 多进程抢锁、强杀恢复、权限/DACL 负向测试、慢连接驱逐、连接上限、凭据轮换、`stdio` 薄桥重启恢复与防重复写重放，以及 Phase 1A 存储/FTS5 全套回归）、`node tests/probe.mjs` 及 `--release` 存储检索基准（`phase1a_bench`）。
- **供应链与许可审计（`audit`）**：在 `ubuntu-24.04` 上运行 `cargo deny check`（依据根目录 [deny.toml](../deny.toml)）与 `cargo audit`。本机如已安装对应工具可直接运行相同命令。
- **安全约束**：只读仓库权限（`contents: read`）、无需厂商凭据、全部第三方 Actions 均以完整 Commit SHA 锁定。代码上传和远端执行需负责人授权；当前结果见[验收报告](phase-0.md)、[交叉审查报告](phase-0-review.md)与[Phase 0 收尾报告](phase-0-final.md)。

## Phase 1D 双客户端合成联调

[Phase 1D 验收及运维](phase-1d.md)记录隔离目录、普通 Agent 凭据、桌面 App 挂载和卸载。Windows、Linux、macOS CI 执行 `node plugins/phase-1d-smoke.mjs --mnemosyne "<absolute binary>"`。加 `--codex`、`--agy` 可用指定的官方客户端执行直接调用和配置校验。加 `--models` 会用已登录的官方 CLI 执行有界的纯合成模型交接，须提供新建的绝对 --evidence 路径。CAS 扩展使用 --official-edges --reconcile preserve-both，明确选择合成协调决策。用 `--prepare-desktop` 可生成待手工启动的桌面验收夹具。

## E.3d 同一项目的两份只读配置（仅隔离合成）

两端各用自己的身份和凭据，读同一项目。停机影响两端。本节只适用于已获准的私有合成环境，使用同一 OS 用户、同一版本的本机 CLI 和服务、`file` 后端及一个普通 Git 根。不要指向个人配置或旧库。

### 从一个已登记的读者开始

1. 在同一工作区准备未跟踪的安装位置。在本地 `.git/info/exclude` 各写一行精确规则 `/.codex/config.toml` 和 `/.agents/plugins/mnem-r/`。保留已有规则。第二端位置须空缺，勿覆盖用户配置。仓外导出不算安装。
2. 沿用 [Codex 工作区配置](phase-1de-workspace-config.md) 或 [Antigravity 显式安装](phase-1de-b1-antigravity-install.md) 安装第一份只读配置。按[单端登记](phase-1de-e3a-daily.md)用受信引导返回的目标 JSON 作为 `mnemosyne daily remember --stdin --confirm` 的标准输入。已登记的单端直接检查 `mnemosyne daily status`。不要把密钥写进命令、JSON 或工作区。
3. 旧式普通证须在单端阶段显式执行 `mnemosyne daily reissue --confirm`，重载首端并确认读权限。已有有效受限证可跳过。历史 v13 库的升级是[单独的维护操作](adr/011-readonly-credential-lifecycle.md)，添加第二端不会代做升级。

### 预览、确认与日常使用

以下以首端 Codex 为例。先预览，核对将增加的端和只读期限。首次转换前结束两端调用并退出旧桥。确认会更新首端启动参数，创建另一端的独立只读身份并安装配置。若首端为 Antigravity，把添加目标改为 `codex`。

```text
mnemosyne daily add --client antigravity
mnemosyne daily add --client antigravity --confirm
mnemosyne daily status
```

首次转换后两端都需重新加载。单端换证后只需重载该端。每端分别检查 `authorization`、`delivery` 和 `remaining_ms`。`active` 配合 `matched` 表示采样时授权有效且交付匹配。仍需另行确认客户端是否信任、加载及允许读取。`mnemosyne --json daily status` 适合自动化检查。退出码 0 表示本次命令成功，2 表示参数错误，3 表示需处理，1 表示失败或结果未知。

| 需要做的事 | 命令与判断 |
| --- | --- |
| 给在线的一端换证 | `mnemosyne daily reissue --client codex --confirm`。两端都在时必须点名，期限最多 86400 秒，受原批准期限和授权截止约束。无自动续期。 |
| 暂停两端 | 先让两端结束调用并退出桥，再执行一次 `mnemosyne daily park --confirm`。用 `mnemosyne daily parked` 核对停机交接。离线结果不证明授权仍有效。 |
| 恢复整个服务 | `mnemosyne daily resume --confirm`。只要有符合条件的读者即可尝试。若提示 `partial` 且 `activated=true`，服务已启动，先查 `daily status`，不要重复启动。 |
| 停机时读者均已过期 | 仅在原交接完整且目标仍可换证时，用 `mnemosyne daily resume --reissue --client codex --confirm` 先换指定端再恢复。另一端仍需单独处理。 |
| 移除一端 | 在线预览 `mnemosyne daily remove --client antigravity`，确认后在原命令末加 `--confirm`。核对 `db_revoked` 和 `files_cleaned` 两项。保留工作区、另一端、历史角色和本地排除。最后一端不能这样移除。 |

### 中断与维护

出现超时或未知结果，先保存脱敏输出，核对 `pending`、`activated` 和服务状态。在线用 `daily status`，停机用 `daily parked`。有待处理意图时只执行 `mnemosyne daily reconcile --confirm`，之后按返回状态再次核查。对账不启动服务，不重新创建身份或授权。出现 `possible_unprivileged_agent` 时可能遗留一个无权主体。出现 `offline_progressed`、对象冲突或无法证明原实例时停止操作并保留现场。不要手删意图、交接、角色、槽或收据，不要用普通启动、强制重启或反复确认替代对账。

若原授权已撤但文件清理未确认，应保护冲突文件并核对所有权，不能按名称删除。保留原文件的安全副本并确认受管位置已空后再对账。不要把 v2 交给旧版安装、移除或登记命令。参见 [ADR-012](adr/012-shared-readers.md)、[兼容性说明](compatibility.md)及[合成复测记录](phase-1de-e3d-synthetic-acceptance.md)。
