# ADR-007 · 工程规范、工具链与依赖治理

- **状态**：`accepted`（2026-12-06 负责人批准）

## 背景与约束

Mnemosyne 作为跨平台、安全敏感的本地基础设施，需要明确的开源许可证、可复现的 Rust 工具链与锁定依赖、自动化供应链安全检查，以及避免上游 CI 依赖漂移的确定性工作流。

## 候选方案

1. 单一许可证、浮动工具链与按标签引用 GitHub Actions（存在生态兼容、构建不可复现及供应链劫持风险）。
2. 采用 Rust 生态标准双许可证、固定已验证工具链、引入 `cargo-audit` + `cargo-deny` 审计并全量 Commit SHA 锁定第三方 Actions（推荐）。

## 决定

1. **开源许可证**：采用 **`MIT OR Apache-2.0`** 双许可证，在仓库根目录提供 [LICENSE-MIT](../../LICENSE-MIT) 与 [LICENSE-APACHE](../../LICENSE-APACHE)，并在 [Cargo.toml](../../Cargo.toml) `[workspace.package]` 统一声明 `license = "MIT OR Apache-2.0"`。
2. **Rust Edition 与初始工具链**：采用 **Rust Edition 2024**；初始开发工具链通过 [rust-toolchain.toml](../../rust-toolchain.toml) 固定为已实测验证的 **Rust `1.96.0`**（附 `rustfmt`、`clippy`），配合提交至仓库的 `Cargo.lock` 与 `--locked` 构建确保可复现。
3. **MSRV 政策**：最低支持 Rust 版本（MSRV）严格根据实际锁定依赖要求与实测验证结果确定（当前 `rust-version = "1.96"`），**不得宣称未经实际测试验证的更低版本兼容性**；未来升级依赖或放宽 MSRV 必须经过三平台 CI 实测并更新记录。
4. **依赖安全与许可审计**：正式采用 **`cargo-audit`**（基于 RustSec Advisory Database 检测漏洞）与 **`cargo-deny`**（通过根目录 [deny.toml](../../deny.toml) 强制检查许可证白名单、恶意/未知源、通配符依赖与安全通告）。CI 在独立 `audit` 作业中执行 `cargo deny check` 与 `cargo audit`。
5. **第三方 GitHub Actions 锁定规范**：所有第三方 GitHub Actions 必须以**完整 40 位 Commit SHA** 引用（可附加版本号注释提升可读性），禁止仅引用可变 tag 或分支名；工作流须明确区分 Action 自身运行环境（如 `node24` / `composite`）与测试脚本使用的 Node.js 运行时版本。

## 后果与验证

- 经 `cargo metadata --locked` 核验，Phase 0 当前全部 112 个传递依赖均为宽松许可证（`MIT`、`Apache-2.0`、`BSD-3-Clause`、`Unicode-3.0` 等），与 `MIT OR Apache-2.0` 完全兼容。
- `deny.toml` 策略拒绝非 crates.io 未知源、未知 git 源、通配符版本及未列明的传染性许可证，并对传递重复版本（如当前 `syn` 2.x/3.x）发出告警以便持续追踪。
- Phase 5 正式发行前再另行确立 Windows 代码签名证书、macOS 公证身份、SBOM 生成及更新渠道。
