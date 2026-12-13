# Phase 1D/1E B.1 · Antigravity 工作区显式安装合同与验收矩阵

设计基线 `52808ac6a685df279c2b0f4b1086761eec8480f1`。仅限隔离合成工作区。设计复核 GO 后实施；以下为验收条件，不是测试结果。

## 证据和能力边界

[原 B 合同](phase-1de-workspace-config.md)只交付 Codex 与 Antigravity 仓外导出。[B 的 Windows 验收](phase-1de-b-windows-local-acceptance.md)验证了导出、校验、直连，以及 App 2.40.0 的独立无秘密探针（包括排除整份插件目录）；[C 的 Windows 验收](phase-1de-c-windows-local-acceptance.md)使用导出后手工装载的副本。两者均不是本次安装链路验收。沿用已测的 [插件布局](https://antigravity.google/docs/build-plugins)，不依赖 agy 1.5.25 的列表枚举结果。实际 App 发现、审批和工具调用须按版本再验，Linux/macOS 官方客户端及 ACP 保持 unknown。

## 明确入口与预检

- 复用 `workspace-config --client antigravity` 的绑定参数。无 `--export-dir` 时 `preview` 只返回脱敏模板、相对文件和预检结果，不创建目录；`apply --confirm` 显式安装；`remove --confirm` 可在停服、撤凭后离线执行。有 `--export-dir` 时保留 B 的私有仓外 preview/export/remove；apply 与 export 不互相回退。绝不在启动或后台安装，不改全局配置、共享 ignore 或 Git 索引。
- 沿用 B 的可信本机、独占维护窗口：关闭相关客户端，停止并发 Git、配置、身份和授权变更，确认没有同名全局插件或旧桥。不扫描用户全局配置。只支持已登记原生本地普通 Git 主工作区、已治理的私有数据/运行目录和可验证身份及硬链接的文件系统。拒绝嵌套 Git（含安装路径上任一层）、linked worktree、主目录/全局配置误用、链接或重解析点、路径越界、对象变化。PAL 不证明同账户恶意并发下的完整 TOCTOU 安全。
- 每个数据目录一份活动交付，保留主体对项目、客户端和角色的绑定。复用 B 的锁、受限 Git 子进程及授权预检：工作区对象与项目匹配；普通凭据已提交、未撤销、单项目 `project_list` 和 scope 正向确认，读方必须恰为 read，写方必须持该实例有效、确切凭据及主体绑定、同授权版本/代次的 v13 首轮受限许可证。Git 预检后、交付前核权；不签发、不续证、不扣额。工具可见性不代替服务端授权，逐次 Request Review 仍必需。
- 固定读/写路径分别为 `.agents/plugins/mnem-r/`、`.agents/plugins/mnem-w/`，服务键 `mem-r`、`mem-w`。沿用 B 生成器及 16 KiB/文件上限，仅本机程序绝对路径和普通 selector 等 argv，禁止 Bearer；预览/诊断不输出本机路径和 selector。[C 三项参数](phase-1de-bridge-lifecycle.md)按需透传，默认全关。无新协议、依赖、DB 或 Daemon 改动。
- 操作者事先在 `.git/info/exclude` 单列对应的 `/.agents/plugins/mnem-r/` 或 `/.agents/plugins/mnem-w/`。核对两个文件实际命中规则的来源及精确目录模式，不能用更宽、单文件、共享或否定规则代替；按大小写别名查索引，拒绝命中目标树或占用祖先的跟踪条目。忽略不防强制 add；保留排除至完全清场。安装时保守要求工作区插件槽独占：不与其他工作区插件或独立 .agents/mcp_config.json 合并使用；目标插件目录必须由本次新建，已有空目录也不接管。冲突可继续选仓外导出，不代改用户插件。

## 发布和清场

1. 仅在本地确认后，沿用 B 对象清单、私有预备文件和无覆盖硬链接。先记录根、父目录、两文件身份和摘要，先发 `mcp_config.json`，最后发 `plugin.json`，再核验成套内容。每个文件创建原子，二者与清单**不是**原子事务。相同主体、目标、身份、内容及完整目录集合才返回 unchanged；变更参数、额外文件、替换、编辑、归属冲突均拒绝。
2. 第二份发布冲突只撤下已发布且仍匹配的第一份，保留竞争者。移除前整体验证，再逆序逐项复验、先撤 manifest，绝不递归删除；仅删本工具创建且身份仍匹配、已空的目标插件目录，保留公共父目录。移除不撤权也不停桥。清单缺失而存在未知目录时不接管。
3. 崩溃、身份不符、清理失败或结果不明立即停止；保留排除、可用清单与现场，不能把半成品当作成功或盲重试。操作者先收权撤凭、核实旧桥和测试实例，关闭客户端，再比对私有清单中的对象和摘要、暂存残留及目录内容；无法证明归属不删除。有冲突的用户内容由操作者处理。角色绑定、锁及空父目录可保留。

## 增量验收矩阵

| 范围 | 通过条件 |
| --- | --- |
| CLI / Git | 预览无落盘、无确认拒绝、两个角色、重复不变、参数冲突、撤权后离线移除；普通 add 不纳入；规则缺失、来源或精度不符、已跟踪、嵌套 Git、链接和插件冲突均拒绝且不覆盖 |
| 权限与兼容 | 项目、读写主体、跨客户端绑定、许可证及剩余预算；脱敏；默认配置与带三参数的 argv；Codex 及 Antigravity 仓外交付回归 |
| 部分发布 | 第二文件冲突回滚第一份且竞争者不动；篡改、额外条目、对象替换、缺清单不盲删；干净移除后可重新交付 |
| 云端 | fmt、locked check、全目标 Clippy、测试、Storage 单包、三平台原生 CI、依赖审计及固定提交独立增量复核 |
| Windows Neon | 仅临时合成实例，验证显式安装与冲突、普通 Git 暂存、App 直接加载整份已安装插件、新桥、project_list / project_context / memory_get、逐次审批和拒绝、未授权项目及只读写拒绝、C 参数、精确清场和 Codex 回归；分开记录静态、直连及 App 证据 |

真实自举库、真实写入、恢复决策 A、托管、Hooks、D 批及 Phase 2 均不在本轮。

## 实现入口与 Neon High Windows 交接（未实测）

[CLI](../apps/mnemosyne/src/workspace_config/mod.rs)选择交付目标并沿用 B 的授权路径；[适配器](../plugins/workspace_config.rs)固定文件顺序；[安装器](../apps/mnemosyne/src/workspace_config/install.rs)校验 Git、插件槽、归属及回滚。为防大小写别名与普通 Git 实际枚举路径不一致，已有的 `.agents` 和 `plugins` 各须能在父目录前 4096 项内精确确认拼写，否则拒绝。[CLI 回归](../apps/mnemosyne/tests/support/workspace_config.rs)配合安装器的第二文件冲突单测。发布冲突时若竞争者占据目标，目录不能删除，保留清单并报告未完成，先人工对账。

1. 使用协调者给出的**完整被审 SHA**，在隔离 checkout 比对 `git rev-parse HEAD` 和 `git status --short`；记录系统、Git、Rust、App 与 CLI 版本及构建摘要。执行 `cargo test --locked -p mnemosyne-cli workspace_config` 和 `cargo build --locked -p mnemosyne-cli`。这也验证 Codex 原有配置与仓外导出。以下每步检查返回码和预期，不连续盲跑。
2. 独立 PowerShell 托管临时私有合成实例；另建一次性普通本地 Git 根，登记 A，另建不可见 B。用独立临时种子身份预置一条有随机标记的合成记忆及其 checkpoint，独立核对后撤权撤凭。创建单项目 A 的短期只读普通主体。沿用 [B 清单](phase-1de-workspace-config.md) 的变量，`$agyReader` 仅是其 selector；账户、信任和临时插件范围需获准。不得借用真实库、项目或全局配置。
3. 客户端关闭、旧桥已清。只在上述临时 Git 根的 `.git/info/exclude` 单列 `/.agents/plugins/mnem-r/`。冲突负例可先预建空目标目录，确认预检为 false、apply 非零且无接管；只移除本次空夹具，再预览。预期相对两文件、预检为 true、无落盘。确认后首次 installed，重复 unchanged；`git add -A` 后索引不得含目标。**不手工复制**。

```powershell
$cmd = @('--data-dir',$data,'--credential-backend','file','workspace-config')
$bound = @('--root',$root,'--workspace-id',$ws,'--project-id',$project,'--client','antigravity','--role','read')
$read = $bound + @('--agent-credential',$agyReader)
& $bin @cmd preview @read
# 由操作者确认上述预检后逐条执行
& $bin @cmd apply @read --confirm
& $bin @cmd apply @read --confirm
git -C $root add -A
git -C $root ls-files -- .agents/plugins
agy plugin validate (Join-Path $root '.agents/plugins/mnem-r') --strict
```

4. 新开 Antigravity App 测试工作区，开启 Request Review、关闭 Turbo。记录真实插件发现、新桥及逐次批准。用 project_list 只见 A、project_context 找到 checkpoint、memory_get 盲读随机标记；独立核对正文。人工拒绝一次只读查询，确认未执行或重试。另测 B 被拒、只读主体对 A 的合成写被服务端拒绝且零新增，缺少 UI 工具时用相同只读配置直接 stdio 对照，**分开记账**。不能用静态校验或 CLI 列表替代 App 证据。
5. 收回授权、撤普通凭据、关闭测试会话、核对并只清理本组旧桥，执行 `& $bin @cmd remove @bound --confirm`；应仅移除两文件和空插件目录，重复 absent，排除仍在。变参另用新临时主体并重新生成 `$read`，在 preview/apply 中同传 `--idle-timeout-secs 120 --max-runtime-secs 180 --exit-on-auth-failure`，核对 argv、App 加载及受批读取；计时行为沿用 [C 批验收](phase-1de-c-windows-local-acceptance.md)，不用重跑全部长测。按同样顺序清场，停止合成 Daemon，复核残留、Git 状态及操作者待清信任项。不要杀同名邻居进程。
6. 按环境/授权、插件冲突、Git 保护、格式、App 未发现、桥连接、身份、审批、清场分类记录 PASS / PARTIAL / FAIL / NOT RUN。异常立即停用，未知写入不重发；保留异常文件和排除，先收权、核对实例和清单。脱敏后只回传结果和版本，不传原路径、凭据、selector、配置、原始日志。

## 验收结果

[Windows 实测归档](phase-1de-b1-windows-local-acceptance.md)。上方交接步骤保留为当时的测试计划；实际结果以归档为准。启动时自动安装仍关闭，仓外导出与 C 批默认行为不变。
