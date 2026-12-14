# E.1 配置移除后 checked 重启 · Windows 定向验证

2026-12-14，基线 `459d08b5844b39618b0591ec785557e5c42d1433`，隔离工作树、file、合成数据。开发侧结论 **CONDITIONAL GO**，仅适用于[启动合同](phase-1de-e1b-checked-start.md)限定的环境。待独立审查和三平台 CI。

## 复现与修复

原版空目录生命周期通过。对 Codex、Antigravity 分别使用实际 workspace-config 写方安装器，撤证撤权撤凭并按清单移除，定向停机后原库重启均为 `blocked / preflight_failed`，无新 UUID。预检仅认识 daemon.lock、mnemosyne.db 和 agent-credentials。独立夹具中单独放置结构正确的角色绑定时被拒，单独保留空闲配置锁也被拒。绑定缺锁仍须拒绝。失败发生在派生前，和宿主结束回收进程是两个问题。

安装器永久角色约束与锁生命周期保持不变。修复只修改 PAL 的 restart 快照，使用安装器的私有打开、非阻塞锁和规范编码约束，新增 Windows 句柄链接数检查。身份、绑定内容摘要纳入三次比对。拒绝未知文件、活动清单、忙锁、非空锁、异常绑定、硬链接和快照间替换。初始化、运行目录、停机回执、实例认证、恢复见证与旧命令均未修改。

## 本机证据

使用 cargo test --offline --locked。修复后的 checked_restart_after_workspace_removal 覆盖两种实际配置交付，分别从空库启动、认证 A、受保护写方通过 stdio 写一条合成记忆、撤证撤权撤凭、卸载、定向停 A、同库重启并认证不同的 B、新 read 主体按精确修订核对正文和来源，再撤权撤凭并停 B。检查配置、清单、端点、锁、WAL 和 SHM。普通 stop 保留管理文件，随后由临时夹具整体清理。指定测试构建残留进程 0。checked_restart_metadata_is_fail_closed 覆盖上述负向分支及同对象内容变化。

| 范围 | PASS | 跳过 |
|---|---:|---|
| mnemosyne-cli --test cli_and_stdio_bridge | 52 | 1，需固定 v12 程序 |
| mnemosyne-cli --bin mnemosyne | 6 | 0 |
| mnemosyne-platform --lib | 3 | 0 |
| mnemosyne-platform --test platform_security | 7 | 2，原生钥匙串 |
| mnemosyne-daemon 定向 project_scope_uses_authenticated_subject_and_revocation_survives_restart | 1 | 0 |

cargo fmt --all -- --check、平台与 CLI 两包全目标 Clippy -D warnings、git diff --check 通过。覆盖 E.1a/b、旧启停、写证、配置、桥接与撤权的相关回归。A/B/B.1/C/D 既有客户端实测沿用原证据，未重跑官方 App 或真实交接，不将此次 stdio 结果外推为客户端实测。

## 剩余边界

checked 仍仅限显式 file 合成环境。Windows Credential Manager 的真实使用沿用已验证的独立前台方案，需另行授权。宿主退出后的常驻、同账户并发篡改防护和绑定来源认证均不在本次保证范围。未访问两份真实库，未改变恢复决策 A，未进入 E.2/E.3 或 Phase 2。
