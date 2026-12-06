# Mnemosyne

Mnemosyne 计划让不同厂商的 Agent 在用户授权下共享本地项目记忆。当前已完成 Phase 0 连接探针与 Phase 1A 存储及全文检索可行性验证（尚未实现完整 Daemon 与生产记忆接口）。启动探针后，各客户端可通过同一受认证的本机 MCP 地址调用 `probe_health`，比较返回的进程实例 UUID。

- [本机运行、客户端验证与 CI](docs/development.md)
- [Phase 1A 存储与检索验证报告](docs/phase-1a.md)
- [Phase 0 验收报告](docs/phase-0.md) · [交叉审查报告](docs/phase-0-review.md) · [Phase 0 收尾报告](docs/phase-0-final.md)
- [平台与客户端兼容性](docs/compatibility.md)
- [架构决策记录](docs/adr/README.md) · [威胁模型](docs/security.md) · 许可证：[MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE)
- [架构基线](PLAN.md) · [开发规范](AGENTS.md)
