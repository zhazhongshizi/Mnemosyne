# E.3b b-1 · 受控停机与离线交接核对

适用于隔离合成试验中的受信本机管理端（`file` 后端、SQLite v13、控制协议 1.4），且已通过 [E.3a](phase-1de-e3a-daily.md) 保存唯一运行中只读目标。本阶段仅提供受控停机与离线核对交接，**不包含** `resume`／`restart`、数据库打开、迁移、恢复、续证或真实目录操作；完整重启闭环过审前不建议用于真实服务。

## 用法

```text
mnemosyne [--json] daily park --confirm
mnemosyne [--json] daily parked
```

- `daily park --confirm`：操作者明确确认已独占该合成实例、结束客户端工作及旧桥，且接受保留现有只读配置与授权。命令仅对已保存的精确实例发起**至多一次**优雅停机（停止整个实例，而非单个项目），在确认 ACK、原数据锁独占、端点消失、干净停机回执、数据库对象连续性及受管配置和 Git 排除未漂移后，于私有目录 `F` 无覆盖发布最小交接文件 `parked-v1.json`。
- `daily parked`：纯本地离线核对当前磁盘证据，**零网络连接、零凭据读取、零持久写入**；不补发停机、不补造交接、不把无交接的干净停机回执视作原请求 ACK，也不代表已获重启许可。
- 两者均禁止额外路径、后端、UUID、`--stdin`、`--force` 或 `MNEMOSYNE_AUTH_TOKEN` 覆盖；原生 `os-keyring` 在任何凭据读取与连接前拒绝。

## 退出码与处置

| 退出 | result / reason | 含义与下一步 |
|---|---|---|
| 0 | `parked` / `verified`（`park`）或 `observed`（`parked`） | `park` 已确认有效 ACK、停后清场与交接发布；`parked` 确认当前离线证据完整匹配。均不表示此刻可读、已撤权或批准重启。 |
| 1 | `unknown` / `stop_unknown`、`handoff_unknown` | 可能已派发停机或可能已发布交接但结果未确认（优先于较晚冲突或超时）。**禁止重发 `park`**，仅运行 `daily parked` 离线对账并保留现场。 |
| 1 | `failed` / `shutdown_failed`、`handoff_failed`、`unavailable` | 停机回执含失败项、干净停机但确认未发布交接，或未发前环境/锁/凭据/时限不可信。检查现场，不自动重试。 |
| 2 | `invalid` / `invalid_input` | 参数或 `--confirm` 错误，在敏感操作前返回。 |
| 3 | `attention` / `unsupported_backend`、`binding_changed`、`reader_not_ready`、`config_changed`、`handoff_exists`、`management_rejected`、`not_confirmed` | 前置条件不符或可信管理端响应证明未执行。离线查到干净停机但缺少交接时报告 `clean` + `absent`（`not_confirmed`），不得补办或启动。 |

## 约束与边界

- 单调时间预算：`daily park --confirm` 总计 15 秒（前置核验最多 5 秒），`daily parked` 总计 5 秒。
- 保留只读配置不等于撤权；需撤权或应急处置请使用既有受控管理渠道。
- 私有交接文件 `F/parked-v1.json` 严格 UTF-8、上限 4 KiB、无未知或重复键，仅保存对象键与小写 64 hex 摘要（`version=1`、`profile_key`、`profile_sha256`、`database_key`、`config_lock_key`、`delivery_sha256`、`shutdown_key`、`shutdown_sha256`），不含路径、明文凭据、selector、正文或启动许可。
- 原有 `daily remember` / `daily status`、E.2 `overview`、E.1a/b（含 `start --checked` 拒绝活动工作区安装）、B/B.1、C 与恢复决策 A 保持不变。
