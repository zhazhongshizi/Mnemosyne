# Phase 0 架构决策记录

经项目负责人审阅批准，Phase 0 全部七份架构决策记录（**ADR-001 至 ADR-007**）已收尾定案：其中 **ADR-001、ADR-002、ADR-004、ADR-005、ADR-006、ADR-007** 为完全批准（**accepted**）；**ADR-003** 为**有条件批准（accepted · conditional）**——专用数据库线程、有界请求通道与 WAL/一致性热备架构方向已获批，而 `rusqlite`（`bundled` SQLite）驱动及 FTS5 分词组合选型须通过 Phase 1 初始子阶段实测门禁后最终锁定。后续若有重大架构变更，须另立新 ADR 并链接被替代记录，禁止静默改写已批准决策。

| 记录 | 状态 | 核心决策范围与待验证条件 |
|---|---|---|
| [001 平台与分发](001-platform.md) | **accepted** | Tier 1 三平台基线、`ubuntu-24.04` 原生 CI 与发行包 glibc 解耦、macOS ARM64 原生 Runner、WSL2 单列专项 |
| [002 单服务与传输](002-transport.md) | **accepted** | 每数据目录 OS 单例锁（禁仅靠 PID 文件）、`127.0.0.1` Streamable HTTP + 无状态 `stdio` 薄桥、受保护运行时端点发现、异常退出/重连/版本兼容/凭据轮换、WSL2 Interop 薄桥；Phase 1 验证锁竞争与恢复 |
| [003 SQLite 与检索](003-storage.md) | **accepted（有条件批准）** | **架构已批准**：专用 DB 线程 + 有界请求通道 + 背压/超时/提交后语义 + WAL/外键/迁移回滚/在线热备；**选型待验证**：Phase 1 初始子阶段实测 `rusqlite`（保留重评 `sqlx`）并对比 FTS5 默认分词、`trigram` 与精确匹配（覆盖 6 类中英/代码/路径语料） |
| [004 身份、修订与删除](004-identity.md) | **accepted** | 服务端生成 7 类身份/版本标识、显式工作区与 Git Worktree 映射、带作用域/TTL/内容冲突检测的幂等键、单事务修订 CAS、来源与验证分离、不可信记忆边界、归档/删除/管理级彻底清除及跨项目独立授权；Phase 1 验证并发冲突与清理无残留 |
| [005 客户端能力](005-adapters.md) | **accepted** | MCP/Plugin/Hooks/ACP 独立职责、外围适配器严禁入核或直连 DB、实测版本能力矩阵、未验证能力保持 `unknown`、Hook 缺失时降级 Skill/手动 MCP/CLI、程序化调度留待 Phase 4 |
| [006 通信与凭据安全](006-security.md) | **accepted** | 本地受认证 HTTP + `mnemosyne mcp` `stdio` 薄桥、OS 安全凭据存储与无桌面 Linux `0600` 分级回退、WSL2 Interop 跨边界策略 |
| [007 工程规范与治理](007-release.md) | **accepted** | `MIT OR Apache-2.0` 双许可、Rust Edition 2024 / `1.96.0`、MSRV 实测原则、`cargo-audit` + `cargo-deny` 审计、GitHub Actions 全量 40 位 Commit SHA 锁定 |
