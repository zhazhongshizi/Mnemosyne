# Phase 1D/1E B 批 · Windows 本机合成验收（脱敏归档）

2026-12-12。依据 Gemini 4 Neon High 本机验收报告整理；不是协调者或独立 Reviewer 的现场重测。固定被测代码 `473899181d3db0d4cb91e212b192f33217c4eb6b`，基线 `66cd5c73f0b12f69b4c380e14420c4a63c6a4cb1`。[固定提交云端 CI](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/48937357406) 三平台和依赖审计 4/4 PASS；独立代码复审限定合成范围 GO。

**结论：Windows 本机限定合成验收 PASS，整体 Phase 1D/1E 仍为 PARTIAL。**

Windows 11 x86_64 build 26200、PowerShell 7.6.10、Git 2.53.0.windows.1、Rust/Cargo 1.96.0。隔离构建 PASS；`cargo test --locked -p mnemosyne-cli workspace_config` 5/5 PASS。

## Codex 生成配置：PASS

- CLI 0.173.0：隔离配置下，未信任项目不显示服务；受信后加载生成配置。严格解析成功且非法键负控被拒。app-server 实际拉起 stdio 桥，验证 Windows 扩展长度路径，14 个工具过滤为 6 个。
- Desktop App 26.1209.2770.0：拉起生成配置的 Windows 扩展路径桥，仅见 `memory_get`、`memory_history`、`memory_list`、`memory_search`、`project_context`、`project_list`。逐次人工审批；`project_list` 仅见目标合成项目；`project_context` 恢复 checkpoint，`memory_get` 恢复合成标题与正文。一次人工拒绝的 `memory_search` 未执行、未重试。合成数据由独立临时写方预置并撤权，桌面身份只读。
- 预览不落盘；精确本地排除后安装、重复不变、撤权撤凭据后离线移除均通过。已有或已跟踪文件、缺排除或确认、多项目、读转写、用户编辑、同内容对象替换均拒绝，不覆盖。

## Antigravity 仓外导出：PASS；生成插件 App 端到端：NOT RUN

- 预览、私有仓外导出、重复不变和移除通过；自动安装拒绝。agy 1.5.25 严格校验识别 1 个 MCP，无错误与警告。按导出的配置直接拉起 stdio 能调用 `project_list`，仅见目标合成项目；这不等同于官方 App 装载该生成插件。
- App 2.40.0 单独运行**无秘密探针**：A 无排除、B 只排除 `mcp_config.json`、C 排除整份插件目录。三组均实际发现插件、拉起独立桥、枚举只读工具，Request Review 批准及拒绝均生效，Turbo 未开启。普通 Git 暂存预演分别显示两文件、仅 manifest、无文件。结论只覆盖此次 Windows App 版本和独立探针。
- agy 1.5.25 的 `plugin list` / `mcp list` 在无排除正控也未列工作区插件；列表结果不是 App 发现证据，不能归咎于 Git 排除。ACP 登录后会话与分组对照 NOT RUN。

## 清场与后续边界

本机报告记录撤权、注销合成凭据、停止隔离 Daemon，并核销本轮桥和探针、删除合成目录。**一次性 Codex 项目信任条目仍待操作者移除**，未改用户全局配置。Codex Desktop 和 Antigravity App 都观察到会话结束或移除配置后空闲 stdio 桥滞留；删除配置不等于撤权或停桥，作为 C 批输入。Linux/macOS 官方客户端 NOT RUN；Antigravity 自动安装关闭；真实库、真实写入、正式恢复决策 A、C 批、Phase 2 门禁不变。
