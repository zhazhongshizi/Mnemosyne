# Phase 0 架构决策记录

经负责人审批，**ADR-001、ADR-006、ADR-007** 已定案为 **accepted**；其余四份（**ADR-002、ADR-003、ADR-004、ADR-005**）仍为 **proposed**，待 Phase 1 进入前由负责人确认。重大调整另立 ADR，并链接被替代的记录。

| 记录 | 状态 | 核心决策范围 |
|---|---|---|
| [001 平台与分发](001-platform.md) | **accepted** | Tier 1 三平台基线、`ubuntu-24.04` CI 与发行 glibc 解耦、macOS ARM64 原生 Runner |
| [002 单服务与传输](002-transport.md) | proposed | 单例锁、受保护端点发现、重启恢复与 HTTP/stdio 协议细节 |
| [003 SQLite 与检索](003-storage.md) | proposed | SQLite 驱动选型、WAL/备份恢复与中文/代码检索验证门槛 |
| [004 身份、修订与删除](004-identity.md) | proposed | 项目范围、认证主体映射、修订冲突与归档/硬删除边界 |
| [005 客户端能力](005-adapters.md) | proposed | MCP、插件、Hook 与 ACP/App Server 能力边界及降级 |
| [006 通信与凭据安全](006-security.md) | **accepted** | 本地受认证 HTTP + `mnemosyne mcp` stdio 薄桥、OS/无桌面 Linux 凭据策略、WSL2 Interop |
| [007 工程规范与治理](007-release.md) | **accepted** | `MIT OR Apache-2.0` 双许可、Rust 2024 / 1.96.0、MSRV 实测原则、`cargo-audit`/`cargo-deny`、SHA 锁定 |
