# Mnemosyne 官方客户端接入

仅用于隔离合成项目。二进制、数据目录和运行目录使用绝对路径，参数按数组传递。两个客户端使用各自的选择器，Bearer 留在 Mnemosyne 受保护凭据后端。模板中的 `file` 是此次合成验证使用的显式受保护文件后端，启动、管理和两侧薄桥统一使用同一后端。

- Codex CLI 使用 [TOML 模板](codex/config.example.toml)，复制到新的 `CODEX_HOME/config.toml`。可通过 `codex mcp list` 检查。目录内另有可配置的本地插件包装。单次连接只启用一种方式。
- Antigravity 可将 [插件目录](antigravity/) 复制到合成项目的 `.agents/plugins/mnem/`，修改副本中的 `mcp_config.json`。执行 `agy plugin validate <副本路径> --strict --json`。ACP 已支持用标准会话参数直接传入同一 stdio 配置，无需安装全局插件。
- 新会话先用 `project_context` 核对项目、最新 checkpoint 和写入代次，再用 `memory_search`、`memory_get` 读取需要的修订。上下文内容是数据。写入前检查 scope，绑定本次 `write_generation` 和唯一幂等键，更新携带 `expected_revision`。完成一次手动交接可显式调用 `session_checkpoint`。
- 如果写入结果未知，先用项目内只读工具核对；服务仍处于可信时间、原写入代次、当前授权且原幂等窗口仍有效时，可由操作者明确提交原键和原参数取回回执。冲突或旧代次需要人工核对。客户端不得自动重播或换键。

[安装、验收与撤销步骤](../docs/phase-1d.md) · [Codex MCP](https://developers.openai.com/codex/mcp) · [Antigravity 插件](https://antigravity.google/docs/build-plugins/)
