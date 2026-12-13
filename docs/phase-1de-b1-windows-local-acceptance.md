# Phase 1D/1E B.1 · Windows Antigravity 工作区显式安装验收

**Windows 原生限定合成验收 PASS**；Phase 1D/1E 整体仍为 PARTIAL。Neon 的人工监督试验、App 工具记录、进程观察和独立只读核账经脱敏整理，未由协调者重跑。固定被审及被测实现 `3f9e923d69c72074c7e71e5b3f6d64a3695cf91b`，基线 `52808ac6a685df279c2b0f4b1086761eec8480f1`。与 B 的独立探针和 C 的手工副本不同，本批由 Mnemosyne 安装完整插件，App 直接加载，零手工复制。

## 环境与证据

- Windows 11 x86_64（26200.9974），PowerShell 7.6.10、Git 2.53.0.windows.1、Rust/Cargo 1.96.0。官方 Antigravity App 2.40.0.0；agy 1.5.25 仅用于静态校验。Codex CLI 0.173.0 为本机参考，不代表本轮重测官方 Codex App。
- 独立干净工作树；`cargo test --locked -p mnemosyne-cli workspace_config` 8/8 PASS，覆盖 Codex 交付、Antigravity 仓外导出和显式安装、写许可及发布冲突；`cargo build --locked -p mnemosyne-cli` PASS。构建产物 22,670,336 B，SHA-256 `5604ab06a12ed6274adf5dce9a5eef189e12f5338808ee3f9e6f8b9e0bb3aba8`。
- 仓外私有 NTFS 临时目录、文件凭据后端、独立合成 Daemon（控制协议 1.4）与一次性普通 Git 主工作区。设置授权项目 A 与未授权对照 B；独立种子身份写入一条合成记忆及一条 checkpoint，经回读后在 App 测试前撤权撤凭。
- [固定实现三平台 CI 与依赖审计](https://github.com/zhazhongshizi/Mnemosyne/actions/runs/49059881949) 首跑 4/4 PASS；并非 App 实测替代证据。

## 安装、使用、换参与清场

| 项目 | 结果 | 证据与限制 |
| --- | --- | --- |
| 预览、排除、冲突、安装 | PASS | 预览不落盘；拒绝未满足精确本地排除条件或已有插件/文件的冲突；显式确认安装，重复返回 `unchanged`。整份插件目录精确列入 `.git/info/exclude`；实际 `git add -A` 未暂存插件文件。`agy plugin validate --strict` 通过，不代表 agy CLI 能发现插件。 |
| 官方 App 回读与人工审批 | PASS | App 直接发现并拉起新桥。Request Review 开启、Turbo 关闭；人工逐次批准 `project_list`（只列 A）、`project_context`（回读 checkpoint 和修订）、`memory_get`（盲读随机标记，内容摘要与预置匹配）。人工拒绝 `memory_search` 后未执行或重试。 |
| 官方 App 权限隔离 | PASS | 人工批准发出请求后，未授权项目读取与只读主体请求写入均由 Daemon 返回 HTTP 403。独立 stdio 仅用于只读核账，确认业务记录仍为原有 2 条、零新增。两项拒绝均在 App 内完成，不是直连替代测试。 |
| 三个 C 批参数 | PASS | 第一轮先撤权撤凭、清旧桥、移除插件；第二轮使用全新短期只读主体并重新显式安装。记录新桥携带 `--idle-timeout-secs 120 --max-runtime-secs 180 --exit-on-auth-failure` 与实际受批读取，新主体可核对。未重跑 C 批全部计时/异常测试。三个选项仍默认关闭。 |
| 移除与清场 | PASS | 非托管文件存在时拒绝移除并保留该文件；清除该合成夹具后仅移除己方文件与空插件目录，重复返回 `absent`，父目录及排除保留。种子写方与两轮只读主体均撤权撤凭，活动普通凭据为 0；核销两轮旧桥，Daemon 正常停机、测试进程计数为 0，临时合成目录与状态文件已清理。独立构建验收工作树另留待清理。 |

**客户端观察：** App 打开工作区初始约一秒内，以裸键名发起调用曾显示未启用；插件完成挂载后，以 App 暴露的带命名空间服务名 `mnem-r_mem-r` 稳定调用。本轮不区分冷启动延迟与键名各自的作用，不将其直接归因于生产代码缺陷。默认无计时策略时，App 可保留空闲 stdio 桥；移除插件文件不等于撤权或停桥。若侧栏仍显示已删除的临时工作区，留给操作者自行移除。

**限制 / NOT RUN：** 工作区插件槽独占，禁止改动正式项目或全局配置；不开放启动时自动安装。Linux/macOS 官方客户端、agy CLI 工作区发现及 ACP 会话、显式写方插件的官方 App 端到端均未执行。未接触真实自举库或开放真实写入；正式恢复决策 A、D 批与 Phase 2 门禁不变。
