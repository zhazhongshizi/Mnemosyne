# Phase 0 验收报告

2026-12-06 · **本机双客户端接入已验证，Phase 0 门禁部分通过。**

Windows x86_64 上，Codex CLI 0.173.0 与 Google Antigravity CLI 1.5.25 的官方 runtime 先后访问了同一个受认证的 Rust MCP 服务。Codex 调用工具并返回同一实例 UUID。AGY 通过 ACP v1 建立独立会话，探针收到只有该客户端携带标记的已认证请求，并成功响应。本轮没有发送模型 prompt。AGY 模型主动调用工具、两个桌面 UI 和三个托管 runner 的结果仍需单独取证。

## 实现与边界

| 交付 | 理由 |
|---|---|
| [Workspace](../Cargo.toml)、[依赖锁](../Cargo.lock)、[工具链](../rust-toolchain.toml)、[探针](../crates/probe/src/main.rs) | 单一可执行 crate，固定 rmcp 3.12.1；一个端点和一个只读工具即可辨别共享进程。不创建未来阶段的 crate。 |
| [本机测试](../tests/probe.mjs)、[原生 CI](../.github/workflows/native.yml) | 分别覆盖协议、错误认证、客户端真实访问和原生 host 约束；CI 无需真实账户。 |
| [七份 ADR](adr/README.md)、[平台与能力矩阵](compatibility.md)、[威胁模型](security.md) | 逐项记录风险、选择、证据及待确认决策。 |
| [README](../README.md)、[开发指南](development.md) | 提供入口、启动/停止和复测命令。 |

完整阅读根目录 PLAN 与 AGENTS，保留原始规划文件及压缩包。初始目录没有 Git 仓库、源码、测试或 ADR。本轮创建本地仓库；没有设置远端、推送或发布。许可范围限于 Phase 0 以及用户单独要求的 Windows agy CLI 安装。

## 验证记录

本机 Windows x64 build 26200，rustc 1.96.0（stable 安装，x86_64-pc-windows-msvc），Node.js 24.22.2。本机用 `+stable` 或进程级 `RUSTUP_TOOLCHAIN=stable` 选择同一版本，避免重复安装相同编译器。初次沙箱 TCP 测试遇到 EACCES，之后在获准的本机环回环境完成。

| 检查 | 结果 | 证据或限制 |
|---|---|---|
| cargo fmt --all -- --check、cargo check --workspace --locked | PASS | 检查锁定依赖和生产入口 |
| cargo clippy --workspace --all-targets --locked -- -D warnings | PASS | 本机增量目录不能硬链接时 rustc 回退为复制，命令成功 |
| cargo test --workspace --locked | PASS | 1 个 Rust 单测，覆盖凭据编码和长度 |
| node tests/probe.mjs 的协议与边界检查 | PASS | 两个独立测试客户端完成初始化、工具发现与调用，UUID 一致。无有效 bearer 为 401，非法 Host/Origin 为 403，超大请求为 413 |
| 同次运行的 --codex 与 --agy | PASS，共享服务接入 | 新启动一个 Rust 服务，只生成一组地址和凭据。Codex 发现并调用 probe_health。AGY 列出同一地址，报告 ACP v1/http 能力并接受 session/new；服务完成带 AGY 专属标记的已认证请求并向测试发回固定回执。两端的证据都来自实际 runtime |
| AGY 模型工具调用、桌面 UI、插件安装/规则加载、真实登录与审批/取消 | NOT RUN | 当前验收使用临时项目，无模型 turn、无真实账号凭据注入。配置列表、ACP 创建会话和服务端回执均不证明模型工具调用 |
| WSL2 Arch Linux x86_64 → Windows 探针 | FAIL，当前 NAT 配置 | Windows 本机先成功调用，Arch 的 curl 对同一 127.0.0.1 端点返回退出码 7；wslinfo 报告 nat。没有修改网络模式、防火墙或监听地址 |
| 纯 WSL 构建 | NOT RUN | Arch 环境未发现 rustc、Cargo 或 Node。本轮未安装该发行版的工具链 |
| GitHub 托管 Windows x64 / Linux x64 / macOS ARM64 | NOT RUN | 工作流已定义原生 host 断言及 smoke；本仓库没有远端或 Actions run ID。本机 Windows 结果单列 |
| 文档与工作流静态检查 | PASS | 13 份交付文档中的 32 个相对链接可解析；实际 YAML 解析后核对三个 runner/host 对、host 断言、只读权限与 smoke 步骤 |

## 计划审查与建议

1. **区分服务、MCP 会话和厂商会话。** 无状态 HTTP 也能访问同一服务。若以后要支持 stdio，桥只承载传输；单例、授予项目权限及存储所有权应留在 daemon。单进程探针没有验证生产级单例锁。
2. **把客户端能力按操作验收。** 文档支持、配置存在、连接成功、模型调用和 UI 使用各有不同前置条件。建议 PLAN 采用上述证据列，避免以 CLI 的结果替代桌面验收。AGY 的 stdio 在本轮用于 ACP，AGY 到探针实际走 HTTP。
3. **把 Windows/WSL 跨境连接列为单独部署模式。** 本机 NAT 已复现 localhost 不互通；保持同环境优先。若需跨环境部署，应另行确定受保护传输与路径映射，保留单写入者。
4. **存储与分发保留选择门槛。** SQLite 驱动、中文/代码检索、热备与删除一致性需要 Phase 1 数据验证；最低 OS、项目许可证、签名和更新渠道需要负责人确认。建议测试基线见 ADR-001 与 ADR-007。

**门禁结论**：继续停留在 Phase 0。PLAN 要求三个 Tier 1 的原生 runner 编译且运行 smoke；进入 Phase 1 前应取得三个作业的成功记录，审定 ADR 的平台与安全边界。若将 AGY 实际工具调用纳入本轮追加验收，需使用官方认证与工具审批并记录模型回合的结果。当前交付未开展共享记忆、检索、GUI 或调度开发。
