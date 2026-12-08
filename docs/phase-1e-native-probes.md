# Phase 1E · 原生凭据和 Windows↔Arch WSL2 专项

仅用于经负责人授权的**新建合成**测试。不读厂商会话、生产数据库、历史快照、用户账户的既有凭据；不调用模型，不更改防火墙、`.wslconfig` 或发行版设置。真实数据、恢复和自举仍 NO-GO。

## 运行约束

- 在 TUF 等已授权 Windows 宿主，用固定待测 commit 的独立 detached worktree 和该 worktree 自己的构建输出。先记录实际 `git rev-parse HEAD` 与 `rustc -Vv` 的 host；不修改日常工作区、不 force、不 push。仅检查测试生成的目录与条目。
- 在**本次新开的测试 PowerShell 进程**确认没有配置 `MNEMOSYNE_AUTH_TOKEN`；如存在，在该进程内去除该变量，不读取或打印值，不改系统和用户环境。不要使用 `cmdkey /list`、全量钥匙串导出或读现有条目。
- 没有已锁定依赖缓存时按仓库批准的构建方式处理，不能静默安装额外服务。Windows Credential Manager 必须由本机测试真实访问，不能以 Linux compile 或 `AutoSafe` 结果冒充。

## Windows Credential Manager

```powershell
Remove-Item Env:MNEMOSYNE_AUTH_TOKEN -ErrorAction SilentlyContinue
cargo test --offline --locked -p mnemosyne-platform --test platform_security required_native_keyring_uses_isolated_agent_slots_without_fallback -- --exact --ignored
```

测试要求 `OsKeyringOnly` 返回 OS 后端。管理员使用全新的合成 service/account；两个 Agent 使用正常独立 service + 随机合成实例摘要及随机 selector。子进程只收到临时目录及非秘密 selector；确认实际读、重开、换新 selector、管理员 rotation、分别撤销与正常清理。断言不回退到管理员或保护文件。正常通过必须看到 `1 passed`，且该测试末尾已核对所有测试凭据不可读。若 OS 后端被锁、没有交互会话或要求未批准的凭据输入，状态标 NOT RUN/FAIL（说明原因），不要试图绕开或降级保护。若外部强行中止，不要删除或枚举广泛系统凭据，报告合成测试命名空间可能残留并单独处理。

旧 `credential_rotation_revocation_and_optional_os_keyring_roundtrip` 先使用保护文件，再以 AutoSafe 运行；不记录选中后端时**不能证明** Windows Credential Manager、macOS Keychain 或 Linux Secret Service 的实际成功。此专用用例在云端只编译，未打开真实 provider。

## Windows 与显式 Arch WSL2

```powershell
wsl --list --verbose
$env:MNEMOSYNE_WSL_TEST_DISTRO = '<上一步精确显示的 Arch WSL2 名称>'
cargo test --offline --locked -p mnemosyne-cli --test wsl2_interop win_wsl2_interop::wsl2_guest_invokes_windows_native_stdio_bridge_and_shares_daemon_instance -- --exact --nocapture
Remove-Item Env:MNEMOSYNE_WSL_TEST_DISTRO
```

先确认列表中的目标确为 Arch、Version 2；显式模式仅测试该名称，不退到默认发行版。目标需已有 WSLInterop、wslpath 和 python3；不要自行安装、修改 WSL 配置或关闭其他发行版。PASS 需要指定发行版的结构化 `WSL2 INTEROP REPORT`（无凭据）、相同 synthetic daemon instance、原生路径映射、干净 stdio EOF 进程退出及临时 daemon 停止。既有测试使用隔离 fixture 的明确 admin 诊断及保护文件，不证明普通 Agent 后端、厂商模型、真实数据或 mirrored 模式支持；对宿主 NAT 检查与现有设置冲突时如实说明，不改变系统设置。

仅回传 OS/架构、固定 SHA、实际执行命令、所用后端名、所选发行版及 Version 2、PASS/FAIL/NOT RUN、测试计数与清理状态。不要回传凭据、临时文件全文或其他发行版清单。

本测试的新收尾先安装对唯一合成路径的停机保护，再执行 Windows daemon 启动；正常结束需确认 `stop` 回复原实例 ID 与 `stopped`（`WSL2 FIXTURE CLEANUP STOP VERIFIED`）。应急停止不能确认时保留该唯一合成目录，报告该状态；不删除活跃试验目录或影响其他实例。较早运行没有此标志时只能以独立停机证据报告清理，不能按新夹具误记。
