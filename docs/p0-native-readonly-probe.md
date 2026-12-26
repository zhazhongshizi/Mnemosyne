# P0 / Windows 两个普通原生只读身份：合成探针

**工程验证 GO，真实日用 NO-GO。** 此结果证明同一 Windows 用户、同一私有合成库和同一 Git 根下，两个普通身份可独立读、换证和撤权。不是两个官方 App 同时安装受管插件的证据，也不改变 ADR-011/012。

## 实测与重跑

2026-12-26，TUF Windows，cargo/rustc 1.96.0、Python 3.13.14；代码基线 `29c3536`，其中产品 Rust 源与 `fd18bcf` 一致；本次不改产品代码、依赖、协议或 schema。使用本机 Windows Credential Manager 的精确合成槽，非 mock，非 file。命令从本工作树执行：

```powershell
cargo build --locked --offline --bin mnemosyne
python tests/p0_native_readonly.py --bin target/debug/mnemosyne.exe --confirm-native-synthetic
```

不开 Desktop；脚本不接受数据目录或 selector 参数。它新建私有随机临时根，显式传入隔离路径，禁用令牌环境变量，不枚举凭据。仅允许自己登记、签发的身份及同一实例。WinCred 只检查精确槽地址是否存在，不解引用或导出秘密；撤普通凭据前以项目协议读回精确主体凭据，绝不将普通身份降级为文件。正常退出核对后删除本次临时根；异常留现场，不重试签发。此脚本仅适用于合成夹具，不是用户库接入脚本。

| 同一完整探针，exit 0 | 结果 |
|---|---|
| 用一次合成写方/两笔限定许可播种，再撤许可、授予及凭据 | 2 条对象（经验 + 引用它的 checkpoint），其后无开放写许可证 |
| 两个不同普通主体、独立原生槽、同一项目 read | 各自 project_list 仅返回目标；project_context 核对主体；从其 checkpoint 引用盲读回一致的合成正文 |
| 项目与写入隔离 | 两端跨项目 project_context、目标 memory_write 都被服务端 FORBIDDEN；读者不能只靠 UI 工具过滤 |
| 配置与冲突 | 在隔离根先安装 Antigravity，用实际生成参数连接，按收据移除；再安装 Codex，重复 apply 为 unchanged。再次尝试安装 Antigravity 被拒，首端文件及排除项不变。后续 B 桥以捕获的真实生成参数在内存启动，**不代表双插件同时安装** |
| 停机与复用 | 正常 token revoke 停止自有前台 Daemon、进程退出、干净回执、端点与管理槽消失；同一库文件第二次启动，实例 ID 不同、普通凭据持续可用、Codex 配置与本地排除逐字节不变 |
| 单端轮换 | 撤 B 旧证/槽，A 仍能读；同一 B 主体补发新普通证，用**更新 selector** 的新 stdio 桥读取；撤 B grant 后该新证被 FORBIDDEN，A 仍正常。旧证失效的证据为数据库已撤及精确槽不存在；未用保留的旧秘密发迟到 HTTP 请求。不冒称受管热切换 |
| 完整收尾 | 2 个 boot，4 个本轮 Agent 槽（1 写 + 2 读 + 1 新读），所有普通证已撤、精确槽不存在，grant=0、开放 permit=0、未核销签发=0；两次停止后管理员精确槽不存在。Codex 已移除；用户样例/排除原文保留。真实 SQLite 完整性/外键检查通过 |
| 业务不变 | 两次停机均确认无 WAL/SHM/journal，按只读 immutable 读取同一合成文件；七表行数 `2/2/1/1/2/2/2`，按表逐行规范排序哈希相同。新签发与撤权是管理元数据，未混入业务表 |

首轮调试遇到两项**探针自身问题**：CLI status 的实例号位于 status 子对象，Python SQLite 上下文不自动关闭连接。已修正并完整重跑；前两份仅限本轮的临时夹具已核验端点消失、活证/授权为零、精确原生槽不存在后移除。没有清扫其他账户的数据、凭据或缓存。最终产物 SHA-256（本机 debug binary）：`1b5d945634634c9f93bba245e0282416b66c131d30f34a92de36abc03bb0d189`。

## 日用与后续设计

现实可复用的是同一根、同一库和同一普通身份；旧路径遇第二份 v1 收据必须停，不覆盖、拼接或伪造 v2。真实 P0 用户不需要现在运行上述命令，也不应手工拼第二端。未来正式流程的理想动作是：一次授权并安装两端 → 以后按需启动、分别打开项目和读 → 到期仅重载目标端 → 暂停或明确撤销退出。**这不是当前支持承诺。**

受管原生仍需在同一项设计里处理以下事实：
- `crates/daemon/src/readers.rs`、`reissue.rs`、Storage 的 reader 事务及 managed CLI/bridge 入口必须绑定同一后端；验收普通 `legacy` 证不能替代 `scoped_reader`，不改变 file 兼容。
- 现有 `daily/shared*.rs`、`workspace_config/shared.rs`、checked stop/start 的持久化证据依赖 auth.token / agent 文件对象号。WinCred 无文件对象身份；在私有根内持久记录实例、后端、目标与不可复用 selector，需维护信任边界及迁移兼容，不可虚构文件号。普通前台 `token revoke` 的成功不是 checked 已支持 keyring。
- 先撤数据库中的权利，再按归属、selector 与签发日志核验精确槽，受管客户端的所有自有写/清场串行。Windows 名字覆盖与按名删除不是 CAS；隔离外的替换、无法证明归属、provider 失败都应保留 cleanup_pending，撤权成功与槽删除成功单列，不回退文件。单独设计普通/受管最终退出（v2 不能移除最后一人），试验取消及崩溃后只读对账。
- 需继续验证 v2 双安装、单端选择器变化后交付、末端撤权+清场及自然跨日；计划的 Desktop 工作区信任、逐次审批与真实只读盲读由负责人另行批准。此轮未读取用户历史库，未做真实迁移、跨自然日/断电、实际 Desktop、Linux/macOS 原生验收。真实使用仍不放行。

独立复审核对异常收尾：每次启动独立记录 stop 是否已派发；回执超时按未知处理，不再派发 token revoke 或删除现场。两项无原生凭据的确定性测试覆盖超时后进程仍活、未派发前异常。测试：`python tests/p0_native_stop_test.py`。未为这一处异常分支重复整轮原生实测。
