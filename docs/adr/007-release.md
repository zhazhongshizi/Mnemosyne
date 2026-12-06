# ADR-007 · 工具链、依赖与发布

**状态** proposed。Phase 0 要可复现构建；发布许可证与签名主体由负责人决定。

**候选与决定** 本轮使用已在本机安装的 Rust 1.96.0，edition 2024，声明最低构建版本 1.96；工具链文件与 Cargo.lock 固定工具和依赖。官方 rmcp 3.12.1 负责 MCP（Apache-2.0），Axum 负责 HTTP 路由（MIT），Tokio 负责异步运行时和信号（MIT），uuid 生成跨平台实例 ID（Apache-2.0 OR MIT），subtle 比较固定格式凭据（BSD-3-Clause）。依赖均通过 Cargo，不要求系统数据库、GPU 或 GUI。

**后果与验证** 当前兼容声明限于锁定组合。升级 SDK 时重跑协议与真实客户端探针。发布前审查传递许可证、SBOM、签名/公证、安装与回滚；项目许可证、Windows 签名证书、macOS 公证身份和更新渠道待负责人选定。未创建安装包或更新服务。
