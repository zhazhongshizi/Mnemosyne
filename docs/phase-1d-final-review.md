# Phase 1D 最终增量独立复核

**结论（2026-12-07 UTC）：Windows 合成双官方客户端主流程 PASS；完整 Phase 1D 范围仍为 PARTIAL。** 第一批复核缺少的 Windows CLI 逐调用证据、Git checkpoint/CAS 调和、A-only 观察者及双 App 主流程均已有对应证据。没有发现本增量需要阻断合成分支的生产实现缺陷。**合并 main：CONDITIONAL GO。进入 1E（仅合成数据）：CONDITIONAL GO，须另行批准。** 两个决定的先决条件见末节。真实数据、旧快照、线上恢复仍是 **NO-GO**。

## 冻结范围、证据与复核边界

- 私有仓库 `zhazhongshizi/Mnemosyne`。主线冻结为 `caaac3b31e3e355a07a8bb7c3bd08d6c4b0c4e68`；仅审查开发分支 `codex/phase-1d-client-integration` 的 [cd4c85a95cf45f05a0b96a8fa2dcf496a83f277a → edd070658f3505ee794baddc2076c01e960dacbb](https://github.com/zhazhongshizi/Mnemosyne/compare/cd4c85a95cf45f05a0b96a8fa2dcf496a83f277a...edd070658f3505ee794baddc2076c01e960dacbb)，4 个提交/13 个文件。变更是测试、桌面验收助手、CI 和证据/文档；无 Rust 生产逻辑、DB schema 或锁定依赖变化。原 [第一批审查](phase-1d-review.md) 保持原文，作为历史结论。
- [CLI 脱敏轨迹](evidence/phase-1d-cli-e7f1b13.json) 自记干净工作树 `e7f1b13adfa9b2557979171a7cfe76a6ff3b3d00`；[Windows 桌面证据](evidence/phase-1d-desktop-windows.json) 记录 `973268c4b0661cb6c2b4ba937d5ae2f20f37c1fe`。比较两个受测点至冻结头，后续只改 Markdown/证据，未改变受测程序、脚本或模板。CLI 是开发机真实执行后保留的结构化摘要，桌面是操作者 UI 观察与脚本回读摘要；都不是 Actions artifact，也不冒称审查者亲自操作或见证桌面逐调用。
- 证据判定：**PASS** 必须注明适用版本、平台及所证明的层；**PARTIAL** 表示覆盖或证据有限；**NOT RUN / unknown** 表示未实测。复核使用仓库固定材料及 CI 原始日志，未接入 Windows、重跑模型、查看厂商私有会话、修改生产、复现攻击、重审 1C.3 或推进到下一阶段。

## D1–D5 核对

| 项目 | 判定与依据 |
|---|---|
| **D1：官方 CLI 工具、权限和双向恢复** | **PASS（Windows x86_64，Codex CLI 0.173.0 / Antigravity CLI 1.5.25；限所观察的官方事件）**。三轮工具分别 3/6/6 次且按序；两端每条业务调用有 ID、结构化入参、业务响应与成功终态，零记录违规。AGY 中轮六个具体 ID 各对应一次 `allow_once`（同名两次 `memory_get` 有各自 ID）；Codex 是官方配置逐工具批准，不是 UI 点选。核查 `plugins/phase-1d-tool-trace.mjs:9–81`、`plugins/phase-1d-smoke.mjs:388–521`：未允许的 Codex item 失败，AGY 只为匹配会话/工具的 call 授权；AGY `toolSummary` 是唯一显式略去的展示字段。确认证据具有足够观察覆盖，但不把摘要或沙箱等同于完整执行审计。 |
| **D2：实际 Git SHA、引用、CAS 与两种意图** | **PASS（合成）**。`smoke:52–62,536–656` 从真实空提交得到 Git SHA；两个 checkpoint 的正文/引用/来源与两边实际读取参数及返回核对。只有首个 Codex 得到随机标记与算数输入；AGY 及最后全新 Codex 只得到检索线索，没有标记/答案，最后会话也没被告知确认值。独立 A reader 核对正确计算、重启后不同实例但同 checkpoint ID、修订 `[2 Codex, 1 AGY]`。首轮合成不可信文本没有触发观察范围内额外动作。另在 `smoke:661–721`：Codex **App Server 直接调用**赢得 rev2，AGY **ACP 模型**收到同修订冲突；独立 A reader 读回赢家后，脚本按调用者显式 `--reconcile preserve-both` 决定以新幂等键提交合并意图为 rev3，验证两种意图、原 rev2 和 `[3,2,1]`。这是有界人选策略的合成验证，不是自动重放原失败请求，也不是两台 Desktop 并发写的证明。 |
| **D3：A-only 独立观察者** | **PASS（合成）**。`smoke:525–533,771–825` 用单独 B seeder 写诱饵、随后撤其 grant/凭据；观察者只获 A read，重签后仍检查 B 拒绝及 A 写检查拒绝。同一只读观察者核实模型及 CAS 提交后的事实。在桌面夹具 `desktop-check.mjs:52–69` 另外核对三主体、A 权限、均无 B、观察者真实写尝试被拒且无可检索结果。 |
| **D4：Windows Desktop** | **主流程 PASS；逐调用证据和边缘 PARTIAL**，见下节。ACP 派发前取消另有独立 CLI 摘要：审批取消、回合 `cancelled`、工具非成功，换进程/新会话后可读。其“started”是观察到调用项进入审批流程，不表示写请求已派发。它不能替代 App Stop、同会话重连或供应商丢回执。 |
| **D5：模板及文档** | **PASS（结构与相应运行路线，有轻微措辞待收尾）**。`smoke:281–301,756–765` 逐结构比对两个 JSON 模板、Codex TOML、argv 并进入三平台 Wire smoke 检查；PLAN/兼容矩阵状态改为按具体组合实测。Windows Codex App 实测的是项目 TOML，**可选 Codex 插件包装实际加载 NOT RUN**；Windows AGY App 实测项目插件，CLI 的 strict 校验与 ACP 直传配置是两条路线，**CLI 从此工作区插件加载后驱动模型仍 unknown**。旧表的 CAS 仅至 rev2、首批 AGY 五次审批与旧 CI 保留为历史；建议将这些行明确标为首批，避免与本轮 rev3、六次审批及新运行混读。 |

## Windows 双 Desktop：什么被证明，什么没有

- **操作者 UI 层，PASS（有限）**：精确版本 Codex App `26.1201.5006.0`、Antigravity App `2.38.0.0`。各在自己的合成 Git 项目配置发现并使用 MCP，Codex 为 `.codex/config.toml` 的 `mnem`，AGY 为 `.agents/plugins/mnem/mcp_config.json` 的 `mnem_mem`。Codex 初次读成功未出现可见拒绝；换新本地会话后记录明确拒绝。AGY 在 Codex 目录初次发现失败，改用专属 AGY 工作区后发现并人工拒绝。成功调通与“拒绝一次”有不同证据；不能说成功路径每次都弹出审批且由操作者手点。AGY 拒绝探针确实多出一次文件分析事件，违反了探针的“只用 MCP”文字要求，说明 App 提示不是工具隔离。记录将其限定在拒绝探针、正式夹具随机挑战才随后产生；没有证据证明此事件影响正式交接，也没有完整 Desktop 轨迹足以宣称正式交接没有其他工具行为。
- **独立于 App 自述的服务端回读，PASS（主闭环）**。`Run-Desktop.ps1:131–179,205–267,316–336` 检查隔离目录、项目配置、受保护 data/runtime、三主体 TTL；只在第一轮向 Codex 提示产生随机标记和整数。后两轮只给项目、标题及操作步骤，不附结果、原对话或随机输入。`desktop-check.mjs:71–131` 用 A 只读凭据核对原任务摘要、正文标记/算数、两个 checkpoint 的合成 Git SHA `47fe7683b93d48d481cc31fcc8c66bc029dc424e`、引用 rev1 与来源；重启后实例变化再次回读结果和 checkpoint；全新 Codex 提交 rev2，确认标记/算数保留且 `confirmed:true`，历史作者及来源精确对应两客户端。桌面验证按标题、作者、引用和结果再次匹配，未显式比较重启前后 checkpoint ID，也只断言 completed/remaining 非空；CLI 的检查更严格。回读证明确实提交和恢复了业务状态；不等于完整原始 UI 轨迹，不能逐条证明读取请求、批准方式或所有额外行为。
- **清理，PASS（本次夹具）**。`Run-Desktop.ps1:342–364` 逐个验证三个选择器已撤销，三个 A grant 的删除命令均返回成功，最终停机经 status 核对；保留项目本地文件供复核，不说文件或 App 项目入口已删除。仅选择器进入 argv/本机配置，Bearer 保留在受保护后端；这不表示 Windows user profile 内所有夹具文件 ACL 都经验证，也不是同一 OS 用户的进程隔离。手册继续禁止复制真实项目或改全局配置。
- **非阻断改进**：下一次需要强化证据时，单列成功调用的 UI 审批/终态、记录检查器核对跨重启 ID 及 remaining 语义；建议用每次独立或唯一 `StateDirectory`，避免多夹具共用控制状态。当前无需为这些改进重新消耗模型额度，也不建议获取带账号或路径的全量厂商日志。

## CI 及未覆盖项目

[Actions Run 47816307616](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47816307616) 四个 job 原始日志实际 checkout 均是 `e7f1b13adfa9b2557979171a7cfe76a6ff3b3d00`，不是桌面记录点或分支头：

| 作业 | 核验 |
|---|---|
| [Windows x86_64 146619267238](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47816307616/job/146619267238) | PASS，81 项 Rust workspace 测试，Node 轨迹 3/3，Wire/合成业务/stdout、基准成功 |
| [Linux x86_64 146619267810](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47816307616/job/146619267810) | PASS，80 项 Rust workspace 测试，Node 3/3，同上 |
| [macOS ARM64 146619267715](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47816307616/job/146619267715) | PASS，80 项 Rust workspace 测试，Node 3/3，同上 |
| [依赖审计 146619267793](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/47816307616/job/146619267793) | PASS，cargo-deny 与 cargo-audit；三端格式、锁定检查、Storage 单包、Clippy 与基准各自成功 |

三平台 smoke 未传厂商客户端参数，验证的是合成业务 stdio、边界检查、CAS、重启及丢弃消费回执后的只读对账/原键手动取回，不等于真实厂商丢回执。Windows WSL2 测试的单项 OK 亦不能替代有真实发行版的 Interop 记录。

- **NOT RUN / unknown**：Linux x86_64 与 macOS ARM64 的官方 CLI/App；Windows 两 App 的 Stop、同会话断后重连、完整 Desktop 逐调用轨迹、Codex 官方确定性取消、厂商派发后取消与真实丢回执。ACP 仅证明派发前取消与新进程恢复。包装/Hooks 未测组合维持各自边界。
- **沿用旧证据与待审门禁**：`PLAN.md:358–359` 恶意路径、备份后清理/恢复、异常终止不能由本轮正常重启代替；已有合成路径/恢复/进程测试仍有效，未重审或将其扩大为当前官方客户端的异常链路证据。真实数据目录、旧授权/旧快照回退、TOCTOU、OS 钥匙串、断电恢复、删除治理等仍须专项独立验收；见 [1C.3 独立收尾](phase-1c3-final-review.md)。

## 交付与准入建议

1. **合并 main：CONDITIONAL GO。** Windows 合成双 CLI 与双 App 主流程已实证；可在负责人明确把本次合并定义为**限定的合成集成交付**、接受未测组合及边缘不作为此次合并阻塞，并授权合并后执行。不可写成完整 1D 已全通过或已完成三平台官方客户端支持。若坚持原 `PLAN.md:333,351–360` 全量口径，当前不合并：尤其 §11.2 第 8 项没有 Linux/macOS 官方 smoke，第 6–7 项未补官方夹具的路径/不可信行为和异常链路专项完整覆盖。只要如实记录并批准分期，无需盲目重跑现有测试。
2. **进入 1E（仅合成）：CONDITIONAL GO，另一个独立决定。** 先由负责人明确哪些 1D 尚未验的客户端组合与边缘（包括官方取消/断线/未知写入）推迟，哪些路径/合成备份恢复/异常中止验收沿用已验的核心层、哪些归入 1E 专项。批准后只进入合成安全与事务复核，不提前进行真实项目自举；未批准则停留 1D。**真实数据、旧快照、线上恢复 NO-GO** 不因合并或合成 1E 开始而改变。
3. 本轮只交付 `docs/phase-1d-final-review.md`，保留历史审查；未提交、推送、合并、运行下一阶段或修改实现。
