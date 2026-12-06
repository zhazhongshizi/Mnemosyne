# ADR-001 · 原生平台与分发边界

**状态** proposed。Windows x86_64、Linux x86_64、macOS ARM64 均为 Tier 1。WSL2 单列互操作专项。

**候选与决定** 交叉编译可以补充类型检查，但不能运行本机进程与套接字测试。采用 GitHub 原生 `windows-2022`、`ubuntu-22.04`、`macos-15`，在作业内核对 rustc host，并实际启动二进制。建议第一轮最低验证目标为 Windows 11 x64、Ubuntu 22.04/glibc 2.35、macOS 15 ARM64。Windows Server runner 不能替代 Windows 11 桌面实测。[GitHub runner 列表](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)

**后果与验证** Linux 构建产物不能据此承诺更老 libc；最低 OS 仍需对应系统测试。待负责人确认最低版本、受支持的 Linux 发行范围和发布格式。Phase 0 只提供源码构建，Tier 2 尚无验收。[实测矩阵](../compatibility.md)
