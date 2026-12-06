# ADR-001 · 原生平台基线与分发边界

- **状态**：`accepted`（2026-12-06 负责人批准）

## 背景与约束

Mnemosyne 坚持 Cross-platform First 与 Headless First，Windows x86_64、Linux x86_64、macOS ARM64 均为 Tier 1，WSL2 单列互操作专项，其余桌面架构为 Tier 2。交叉编译只能补充静态类型检查，不能替代目标 OS 上的进程、信号、环回套接字与本地客户端行为实测。

GitHub 托管的 `ubuntu-22.04` 镜像已于 2026-09-17 进入弃用期并将于 2027-04-17 退役，继续绑定旧镜像会导致 CI 断档风险。

## 候选方案

1. 继续绑定 `ubuntu-22.04` 同时作为 CI 与发行 glibc 基线（面临 2027-04 退役）。
2. 将 Linux Tier 1 CI 迁移至 `ubuntu-24.04`，并将 CI 运行环境与未来发行包的 glibc 兼容基线解耦（推荐）。

## 决定

1. **Tier 1 平台不变**：保持 Windows x86_64、Linux x86_64、macOS ARM64 一级支持地位，不因环境限制降级 Tier 1。
2. **原生 CI Runner 矩阵**：采用 GitHub Actions 原生托管 runner——`windows-2022`（`x86_64-pc-windows-msvc`）、`ubuntu-24.04`（`x86_64-unknown-linux-gnu`）、`macos-15`（`aarch64-apple-darwin`），每个作业内校验 `rustc -vV` host 并实际编译运行原生测试与 smoke test。
3. **CI 与发行包 glibc 基线分离**：`ubuntu-24.04` 仅代表当前主线原生 CI 验证环境；若 Phase 5 发行包需要支持更低版本 glibc，则通过独立容器或专用发布矩阵构建并在目标系统实测，不得以 `ubuntu-24.04` 构建产物隐式宣称兼容更老 libc。
4. **macOS ARM64 验证方式**：通过 GitHub Actions 原生 ARM64 runner（`macos-15`）完成编译、单测与协议 smoke 验证，不以交叉编译替代原生运行。
5. **WSL2 与 Tier 2 边界**：WSL2 作为独立互操作专项验证，不计入原生 Linux Tier 1 证据；Windows ARM64、Linux ARM64、macOS x86_64 维持 Tier 2，未实测前标注实验性/未验证。

## 后果与验证

- 所有 Tier 1 平台均具备未进入退役期的原生托管 runner，可长期稳定运行。
- Windows Server 托管 runner 不能替代 Windows 11 桌面客户端实测；官方客户端接入仍需真机留证（见 [平台与客户端兼容性](../compatibility.md)）。
- Phase 0 仅提供源码构建与探针验证，不交付安装包；具体发布格式与老发行版 glibc 下限推迟至 Phase 5 前评估。
