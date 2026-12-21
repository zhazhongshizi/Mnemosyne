# E.3b b-2 · 正常停机后的单次启动

仅限受信操作者独占的隔离合成环境。沿用 [b-1 的停机交接](phase-1de-e3b-b1-park.md)、[已保存的读方目标](phase-1de-e3a-daily.md)和原有 file 凭据。先退出旧客户端和桥，确认没有未完成工作和并发管理操作。程序无法从目录名判断数据是否为合成数据。

在上次正常执行 `daily park --confirm` 后，先用 `daily parked` 离线核对。确认仍是原来的普通 v13 库和安装后，执行一次

```text
mnemosyne daily resume --confirm
mnemosyne daily status
```

可在 `daily` 前加 `--json`。不传路径、后端、令牌或实例标识。启动的是整个专用服务，管理员权限保持不变。原读方凭据必须仍有效，程序不会续签、授权或重写配置。客户端加载与工具审批仍需独立确认。Windows 不绕开宿主 Job，宿主退出后不保证服务继续运行。

## 如何处理结果

| 退出码 | 含义和操作 |
| --- | --- |
| 0 | `verified` 表示已确认激活、新目标回读和收尾。用 `daily status` 核对当前状态。 |
| 2 | 输入不合法。核对命令并移除环境令牌。 |
| 3 | 目标、交付、锁或停机交接不符合要求。保留现场。发现 `pending` 时按下节对账，不重发启动。 |
| 1 | 服务启动失败或某一步结果未知。即使命令没有成功返回，实例也可能已经运行。保留现场，不要重发、回退普通启动或删除档案。 |

未决时，`daily parked` 不访问服务。`daily status` 只按可信未决记录中的候选实例定向观察，返回 `resume_pending_observed` 仅表示管理面可观察，无法据此确认激活。出现 `resume_pending_unknown` 或 `resume_record_invalid` 时停止操作并人工核查。不得通过进程名、PID 或新发现的实例猜测停机目标。不要公开档案、令牌或实例标识。

## 未决启动的收尾

仅在上述隔离环境，前次启动结果未知且原操作已结束时，执行一次 `mnemosyne [--json] daily reconcile --confirm`。正常启停无需这一步。无需提供额外参数。对账不会启动、激活、停止实例或重发上次操作。若只读观察无法确认候选是否在线，对账仍能在原锁内核实是否完整保留了原停机交接。已知档案损坏时保留现场。

| 退出码 | result / reason | 下一步 |
| --- | --- | --- |
| 0 | running / active_verified | 已观察候选激活并补齐档案。可重新连接，每次访问仍须鉴权。 |
| 0 | parked / original_handoff_preserved | 只核销未接管的尝试。需要启动时另行执行 `daily resume --confirm`。 |
| 0 | unchanged / no_pending | 只按 next 运行 `daily status` 或 `daily parked`。不推断上次操作成功。 |
| 2 | invalid / invalid_input | 核对命令，移除环境令牌。 |
| 3 | attention | 身份、锁、交付、读方或接管进度不符。保留现场，检查原因。 |
| 1 | failed / not_committed | 原锁内已确认本次档案无变化、没有临时物残留。原启动结果仍未确认。 |
| 1 | unknown | 按 next 只读核查或保留现场。包括证据不足、档案异常及可能部分提交的 outcome_unknown。 |

JSON v1 固定返回 version、action、result、reason、next。总预算 5 秒，阻塞系统调用和锁内清场不保证硬实时。不得自动重试、删除遗留物或复用旧停机凭据接管已推进后退出的实例。

在线依次采样管理资格和原普通凭据的健康响应，核对本轮同一端点文件对象与活发布。任何采样都不能担保采样间或之后的权限，也不能追溯首次绑定前的替换。离线仅在原停机证据完整时保留原目标和交接。见[合成验收记录](phase-1de-pending-validation.md)。

## 复核要点

- 父端入口起共 15 秒，预检最多 5 秒。子端在写 HELLO 前取单调时间，ARM 仅携带一次按毫秒向下取整的余量。子端以入口上限和 HELLO 加余量的较早者为准，达到截止即拒绝。阻塞系统调用没有硬实时保证。
- 预备门仅允许绑定该实例的管理状态与概览。激活是业务放行边界，确认丢失不会触发第二次派发。旧锁诊断、安全时钟、启动账本、管理令牌和端点可能已经发生变化。
- 档案按发布未决记录、条件替换目标、依次核销交接和未决记录的顺序提交。临时文件在同一目录中同步，目录项没有额外的断电持久性保证。跨文件没有统一事务。只适用于合作进程和受信本地目录，不覆盖恶意同账户替换、异常断电或 VFS 全程句柄绑定。[受管恢复决策 A](phase-1e-recovery-decision.md) 不变。
- 合成进程测试位于 [daily_park.rs](../apps/mnemosyne/tests/support/daily_park.rs)。截止与帧测试位于 [resume.rs](../apps/mnemosyne/src/daily/resume.rs)。另有 PAL 诊断、轮换、档案提交，Daemon 预备门及 Storage 原库与读方准入测试。运行前将应用数据目录和用户主目录重定向到仓外受信合成目录，排除会使用系统钥匙串的用例。
