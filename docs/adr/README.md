# Phase 0 / 1A 架构决策记录总表

经项目负责人审阅批准，全部七份基础架构决策记录（**ADR-001 至 ADR-007**）均已正式定案为 **accepted**（其中 [ADR-003](003-storage.md) 在完成 [Phase 1A 三平台存储与检索实测](../phase-1a.md) 后已正式锁定驱动与分词选型）。后续若有重大架构变更，须另立新 ADR 并链接被替代记录，禁止静默改写已批准决策。

| 记录 | 状态 | 核心批准决策 |
|---|---|---|
| [001 平台与分发](001-platform.md) | **accepted** | Tier 1 三平台基线、`ubuntu-24.04` 原生 CI 与发行包 glibc 解耦、macOS ARM64 原生 Runner、WSL2 单列专项 |
| [002 单服务与传输](002-transport.md) | **accepted** | 每数据目录 OS 单例锁（禁仅靠 PID 文件）、`127.0.0.1` Streamable HTTP + 无状态 `mnemosyne mcp` `stdio` 薄桥、受保护运行时端点发现、异常退出/有界重连/版本兼容/凭据轮换、WSL2 Interop 薄桥 |
| [003 SQLite 与检索](003-storage.md) | **accepted** | 锁定 `rusqlite 0.43` + `bundled` SQLite `3.54.1`（暂不切 `sqlx`）；专用 DB 线程 + 有界通道 + 背压 + `ExecutionGate`/`progress_handler` + `COMMIT` 后持久语义；WAL/外键/事务迁移/在线热备；`FTS5 trigram` 主索引 + `< 3` 字符参数化转义子串回退，强制项目级隔离、查询时间限制与结果数量限制 |
| [004 身份、修订与删除](004-identity.md) | **accepted** | 服务端生成 7 类身份/版本标识、显式工作区与 Git Worktree 映射、带作用域/TTL/内容冲突检测的幂等键、单事务修订 CAS、来源与验证分离、不可信记忆边界、归档/删除/管理级彻底清除及跨项目独立授权 |
| [005 客户端能力](005-adapters.md) | **accepted** | MCP/Plugin/Hooks/ACP 独立职责、外围适配器严禁入核或直连 DB、实测版本能力矩阵、未验证能力保持 `unknown`、Hook 缺失时降级 Skill/手动 MCP/CLI、程序化调度留待 Phase 4 |
| [006 通信与凭据安全](006-security.md) | **accepted** | 本地受认证 HTTP + `mnemosyne mcp` `stdio` 薄桥、OS 安全凭据存储与无桌面 Linux `0700`/`0600` 分级安全回退（禁静默明文降级）、WSL2 Interop 跨边界策略 |
| [007 工程规范与治理](007-release.md) | **accepted** | `MITNC-1.0` 单一许可、Rust Edition 2024 / `1.96.0`、MSRV 实测原则、`cargo-audit` + `cargo-deny` 审计、GitHub Actions 全量 40 位 Commit SHA 锁定 |

Phase 1E 候选：[ADR-008 受限离线封存与恢复](008-offline-recovery.md) 和[ADR-009 项目写入保护与短期许可证](009-project-write-permits.md)，状态均为 **Proposed**。写入许可证已在合成范围合并，见[阶段记录](../phase-1e.md#写入许可证与测试就绪判定)。

Phase 1D/1E A 批：[ADR-010 普通 Agent 的 MCP 项目发现](010-project-discovery.md)，状态 **Accepted**。

Phase 1D/1E E.3c：[ADR-011 只读凭据生命周期、历史容量解耦与显式换证](011-readonly-credential-lifecycle.md)，状态 **Proposed**（已在隔离合成范围实现，待独立审阅定案）。

Phase 1D/1E E.3d：[ADR-012 同一项目的两份受管只读交付](012-shared-readers.md)，状态 **Proposed**，见[合成验收矩阵](../phase-1de-e3d-synthetic-acceptance.md)。
