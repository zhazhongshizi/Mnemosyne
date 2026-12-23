# ADR-011 · 只读凭据生命周期、历史容量解耦与显式换证（Phase 1D/1E E.3c）

状态 **Proposed** · 2026-12-23。基线提交 `eb1c5a4073a50f03798db4f32b77cf08fbe7ab2e`（含 #23、#24）。本 ADR 仅覆盖受信本机管理员、隔离合成数据、单份已安装 `file` 后端只读交付与原位 v13→v14 升级；双端同库交付、系统钥匙串、自动续证及真实用户数据迁移不在本决策范围内。关联既有已接受决策：[ADR-002](002-transport.md)、[ADR-003](003-storage.md)、[ADR-004](004-identity.md)、[ADR-005](005-adapters.md)、[ADR-006](006-security.md)、[ADR-010](010-project-discovery.md) 及 [ADR-008](008-offline-recovery.md) / [ADR-009](009-project-write-permits.md) 现有边界。

## 问题背景

主线 v13 / 控制协议 `1.4` 在长期复用同一合成项目、原库、原工作区和只读主体时存在四类耦合问题：

1. **累计历史 32 行上限误拒**：`verify_reader_snapshot` 对全库 `identity_agent_credentials` 先取 33 行再过滤撤销/过期，且对 `identity_agent_issuances` 全表先取 33 行（含 `cleaned`）；同时 `daily remember/status/park/reconcile` 强依赖 E.2 概览的按主体 32 行计数。累计历史一旦超过 32 行，唯一有效读方仍会被拒。
2. **旧普通证缺乏交付与授权版本绑定**：既有普通凭据仅关联主体，读取时随主体当前 grant 动态变化，缺乏“仅绑定原项目 P、原工作区 W、原主体 S、确切授权版本 `auth_version` 及单一只读交付”的持久约束。
3. **停机期满接管顺序风险**：E.3b `daily resume` 先执行 `lock.promote(b)` 再打开数据库验证读方；若凭据在停机期间已到期，会先推进锁与 pending 才报错，且缺少受控离线换证通道。
4. **单次换证与中断对账缺口**：不能通过串联独立签发与撤销命令完成换证（会产生双活窗口或残槽），也不能绕过受管安装条件校验或破坏 #24 已验证的 `resume-pending-v1.json` 边界。

## 核心架构决策

### 1. 解耦“历史计数”与“精确读方准入”

- **保留 E.2 v1 合同不变**：`POST /control/v1/overview` 及 `read_credentials_summary` 继续保留按主体探测 33 行并在超限时返回 `unknown` / `credential_limit` 的既有语义，不改分页（32）与未决上限（128）。
- **共用单快照精确准入**：在 `StorageWorker` 抽出 `evaluate_reader_snapshot`，单事务内结合同一 `SecurityClock` 样本执行：
  1. 主键点查目标 `credential_id`，校验所有者、后端、时间关系、未撤销及 `scoped_reader` 绑定；
  2. 利用新增部分索引 `identity_open_by_expiry ON identity_agent_credentials(expires_at_ms, credential_id) WHERE revoked_at_ms IS NULL`，以 `expires_at_ms > sample.wall_ms`（严格使用下界 `wall_ms`，不得用 `upper_wall` 排除时间不确定候选）顺序取 `LIMIT 2`，确保全库最多仅目标一项候选（确定过期换证模式须为 0 项）；
  3. 对 `identity_agent_issuances` 仅执行两项 `EXISTS`（存在 `incomplete`/`cleanup_pending` 且排除当前换证操作自身，或与目标 `credential_id` 撞号），`cleaned` 不占准入名额。
- **定向管理投影 `POST /control/v1/daily-reader`（控制协议 `1.5`）**：复用实例头、请求 ID、工作区证明与 `PublicationPin`，增加从持锁受管安装读取的精确 `selector` 与内部 `delivery_binding`。返回目标状态（`active` / `expired` / `blocked`）、原因、保守剩余时间 `remaining_ms` 与是否可换 `reissue_eligible`。仅管理员可调用（普通 Agent 令牌在认证前返回 403 且不推进时钟），`PREPARED` 阶段仅放行 `/status`、`/overview` 与 `/daily-reader`，禁止换证、签发或业务 MCP。

### 2. SQLite v14 增量迁移与受限只读凭据（`scoped_reader`）

- **不删历史，追加 v14 迁移**（`crates/storage/src/reader_lifecycle_v14.sql`）：
  - 在 `identity_agent_credentials` 追加 `credential_kind TEXT NOT NULL DEFAULT 'legacy' CHECK(credential_kind IN ('legacy', 'scoped_reader'))`，历史行保持 `legacy`，绝不静默升级旧证。
  - 建立 `identity_open_by_expiry` 部分索引。
  - 建立 `identity_reader_bindings` 表，固化 `credential_id`、`predecessor_credential_id`、`operation_id`（三者均独立 UNIQUE）、`principal_id`、`project_id`、`workspace_id`、`delivery_binding`、`auth_version`、`approved_ttl_seconds`、`auth_deadline_ms`。通过复合外键 `(credential_id, principal_id)` 校验归属；不对 `workspace_id` 或 grant 设阻止解绑的外键。
- **服务端全入口强制限域**：`authenticate_agent`、`list_projects`、`project_access`、`write_guard::authorize` 与 `issue_project_write_permit` 均强制核对 `scoped_reader`：
  - 缺绑定行直接拒绝，永不回退 `legacy`；
  - 仅允许绑定项目、原原生工作区仍登记、确切 `auth_version` 的唯一 `read` grant、无其他项目 grant、且未超过 `auth_deadline_ms`；
  - 严禁获取或使用任何项目写许可；
  - `set_project_grant`（变更角色、撤权、新增其他项目 grant）与 `unbind_workspace` 在同一事务中撤销关联未撤 `scoped_reader` 并写入 `revoke_credential` 审计；后续重授或移除多余 grant 不会复活已撤销的 `scoped_reader`。

### 3. 控制协议 `1.5` / Schema `v14` 协商与显式原位升级

- **严格配对校验**：`1.5` 仅与 `v14` 配对，`1.4` 仅与 `v13` 配对，混配或未来版本（`> 1.5` / `> 14`）一律拒绝；不全局放宽版本校验。
- **无隐式迁移**：普通 `daily resume --confirm` 遇到 v13 立即以 `upgrade_required` 拒绝，绝不隐式建库或升级。
- **显式升级路径**：
  - 在线 v13 因 `credential_limit` 或到期无法普通 `park` 时，提供迁移专用 `daily park --for-upgrade --confirm`，生成独立 `parked-upgrade-v1.json`（与 `parked-v1.json` 严格互斥，普通 `resume` 拒绝接受）。
  - 停机后通过 `daily resume --upgrade --reissue --confirm` 显式顺序执行：（1）只读预检 v13 头、锁、完整原停机证据与身份；（2）在独占 `daemon.lock` 下由 Daemon 子端在完整停机证据与实时提交门保护下以 `BEGIN IMMEDIATE` 执行 v13→v14 迁移并核验完整性与外键（失败完整回滚保持 v13）；（3）执行首次受限读证换证并更新受管安装与交接摘要；（4）建立全新独立的原生 `resume` 尝试（仅此单次允许前代 `1.4` 启动账本），完成 `PREPARED` → `ACTIVATE` → 目标实例切换。迁移已成功但换证未完成时保持停机，从 v14 现场核对，不重复迁移也不伪造 `1.5` 启动记录；若迁移与首次 `scoped_reader` 换证均已完成但在独立启动 B 前中断，再次执行 `daily resume --upgrade --reissue --confirm` 识别已有覆盖切换窗口的有效 `scoped_reader` 并直接续办启动，不重复签发第二张读证。兼容 1.4/v13 遗留的未推进 `resume-pending-v1.json` 离线对账丢弃，不误触发迁移。

### 4. 单一受控换证边界（在线 + 停机）与 `reissue-pending-v1.json`

- **TTL 不扩大已有权限**：换证有效期取 `min(86400s, 原证签发跨度, 当前已批准上限, 可选请求上限)`，若有 `auth_deadline_ms` 则截断至该时刻且剩余不足以切换时拒绝。
- **在线换证（`daily reissue --confirm`）**：经固定实例与管理员认证调用 `POST /control/v1/daily-reissue`（`prepare` → 本地写 `reissue-pending-v1.json` → `commit`）。`Status` 严格只读（命中未过期内存 `Prepare` 返回 `Prepared` 且绝不修改或干扰无关操作）；`CleanupUncommitted` 在同一管理互斥下先封住匹配的内存 `Prepare` 并记录有界已中止 `operation_id` 历史，使迟到的旧 `Commit` 必返 `409 Conflict` 且不干扰其他独立 `Prepare`；持久 `identity_agent_issuances` 查询与清理均强制核对 `principal_id`、`data_dir_id` 与 `backend = 'protected_file'` 归属，不匹配即返回 `Conflict`/`409` 且不删任何槽。`commit` 在单事务内重验版本、旧证未撤、安全时钟、零其他候选与本操作 `incomplete`，原子 CAS 撤旧、插新 `scoped_reader`、写 `identity_reader_bindings`、记签发与撤销审计并删 `incomplete`，确保任一中断点均不会出现双活凭据。
- **变更前完整校验与受管交付对象锁**：在线/停机换证与对账在修改任何受管配置、删旧槽或更新交接之前，均强制核对真实磁盘 `database_key`、`profile_key`/`profile_sha256`、`auth_version`、`approved_ttl_seconds`、停机原交接键/摘要与清洁停机回执（离线），以及新 `.token` 槽完整性（存在、私有单链接、selector 匹配、TOCTOU 复查，**即使新证已到期亦不可跳过**）和旧 `.token` 槽原对象身份。`replace_installed_reader_with_held_lock` 对旧文件、未变更文件（如 Antigravity `plugin.json`）、目标路径（`rename` 前）与 `workspace-config-v1.json` 均实施严格对象身份校验，拒绝同内容异对象替换与漂移覆盖；未知替换旧槽拒绝删除并报错（`old_slot_changed`），清理失败绝不吞错、不清除 `reissue-pending-v1.json`、不报告完成（`old_slot_cleanup_failed`），明确区分 DB 撤销与槽清理状态。
- **停机预检与停机换证（`daily resume --reissue --confirm`）**：
  - 普通 `daily resume --confirm` 在 `lock.promote(b)` **之前**由持原 `daemon.lock` 的 Daemon 子端以 `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NOFOLLOW` + `PRAGMA query_only = ON`（`?mode=ro&immutable=1`）执行零边车只读预检。若读证已过期或保守余量不足，不推进 `daemon.lock`、不建新实例、保留原 `parked-v1.json`，直接返回 `reader_expired`。
  - 停机换证父端在任何写入前、Daemon 维护子端在独占 `daemon.lock` 内且 `ReissueCommit` 提交门之前，均复用正常 `stopped` 的完整原停机证据核验（pins、目录与数据库对象身份、原 `shutdown.json` 键与 SHA-256、无端点/无 SQLite 边车、受管交付摘要、schema v14），并由维护子端核对本次已发布 `reissue-pending-v1.json` 的精确键/摘要与全部绑定字段，超时/取消/漂移阻断迟到写入；期间不轮换管理员、不改变 `daemon.lock` 诊断、不发布端点、不追加启动账本；收尾并核实零边车后条件更新交接摘要，再发起独立的原生 `resume`。
- **互斥 pending 与幂等对账**：`reissue-pending-v1.json`（上限 8 KiB，无秘密/业务内容）与 `resume-pending-v1.json` 严格互斥，并存即报 `inspect`。对账始终以 DB 提交证据优先于本地阶段标记：在线未提交路径一律经 `CleanupUncommitted` 封堵原操作后再清 pending；已提交则仅在核验真实 DB/交接/新旧槽之后，针对同一操作与同一新旧 selector 组合幂等向前补齐受管文件/交接与旧槽清理，不重签、不复活旧证、不自动启动或激活；完整保留 #24 `resume-pending-v1.json` 全部阻断与 `offline_progressed` 规则。

## 安全边界与已知取舍

- SQLite 事务提交与文件系统替换之间存在短暂的无可用配置窗口，本设计不宣称跨介质原子或掉电恢复，依赖 `reissue-pending-v1.json` 显式向前/回退对账。
- 维持固定 selector 机制，换证后需用户在原工作区重载 MCP 或新开客户端会话，换取无需长期可重定向凭据别名的清晰撤销边界。
- 历史凭据行与审计永久保留以维持防撞号与外键完整性，磁盘占用随换证轮数线性增长，而准入查询通过部分索引保持 O(1) 步数无关历史规模。

## 合成验收基线

详见 [E.3c 合成验收记录](../phase-1de-e3c-synthetic-acceptance.md)，覆盖设计第 6 节 A–G 全部验证组（10,000+ 历史容量与查询计划/步数不变性、受控时钟与 40+ 轮换证、双项目/双主体/双工作区越权与撤权不可复活、全断点中断与并发对账、#24 回归与零派发负例、v13→v14 迁移及回滚与 Codex/Antigravity 盲读、以及操作成本核对）。
