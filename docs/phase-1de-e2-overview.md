# Phase 1D/1E E.2 · 集中只读状态（`overview --stdin`）

基线 `6cd4cb88476602511fc20abf8ee1a597baed6296`。本记录对应 [ADR-001](adr/001-platform.md)、[ADR-002](adr/002-transport.md)、[ADR-005](adr/005-adapters.md)、[ADR-006](adr/006-security.md)、[恢复门禁](adr/008-offline-recovery.md)、[写入许可证合同](phase-1e-write-guard-contract.md)、[工作区配置交付](phase-1de-workspace-config.md)、[B.1 显式安装](phase-1de-b1-antigravity-install.md) 与 [E.1a/E.1b](phase-1de-e1b-checked-start.md)。保持控制协议 `1.4`、端点 `v2`、SQLite `v13`，无新增外部依赖、无 schema 迁移、不注册任何 MCP 工具。

## 目标与非目标

`mnemosyne [--json] overview --stdin` 在一次有界前台调用中只观察**单个显式指定目标**：`data_dir`（`D`）、`runtime_dir`（运行基址 `R`）、`backend`（`file` 或 `os_keyring`）、`expected_instance`（`A`）、`project_id`（`P`）、`workspace_id`（`W`）、`workspace_root`（`Root`）与普通 Agent `principal_id`（`S`）。

- **不做全机或全库发现**：不列举所有项目、其他主体或历史许可证，不按目录名或唯一项目自动补全，不持久保存“上次目标”，不从环境变量或待验证端点抄取身份。
- **不构成写入许可或运行保证**：第一跳健康检查、第二跳单事务管理读投影与本地交付文件观察是**不同时点的独立采样**。命令退出 `0` 仅代表规定观测完整，不代表当前可安全写入、官方客户端已加载配置、实际启用工具集合已核实、凭据当前被桥持有或旧 `stdio` 桥已退出。

## 输入与参数边界

仅允许 `mnemosyne overview --stdin` 与 `mnemosyne --json overview --stdin`（`overview --help` 正常输出帮助）。禁止混用 `--data-dir`、`--runtime-dir`、`--credential-backend`（含显式 `auto`）或重复开关；在 `clap` 打印原始错误前拦截命令标识并输出固定脱敏 `invalid_input` 报告，不回显入参路径、令牌、选择器或异常原文。

标准输入须为非终端管道或文件，至多 `32768` UTF-8 字节（读到第 `32769` 字节即拒绝），等待上限 `1s`，纳入单调总预算 `5s`。精确 JSON v1 字段全集如下（拒绝 `null`、重复键、未知键、尾随对象、控制字符、相对路径、零值或非小写连字符 UUID）：

```json
{
  "version": 1,
  "data_dir": "<绝对原生路径 D>",
  "runtime_dir": "<绝对原生运行基址 R>",
  "backend": "file",
  "expected_instance": "<非零小写 UUID>",
  "project_id": "<非零小写 UUID>",
  "workspace_id": "<非零小写 UUID>",
  "workspace_root": "<绝对原生工作区路径 Root>",
  "principal_id": "<非零小写 UUID>"
}
```

## 定向认证、发布锁与两跳只读协议

1. **目标固定与复核**：`OverviewControl` 校验私有非 Git 目录 `D`、`R`、实例运行子目录、忙态 `daemon.lock` 与原生 `Root` 共五个对象身份，拒绝 `MNEMOSYNE_AUTH_TOKEN` 环境覆盖。要求端点 `v2`、精确控制版本 `1.4`、`127.0.0.1` 非零端口、默认路由、匹配实例 UUID、匹配后端、`credential_generation > 0`、未撤销及**存活的同一发布锁**全部成立后才按 `CredentialManager::load(Some(expected))` 单次取密。取密前后、每跳收发前后与最终输出前均复核全部对象及完整端点（含代次）；任何变化立即丢弃本轮结果，不自动跟随轮换、不重试。
2. **原生后端发布证据**：`publish_endpoint_atomic` 将先在临时端点对象获取排他锁、跨原子替换保留句柄的机制扩展至未撤销的 `ProtectedSecretFile` 与 `OsKeyring`（`EnvOverride` 与撤销分支不变）。若文件系统不支持发布锁或旧实例无存活发布证据，E.2 在取密前以 `publication_unverified` 失败，绝不借旧宽松接口试探。E.1a `status --summary`、`stop --expect-instance` 与 E.1b `start --checked` 保持原有 `file`-only 约束不变。
3. **第一跳 `GET /control/v1/status`**：`PhaseCapabilities` 新增向后兼容布尔位 `overview_v1`（缺省 `false`，新 Daemon 声明 `true`）。核对实例、地址、后端、代次、协议完全一致，`singleton_daemon`、`project_write_permits_v1`、`overview_v1` 全真，以及 `integrity_ok`、`foreign_keys_enabled`、`WAL`、`schema_version == 13`；不满足时不发第二跳。
4. **第二跳 `POST /control/v1/overview`**：
   - 在外层 `security_guard` 中对精确路径 `/control/v1/overview` 强制单一匹配 `x-mnemosyne-instance`、无 query、`POST` 方法与 `min(max_request_body_bytes, 2048)` 原始请求体读取上限（不修改既有 `/control/v1/status` 等路由上限）。
   - 格式可识别的普通 Agent bearer（`Bearer mna1_<64-hex>`）在进入 `authenticate_agent` 及任何 SQL 之前直接返回 `403`，不推进持久 `security_clock.last_accepted_ms`。
   - 工作区匹配采用每次新 `request_id` 绑定的域分离 SHA-256 `workspace_proof`（`mnemosyne/e2/native/v1\0` + 三个原始 UUID 字节 + 大端长度前缀 `canonical_path` 与 `object_key`），原始路径与对象键不跨 HTTP 传输，证明值不落盘、不输出且不充当授权凭证。
   - 获取 `management.try_lock_owned()`（忙返回 `409`），入队前与返回前复核 `management_backend(generation)`、实例 UUID 与 `expected_generation`，直接 `await` 单次 `StorageHandle::read_with_options`（立即背压、队列 `<= 500ms`、执行 `<= 1000ms`）内的 `DEFERRED` 只读事务，响应上限 `8192 B`。

## 服务端投影、本地观察与输出码

- **服务端事实（`server.facts`）**：仅点查目标项目、联合点查目标工作区、点查普通 Agent 主体、读取目标 grant 与 `other_grants` 布尔存在性。项目与主体均存在时，使用既有 `identity_credentials_principal_id` 与 `identity_issuances_principal` 索引各 `LIMIT 33` 统计凭据（任一 `> 32` 报 `credentials.state = "unknown"`、计数全 `null` 并记 `credential_limit`，不输出截断值）。仅只读 `clock.floor` 与单次 `disclosure_time`，不刷新 `latest`/锚点、不清故障闩锁、不持久化时间。`permit` 按 `write_permit_open_project` 索引只读当前未关闭行并交叉核验 v13 约束（矛盾返回 `500`）；无行、其他主体持有或超过 24h 保留披露窗口统一报 `none_visible`，不将他人或过期许可误报为不存在。`remaining_ms_at_sample` 为服务端采样时保守余量，非本机实时倒计时。
- **本地交付观察（`local`）**：仅当 `project == "registered"`、`subject == "agent"` 且 `workspace == "matched"` 时执行；否则 `local = null`。以 `create = false` 只读打开既有 `workspace-config.lock` 并尝试非阻塞共享锁（绝不创建锁文件、不运行 Git、不扫描候选目录）。严格校验 `workspace-config-v1.json` 与对应 `workspace-role-<hash>.json`，仅对工作区内安装按 `adapters::layout` 的固定文件数、顺序与 SHA-256 摘要结合单句柄私有单链接对象身份判定 `files = matched | drift | unknown`。`Receipt` 不包含工具白名单或实时凭据绑定；Antigravity 仓外导出（`root_key != source_key`）不探测仓外目录，固定报 `files = "unknown"`（`files_unverified`）。
- **未证实项（`unobserved`）**：`app_loaded`、`approval`、`bridge`、`credential_possession` 固定为 `"unknown"`。
- **四类退出码**：
  - `0`（`complete`）：`reasons = []`，规定观测完整（含无 grant、凭据撤销/过期、无可见许可或许可余额为 `0` 等确定状态）。
  - `3`（`partial`）：目标实例已确认，但存在固定 partial 原因（`clock_unknown`、`credential_limit`、`credential_time_unknown`、`files_unverified`、`other_grants`、`pending_issuance`、`permit_unknown`、`project_missing`、`receipt_unverified`、`role_mismatch`、`subject_missing`、`workspace_unverified`，升序去重）。
  - `1`（`unavailable`）：无法确认可信目标或完整服务端快照，`server = null`、`local = null`，保留单个致命原因码。
  - `2`（`invalid`）：命令行或 stdin 语法/静态约束错误，`reasons = ["invalid_input"]`，`server = null`、`local = null`。

## 验证边界

- **本机隔离合成验证**：覆盖协议 DTO 负向矩阵、单 worker `EXPLAIN QUERY PLAN` 索引核验与并发屏障只读零持久变更证明、控制路由安全头/Agent 认证前 `403`/2048 B 请求体上限、`OverviewControl` 受控 provider 边界（含 `os_keyring` 发布锁元数据路径）、CLI 参数与 stdin 超限/停输超时、UTF-8 空格与中文路径、Codex/Antigravity 本地交付与全路径哨兵零回显。
- **未执行项（`NOT RUN`）**：真实用户数据库、本机真实 OS 钥匙串（Windows Credential Manager / macOS Keychain / Linux Secret Service）实名槽位读写、官方 Codex / Antigravity 客户端加载与审批联动、Linux x86_64 与 macOS ARM64 托管原生 CI 及远端依赖审计（待独立代码审查通过并获负责人授权后按实际 SHA 记录）。

### 2026-12-14 · bad6512 后的审查整改

- 两跳均只接受 HTTP 200。第一跳按固定的 1.4 状态结构核对实例、代次、能力与健康字段，缺少 overview 能力的旧服务仍返回 unsupported。第二跳拒绝省略应显式为 null 的字段、位置数组、已知有效凭据为零却有活动许可、无法由 v13 限额产生的余额组合。CLI 校验结果类型、原因列表与观测是否一致。
- Windows 隔离合成测试在 SQLite 读任务排队时验证轮换、管理停机和重复查询均返回 409，外部取消后拒绝返回旧快照。受控 HTTP 对端收到第二跳后轮换文件凭据并重新发布端点，客户端丢弃旧响应且不重发。配置观察读取文件后、复核回执前，实际 apply/remove 均被共享锁挡住，绕过锁替换回执时观察降为 unknown。采样结束后的变化仍需重新查询。
- 本地 PASS。cargo fmt、workspace 与 storage 单包 check、全目标 Clippy 严格检查、workspace 测试 185 项通过。默认跳过的 v12 兼容用例另以 d9c92b5 离线构建的二进制通过 1 项。probe、工具轨迹 3 项、stdio smoke、phase1a_bench 均通过。独立增量复核和本次三平台 CI 尚未执行。
- 增量复核后补齐两个请求入口的对象限制。按字段顺序构造的合法值数组在修复前触发 CLI 退出 1、HTTP 200，修复后分别返回退出 2（invalid_input）和 HTTP 400（INVALID_ARGUMENT）。两条入口回归均在 Windows 通过。
