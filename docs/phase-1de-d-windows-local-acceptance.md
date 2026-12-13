# Phase 1D/1E D 批 · Windows 双官方 App 工作记忆交接

2026-12-13，负责人接受本机 GPT-6.3 Astra High 的验收结论。**D1–D4 全部 PASS，限定范围 GO**。在人工监督、隔离合成数据和同一台 Windows 主机上，Codex 写入，Antigravity 恢复并完成下一阶段，再由全新 Codex 会话反向恢复。Phase 1D/1E 整体仍为 **PARTIAL**。

## 基线与隔离

被测提交为 [PR #16](https://github.com/zhazhongshizi/Mnemosyne/pull/16) 合并后的 [`926ab4af99279f92c2dd4a300d0f4dfbd7bc8460`](https://github.com/zhazhongshizi/Mnemosyne/commit/926ab4af99279f92c2dd4a300d0f4dfbd7bc8460)。[主线 CI 49063681991](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/49063681991) 三平台与审计 4/4 PASS。下列桌面证据来自本机验收报告，归档时未重跑。

- Windows 11 x64 26200.9974，Git 2.53.0.windows.1，Rust 1.96.0，PowerShell 7.7.0。独立干净工作树，独立目标目录，`cargo build --offline --locked -p mnemosyne-cli --bin mnemosyne`。
- 仅当前用户可访问的私有 NTFS 测试根，独立 SQLite v13 合成库和受保护文件凭据。同一前台 Daemon 仅监听 IPv4 回环，控制协议 1.4，App 通过 stdio 薄桥连接。四个空白普通 Git 主工作区各自登记到同一目标项目，另设一个未授权对照项目。
- 操作卡放在工作区外。预先独立生成四个 64 位随机标记，封存预期 UTF-8 正文摘要。D2、D4 均在新会话中盲读，未人工提供项目 UUID、标记、记忆正文、checkpoint 或预期答案。接收方通过 [`project_list`](adr/010-project-discovery.md) 发现唯一可读项目，用 `project_context` 找到最新检查点，再用 `memory_get` 读取检查点本身及其精确引用。
- 每轮新建独立主体及短期凭据，只授目标项目。先确认项目已保护，再为写方签发并按请求 ID 核实[独立许可证](adr/009-project-write-permits.md)。按 [B](phase-1de-workspace-config.md) 和 [B.1](phase-1de-b1-antigravity-install.md) 先预览，再用 `workspace-config apply --confirm` 显式安装。每个数据目录仅一份活动配置。核对程序、数据目录、凭据绑定和 Git 本地精确排除，四次实际 `git add -A` 后索引均为空。[C 批](phase-1de-bridge-lifecycle.md)空闲退出、运行硬截止和鉴权退出三个参数保持默认关闭。

| 被测文件 | 版本或职责 | SHA-256 |
|---|---|---|
| mnemosyne.exe | 本轮 debug 构建 | `6dbd85fe41f122b18f1273c3ee2d1ee5e1b4c03ad80d06d3334690f321bafff3` |
| Codex.exe | OpenAI.Codex 26.1209.5187.0 包入口 | `0c62f77babdb560c77f90f0b3a31a86ed4e59dfbfac1261dde1b593ccd52d2c4` |
| ChatGPT.exe | 同包宿主，文件产品版本 159.0.8154.59 | `ada453372ca46d25fb296970b793fd2d0b76870c1cfc7591a208161858171b55` |
| resources/codex.exe | 同包薄桥父进程 | `1b282960b16ec4295ca060ea1dd3f7db6825f6d4c5f030c8e63fb78ab717c418` |
| Antigravity.exe | 2.40.0.0 | `9e84b585134a02748a98de45fc8218fb995abc6bd15a48bb3ed667565d05306f` |

## 双向交接与人工审批

| 阶段 | 官方 App 结果 | 成功调用 | 工具批准 / 拒绝 | 准备至落盘 | 准备至移除 |
|---|---|---:|---:|---:|---:|
| D1 Codex 写 | PASS · `mnemosyne_w` | 4 | 4 / 0 | 1.176 s | 288.847 s |
| D2 Antigravity 读 | PASS · `mnem-r` | 4 | 4 / 1 | 1.222 s | 298.719 s |
| D3 Antigravity 写 | PASS · `mnem-w` | 6 | 6 / 0 | 1.311 s | 247.877 s |
| D4 Codex 读 | PASS · `mnemosyne_r` | 6 | 6 / 0 | 1.153 s | 334.581 s |

从 D1 开始准备主体至 D4 配置移除共 **19 分 30.593 秒**，包含轮间切换、信任、人工审批、核账与清理，不含构建和最终停机核验。负责人确认 **20 次工具批准、1 次拒绝**，D4 另有 **4 次模型发起的批准问答**。20 次成功业务调用不含拒绝、握手、配置预检或独立核账。人工审批依据现场确认与界面记录，服务端账目无法证明是否点击批准。

1. **D1** 官方 App 截图显示只发现一个项目。首次操作卡漏列读取 `write_generation`，Codex 在写请求发出前停下。核实 0 次、0 B 后，在原会话补充 `project_context` 获取代次，再分别写入规则与样例、引用该记忆的检查点。两张回执的 ID、修订及提交时间均与独立回读一致。
2. **D2** Antigravity 通过显式安装的完整插件恢复首批两条记录。截图所示两个标记、规则、样例、来源与引用匹配。接收方指出按事件 ID 保留首次到达项及原顺序，样例尚无结论，应先算保留项、总和及丢弃数，再处理空输入。负责人拒绝一次 `memory_search`，界面显示停止，未见重试。
3. **D3** 新写方未沿用或提升 D2 身份。官方 App 经 `language_server.exe` 拉起新桥，`mnem-w_mem-w` 依次完成发现、上下文、两次读取及两次写入。根据恢复的样例手算保留 P、Q、R，合计 104，丢弃 2 项。新正文、检查点、引用和回执匹配。D2、D3 均由负责人确认开启 Request Review、关闭 Turbo。两轮插件均未手工复制，D3 补齐 [B.1 当时未测的 Windows 显式写方 App 路径](phase-1de-b1-windows-local-acceptance.md)。
4. **D4** 官方 Codex 会话接口显示新会话只执行一次发现、一次上下文和四次精确读取。对最终答复中四段正文重算 SHA-256，**4/4 匹配**。接收方正确区分已完成的样例推导和仍待定义及验证的空输入结果，保留来源未验证的判断。操作中再次提供了不含答案的盲读提示，未重发写入。

## 独立核账

**在线核对。** 同身份的独立 stdio 只读核账在四轮分别调用 6、7、8、9 次。D2 与 D4 只见目标项目，读取对照项目的 `project_context` 及检查目标项目的 `project_check_write` 均返回 `FORBIDDEN / HTTP 403`。这两项验证服务端隔离和只读授权，未在 App 内尝试越权写入。管理员按原键只读查询 `protected-write-outcome`，核对许可证、提交时间及逐笔计费。

两条普通工作记忆和两个 checkpoint 各生成一条 `working` 修订，均为 revision 1、`agent_report / unverified`。检查点按实际紧凑 JSON 正文计算摘要。模拟任务没有 Git 提交，`git_sha` 为空。

| 记录 | 正文 SHA-256 | 精确引用 | 逻辑字节 |
|---|---|---|---:|
| M1 | `222eacd9467137a82c36481e321468368c067b740302f5e311dac295e733876e` | 无 | 181 |
| C1 | `31e63d128bd174eb84d0f16b692881a8cb2ce12752e91f53e477b2e82ba70c83` | M1@1 | 281 |
| M2 | `bfb8d5e8cc8f89da05d8ccd378b61e6885873736dbb58d421a67af9d31086b6a` | 无 | 122 |
| C2 | `fafc08f5636ac6aac7b8ee522da01d279ae448f6d04e47c6a563e0dce436cf9f` | M1@1、C1@1、M2@1 | 265 |

每张许可证仅允许 `memory_write`、`session_checkpoint` 各一次。正文上限 4096 B，单次 8192 B，累计 12288 B。申请期限 720000 ms，实际截止不晚于凭据到期及本轮运行截止。按[计费合同](phase-1e-write-guard-verification.md)复算本次无标签、无证据字段的新建记录，每笔为 21 B 加标题和正文的 UTF-8 字节数及每个引用 24 B。

| 写方 | 有效跨度 | 次数 | 实际用量 | 终态 |
|---|---:|---:|---:|---|
| D1 | 719840 ms | 2/2 | 462 B | revoked |
| D3 | 719837 ms | 2/2 | 387 B | revoked |

**停机核对。** 同一实例正常 `stop`，退出码 0，停机回执实例匹配且失败列表为空。端点、WAL、SHM 均消失。以 `mode=ro&immutable=1` 核对 v13、外键与业务表。首次核验脚本误将单列元组与字符串集合比较，修正取值后按原标准通过。4 条修订、4 条精确引用、4 张回执、4 条业务审计、4 个防重放标记和 4 条对账明细一致。合计 **849 B**，未续期、补额或复用旧证，无越权写入、重复提交或未知结果。

## 清场与剩余边界

- 四轮均先核销适用的许可证、撤权撤凭，再核对旧桥并按清单 `workspace-config remove --confirm`。三次身份切换没有重叠交付。D1、D4 分别观察到 2、3 条 Codex 桥，离开工作区后各滞留 1 条，按凭据归属、程序路径、PID 和创建时间精确回收。两轮 Antigravity 桥自行退出。
- 4 个主体均撤权，4 份普通凭据均注销，活动授权和开放许可为 0。普通停机保留管理令牌文件，核对已停实例及文件对象后定点移除。最终令牌文件、测试进程和生成配置均为 0。未核验客户端信任条目和侧栏历史是否已移除。
- 本机私有合成库保留 466944 B，停机后 SHA-256 为 `0cccfa8563c102ac6d5c9fc56f7606ad8aa5182901f5d553a3d2622e18555f9b`。公开档案不附数据库、随机标记、凭据、机器配置、原始截图或会话数据。
- 本轮未复现生产代码缺陷。样例为手算，未运行队列实现。[操作摩擦与管理设计输入](phase-1e-risk-register.md#d-批交接与管理成本)单列。同一目录热切换、其他平台官方客户端、保留真实库迁移、开放真实写入、异常断电及实际受管恢复均未验收。既有[单向真实交接](phase-1e-cross-vendor-handoff.md)和首次有限自举的审批偏离记录保持原结论。[恢复决策 A](phase-1e-recovery-decision.md)保持关闭，未进入 E 批或 Phase 2。
