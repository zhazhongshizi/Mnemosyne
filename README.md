# Mnemosyne

Mnemosyne 计划让不同厂商的 Agent 在用户授权下共享本地项目记忆。当前已完成 Phase 0 连接探针、Phase 1A 存储及全文检索可行性验证与 Phase 1B 跨平台单实例守护进程及安全通信层（含 `mnemosyne` CLI、受认证本地 Streamable HTTP、`mnemosyne mcp` 无状态 `stdio` 薄桥与 WSL2 Interop；尚未实现生产级项目与记忆 CRUD 接口）。

- [本机运行、客户端验证与 CI](docs/development.md)
- [Phase 1B 守护进程与安全通信验收报告](docs/phase-1b.md) · [Phase 1A 存储与检索验证报告](docs/phase-1a.md)
- [Phase 0 验收报告](docs/phase-0.md) · [交叉审查报告](docs/phase-0-review.md) · [Phase 0 收尾报告](docs/phase-0-final.md)
- [平台与客户端兼容性](docs/compatibility.md)
- [架构决策记录](docs/adr/README.md) · [威胁模型](docs/security.md) · 许可证：[MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE)
- [架构基线](PLAN.md) · [开发规范](AGENTS.md)
