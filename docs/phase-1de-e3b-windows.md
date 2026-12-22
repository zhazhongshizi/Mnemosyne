# E.3b Windows 合成验收与回归

## 2026-12-15 原始结果

**正常停机与显式重启 PASS，双 Desktop PARTIAL。** 受测候选为 `dc9e941`，Windows 11 x64 26200、NTFS、Rust 1.96.0、Node 24.22.2。保留[原始脱敏 JSON](evidence/phase-1de-e3b-windows.sanitized.json)的时间、构建摘要和当时的远端状态。

- Codex 和 Antigravity 分别使用独立的合成库，每库只有一份活动只读交付。每条链完成两次受控停机、离线核验和显式启动。共四次重启、六代实例，逐代按生成配置启动 stdio 桥，精确读回记忆和 checkpoint，核对来源、修订、引用、全文检索及越权拒绝。
- 原库文件身份、普通凭据、授权和配置保持连续。干净停机后只对等摘要副本做 SQLite 核账，七张业务表无异常变化，外键无错。管理凭据随代次轮换。收尾无有效普通凭据、授权、开放许可或测试进程。
- 36 项定向测试及同一个内容闭环按两种配置各执行一次，共 38 次通过。Codex CLI 0.173.0 的 App Server 在前两代各完成发现和四次读取。agy 1.5.25 在前两代通过插件严格校验，读取由测试驱动执行。两款 Desktop 的实际加载和人工审批均 NOT RUN。

## 2026-12-22 恢复核对

原始 JSON 中的候选提交、Git 树、七项构建输入和测试补丁 SHA-256 均匹配。把两份补丁分别应用到临时索引后逐树比对，结果如下。

| 补丁 | 原基线 | 完全匹配的本地提交 | 复用范围 |
|---|---|---|---|
| E3b-tests.patch | `dc9e941` | `7a9bd79` | 独立正常闭环、Storage 受控时钟过期用例和可选官方探针 |
| E3b-pending-implementation.patch | `7c16244` | `81b19e5` | 在线补完、离线核销、原时钟用例和[57 项历史定向验证](phase-1de-pending-validation.md) |

`dc9e941` 相对 `7c16244` 只改工作流、规则、指南和两个测试的临时路径。`081d82b` 另改许可证、Cargo 许可字段、文档与审计配置。旧结果仅归属原受测版本。pending 修改了实际启动路径，需单独验证。已接管的新实例退出且没有可信交接时仍须保留现场，不能复用旧回执。

## 本地回归

在 `81b19e5` 上保留 [Rust 入口](../apps/mnemosyne/tests/support/daily_park.rs)和[共用驱动](../apps/mnemosyne/tests/support/e3b.mjs)。正常链从 A 开始，pending 链由 Rust 先停 A、核账再从 B 读回。两种路径最后均验证撤权后健康检查可用、项目读取被拒。仅显式运行本机合成用例，不启动厂商程序。原可选官方探针单独留在 `7a9bd79`，不要整份覆盖共享驱动。

在 Windows 用户目录下新建短路径、仓外私有测试根。为 HOME、USERPROFILE、LOCALAPPDATA、APPDATA、TEMP、TMP 和 CODEX_HOME 分配独立子目录，移除 MNEMOSYNE_AUTH_TOKEN，保留原 CARGO_HOME 和 RUSTUP_HOME。使用 Node 24 和已缓存的锁定依赖。

```text
cargo test --offline --locked -p mnemosyne-cli --test cli_and_stdio_bridge -- --ignored --nocapture --test-threads=1 daily_park::e3b_content_loop daily_park::daily_reconcile_content
```

Windows 两项通过（65.58 秒）。最初在沙箱长路径下 Git 初始化失败，仓内目录触发 protected_acl，用户临时目录下 remember 返回 1，最后一项的具体原因未确认。换用短路径私有目录后通过，未放宽权限或断言。格式、CLI 集成测试 Clippy（拒绝警告）、Node 语法与差异检查通过。完整工作区、Linux/macOS 上的本地增量、真实库、同库双交付及 Desktop 审批均 NOT RUN。
