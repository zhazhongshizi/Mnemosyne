# ADR-002 · 单服务与本地传输

**状态** proposed。多个客户端要访问同一进程，厂商会话 ID 和 MCP 会话 ID 都不适合作为服务身份。

**候选与决定** 优先同一 IPv4 loopback 上的 Streamable HTTP，通过调用同一只读工具比较启动时生成的 UUID。HTTP 由官方 rmcp 协商版本和处理消息，使用无会话状态的 JSON 响应。stdio 只在客户端能力需要时作为薄桥接入同一服务；每客户端独立启动有业务状态的 daemon 会造成数据分裂。探针不打开数据库，端口由 OS 分配。

**后果与验证** 端口、实例 UUID 和认证凭据各有用途。UUID 能验证同一运行实例，不能作为认证或未来的项目主键。重启后需要重新取得端点。生产版本需先设计每数据目录的单例锁、受保护的端点发现、令牌轮换和异常退出恢复；Phase 0 不据探针宣称这些能力。WSL2 优先在同一 OS 内运行，跨边界需有受保护的网络路由，不能让两个系统直接写同一数据库。[MCP 传输](https://modelcontextprotocol.io/specification/latest/basic/transports) · [Rust SDK](https://github.com/modelcontextprotocol/rust-sdk)
