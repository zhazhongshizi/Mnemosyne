# Phase 1D/1E B · 已登记工作区的本地配置交付

基线 `66cd5c73f0b12f69b4c380e14420c4a63c6a4cb1`（PR #13）。这里只生成客户端配置，不登记工作区、创建身份、发证、改授权或启动服务。A 批 `project_list`、控制 1.4、SQLite v13 和 ADR-004/005/006/009/010 继续生效。工作区接入评估全文未随基线上传 GitHub，Space 未定位到完整副本；协调者从本机核对了原件，向实现方提供了 §4 摘要，不将未核实的客户端行为当作合同。设计复核先于生产代码。

## 合同

- 仅限受治理的原生本地文件系统，单账户、独占维护、已关闭相关客户端。显式指定已经运行的合成实例的私有数据目录、可选运行基址（缺省为数据目录下 runtime）、明确的 file / os-keyring 后端。拒绝链接祖先、UNC、相对路径、控制字符、参数插值、非 UTF-8、WSL 映射和身份不符。使用当前可信可执行文件的绝对路径；安装后不要移动或替换程序。Windows 扩展长度路径由 PAL 产生，客户端是否支持仍须实测。预览只返回相对目标和脱敏模板，目的地预检为 false 时不得照抄模板。
- 用管理员 LookupWorkspace 按路径及对象核对登记，再比对 project / workspace / native 环境 / 规范路径。普通 selector 不是 Bearer；用签发记录关联 principal、确定已提交且未撤销，由受控后端读取同一 selector，以普通身份只读调用 `project_list(limit=2)`，只接受显式目标唯一可见且无下一页；不读取 checkpoint。管理查询正向核对 grant.scope，读方必须恰好为 read。写方额外要求保护开启、当前实例/时钟有效、精确凭据与主体、授权版本及写入代次一致的 active permit、首轮双操作配额（write 和 checkpoint 各一次，8/12 KiB）、实际证有效跨度 1–720000 ms、到期不晚于凭据和运行截止且仍有剩余额度。不签发或消费许可证；后续调用仍由服务端逐笔判定。到期、撤销、解绑、切换等变化不靠配置文件执行授权。切换之前先收权、撤凭据、确认旧桥退出。不要提升交付中主体的 scope 或扩大项目集合。
- 每个数据目录同时最多一份活动交付。首次交付将主体指纹绑定至项目、客户端、角色；移除后保留该非秘密绑定，不允许换角色或共用主体。按项目、客户端、读写角色使用不同普通主体。只核对本工具管理的配置，不扫描其他客户端、服务器或用户全局配置。写角色只在隔离合成实例使用、仍需逐次审批。Antigravity 不声称有工具白名单，权限以服务端为准。
- **Codex**：信任已核验的项目后，固定 `.codex/config.toml`，独立 mnemosyne_r / mnemosyne_w 服务、prompt、角色工具白名单。已有任何文件（含其他服务）均不覆盖、不合并。只接受标准 Git 主工作区，要求操作者先在本地 `.git/info/exclude` 独占一行 `/.codex/config.toml`。不改共享规则、全局配置或 .gitignore。逐项核对 git ls-files（含大小写别名）及 check-ignore -v 的实际来源和精确规则，拒绝已跟踪、负规则、宽泛规则、linked worktree、Git 嵌套根、用户主目录和与 CODEX_HOME 重叠的目标。保留排除直至清场。Git 忽略不防强行 add；禁止并发修改 Git 和客户端配置。项目及 Git 程序须可信。
- **Antigravity**：不安装到工作区，不改全局设置。只允许预览或明确导出到 Git 之外、仅限私有数据目录下预建的 workspace-config-exports/mnem-r 或 workspace-config-exports/mnem-w 独占空目录（父目录也须受保护），产生 mcp_config.json、plugin.json（固定短名称与独立服务键）。导出不代表安装或发现。使用 [官方插件格式](https://antigravity.google/docs/build-plugins)，不走独立 .agents/mcp_config.json。Codex 参照[官方 MCP 文档](https://developers.openai.com/codex/mcp/)及仓库 Phase 1D 适配器。
- 每份配置最多 16 KiB；普通 selector 和本机路径只进本地文件，不输出原文。调用 Git 用 argv、净化环境、每次 3s / 4096 B 上限；授权检查外层 15s。文件系统和本机凭据提供者不承诺硬实时。锁定私有清单，预写父目录与文件对象身份和 SHA-256，在 .git 内或仓外私有目录准备权限受限的临时文件，硬链接原子创建、绝不覆盖；不支持硬链接即拒绝。逐文件操作，不宣称清单与多文件跨卷事务。普通发布冲突回滚已发布且仍匹配条目；崩溃、状态矛盾、清理失败保留排除并人工核对，勿强删或重复交付。预先存在、被编辑、同内容但对象替换、归属不符均拒绝接管。空目录、锁和角色绑定可保留。预检不是授权锁，不解决同 OS 用户恶意并发替换或完整 TOCTOU。
- remove 仅核对本地对象和清单，不依赖有效凭据或在线服务。不撤权、不停止旧桥。正式恢复 A、C 批、托管、Hooks、Phase 2 和真实库未开启。

## Windows 本地合成验收（交给本机 Agent）

1. 在隔离 checkout 核对提交、Git、系统、工具链及客户端准确版本。运行 `cargo test --locked -p mnemosyne-cli workspace_config` 和 `cargo build --locked -p mnemosyne-cli`。测试自建合成目录，不借用正式库。手工探针另用一次性本机账户或隔离配置，独立终端、私有文件夹及仅有一个授权项目的短期普通只读身份。用已有 identity register-workspace / lookup-workspace 和 issue-credential 返回值提供变量；禁止输出原始路径、selector、令牌或上传含机器配置的日志。
2. 关闭客户程序。下列 PowerShell 参数仅说明探针顺序。$bin 为已编译程序，$data 为仓外私有合成目录，$root 为已登记合成 Git 根，$ws/$project/$reader 取自合成实例。Codex 和 Antigravity 必须分开签发独立主体；切换前撤销上一套并 remove。不要修改真实项目或全局配置。

```powershell
$common = @('--data-dir',$data,'--credential-backend','file','workspace-config')
$binding = @('--root',$root,'--workspace-id',$ws,'--project-id',$project,'--role','read')
$cx = $binding + @('--client','codex','--agent-credential',$reader)
& $bin @common preview @cx
# 仅合成 Git 根；若未配置，先将 /.codex/config.toml 单独加入 .git/info/exclude 后再预览。
& $bin @common apply @cx --confirm
& $bin @common apply @cx --confirm
git -C $root status --porcelain --untracked-files=all
# 关闭并核对桥，撤权、撤销该普通凭据后
& $bin @common remove @cx --confirm
# $exportDir 是另建的、仓外私有空目录 $data/workspace-config-exports/mnem-r；$agyReader 属于另一主体
$ag = $binding + @('--client','antigravity','--agent-credential',$agyReader,'--export-dir',$exportDir)
& $bin @common preview @ag
& $bin @common export @ag --confirm
agy plugin validate $exportDir --strict
# 仅校验；独立安装/加载需要下面的受控探针
& $bin @common remove @ag --confirm
```

3. 预期 Codex 预览无落盘、首次 installed、重复 unchanged、普通 Git 不显示目标；用户编辑、已跟踪、路径替换、错误身份、非独占项目均拒绝，remove 只删本工具未改文件。AGY 应为 exported，原工作区无 .agents 新增。验证时切勿把静态格式通过当成已发现。
4. AGY Windows 定向探针（协调者转交）：CLI 1.5.25，A 不排除、B 只排除 mcp_config.json、C 排除整插件目录。三组 strict validate 均识别一个 MCP，直接 stdio 对照均正常；普通 Git 加入干跑 A 两文件、B 仅 manifest、C 均不加入。隔离 CLI 三组 plugin list 为空、mcp list 无服务，A 正控也未发现，**无法归因于 Git 排除**。ACP A 初始化成功但建会话需登录；B/C ACP 与 App 2.39.0.0 未测。这不是对本分支生成文件的端到端验证。
5. 下次由本机 Agent 在人工监督下使用独立获准测试账号，三份独立空合成 Git 根，先做 A 正控，再比较 B/C；复制**无凭据和机器秘密的独立合成探针**，不得把当前导出文件放到未排除目录。逐项记录 validate、发现、新桥、工具枚举、实际调用、逐次 Request Review（Turbo 关闭）和人工拒绝。A 失败记环境/发现阻塞，只有 A 成功 B/C 失败才调查排除差异。Codex 另核 trusted project、角色工具集、prompt 与拒绝。任何全局信任写入未授权则停，按 NOT RUN 记账。不跑真实项目或付费模型。
6. 异常立即停，记录脱敏分类：版本或环境、Git 保护、身份/许可、静态格式、未发现、桥连接、工具/审批、清理冲突。关闭测试客户端，精确撤权撤凭据、确认合成桥 PID 和实例、按清单移除、停机并核对无残留；不杀同名邻居，不自动重发或覆盖。保留异常现场，人工核对后仅清独立合成目录。

## 最终 Windows 本机合成记录

见[脱敏归档](phase-1de-b-windows-local-acceptance.md)。上文未登录 CLI 探针保留为历史证据；后续 Antigravity App 独立无秘密 A/B/C 全过，不能代替生成插件端到端验证。Codex 生成配置的 Windows CLI 和 Desktop 已通过。自动安装仍关闭。
