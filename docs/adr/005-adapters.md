# ADR-005 · 客户端能力及降级

**状态** proposed。MCP 提供工具；插件包装配置与技能；ACP 连接编辑器与独立 Agent runtime。三者有各自的权限和生命周期。

**候选与决定** Phase 0 优先测试两个官方 runtime 直接访问一个 HTTP MCP 工具。先以手动配置建立连接，再考虑厂商各自的打包、规则和 Hook。配置可见、工具发现、成功调用、UI 交互各自留证。声明缺失的能力保持 unknown。程序化执行候选为 Codex App Server/SDK、AGY Headless/ACP，在 Phase 4 才实现适配器。

**后果与验证** 独立 CLI 会话不能证明能唤醒现有桌面会话。Hook 只辅助保存，失败时由用户或 Skill 主动调用；服务端必须独立授权。建议把 PLAN 中“两边插件”细分为 CLI/App 的能力与测试行，再按版本确认。厂商政策、插件信任及账户条件见[兼容性矩阵](../compatibility.md)。
