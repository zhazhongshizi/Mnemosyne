# Phase 1D/1E E.1b · 显式后台启动

基线 `0be23a5`。本设计复核 [ADR-002](adr/002-transport.md)、[ADR-006](adr/006-security.md)、[恢复门禁](adr/008-offline-recovery.md) 和 [E.1a](development.md)。原 `start` 先准备目录、探测，再派生且丢弃 Child，因而不能把轮询到的端点归给自己的子进程。保留原命令兼容性，新模式独立选择启动意图。

## 入口和前提

仅用于操作者独占、已确认的本机合成目录。D 和 R 是两个已有、私有、彼此独立的绝对目录，R 是运行基址。显式使用 file，拒绝管理环境覆盖。以下示例省略共同前缀 `mnemosyne --data-dir D --runtime-dir R --credential-backend file --json`。

| 命令 | 许可范围 |
|---|---|
| `start --checked --init-empty` | 只在 D、R 均为空时首次初始化。缺目录、残留或冲突不接管。 |
| `start --checked --expect-instance A` | 用本轮可信 UUID A 按 E.1a 验证，成功为 already_running。绝不改为新启动。 |
| `start --checked --restart-after A` | 只复用已批准的合成库。要求锁空闲、上次锁诊断未矛盾、A 的干净停机回执、原库及文件凭据仍在、无残留端点或恢复见证。新 UUID 必须来自新子进程。 |
| `start --checked` | 缺启动意图，只做本地观察，不读管理凭据。 |

启动前由操作者确认历史 D/R 配对和复用许可。CLI 不打开数据库，不能保证既有库免迁移。子进程复核目录身份及意图，现有 OS 数据锁裁决竞争，锁内再次检查条件，保留受管映像与见证门禁，不走崩溃恢复接管。锁诊断只能否决矛盾，不能证明服务归属。禁止并发启停。

### 配置移除后的合成库复用

仅在 `--restart-after` 中识别 B/B.1 安装器留下的下列对象。不得为重启删除锁或角色绑定。

- `workspace-config.lock` 必须是已有、空、私有、单链接的普通锁文件，能以非阻塞方式独占锁定。允许只有锁的状态。预检不创建锁。
- 存在绑定时必须同时有上述锁。文件名严格为 `workspace-role-<64 位小写十六进制摘要>.json`。检查私有普通文件、单链接、至多 256 B，以及安装器生成的紧凑 JSON 三元组（非零项目 UUID、codex 或 antigravity、read 或 write）。拒绝重解析、异常权限、非规范编码、活动交付清单和其他未知条目。
- 将锁对象身份、按名排序的绑定文件名、对象身份和内容摘要加入父子快照，子进程在取得数据锁前后均复核。角色绑定只用于核对磁盘结构，不授予权限。预检不从数据库认证摘要对应的主体，也不能阻止有同账户权限的进程在快照外改写文件。仍要求独占操作，先撤权撤凭、按清单移除配置和干净停机。

## 子进程与结果

受控启动在持有 OS 排他锁、复核原记录后，必须完成新实例身份的序列化、截断、定位、完整写入和同步。任一步失败即释放锁并退出，不打开数据库、不初始化凭据、不发布端点，也不回填旧身份。失败可能留下空记录、不完整记录或未经确认同步的新记录。不能仅凭旧停机回执继续。原有启动入口仍将锁内身份视作尽力写入的诊断信息。已收到公告后发现子进程早退时，失败报告保留公告 UUID，不能据此判断就绪。

保留 argv、进程组、Windows 标准句柄保护和 Job Object 约束。仅 checked 把子 stdout 接到独立匿名管道，stdin、stderr 为空。发布后一次写入固定长度 UUID 公告，读取端收满即关闭，不等 Daemon 退出。父端提前关闭不能触发子进程 panic 或跳过清理。此私有父子约定不进入控制协议、端点或持久文件。

从预检前计单调总预算，默认 5 秒，限 200–30000 ms。退避 40/80/160/320 ms 封顶。同步文件及 OS 创建操作不承诺硬实时。一次调用至多派生一次。只检查该 Child，退出码 4 只表示锁竞争。仅收到其 UUID、E.1a 认证健康且未观察到早退才报 ready。只有 ready、already_running 成功，参数错退出 2，其他非零。每次成功都只证明当次就绪，persistence 保持 unknown。

派生后超时、取消或公告不完整均保留 outcome_unknown。只按原 D/R 用 `status --summary` 对账，有可信公告才加 `--expect-instance A`。不重试启动、不杀进程、不删文件。确认后用 `stop --expect-instance A` 停机。HOST-WIN-JOB-OBJECT-01 下宿主退出可能终止 Job 内的进程，必要时改用独立用户终端或前台 daemon。原生三平台均需区别命令内就绪与宿主退出后存活。

## 平台复核与合成证据

Unix 用标准库 argv、匿名管道和单独进程组。Windows 嵌套宿主可留下多份可继承的外层输出句柄。原有仅保护三个标准句柄的方式在本机探针中导致中间宿主退出后外层仍等 EOF。仅 checked 使用已有 windows-sys 的 [CreateProcessW 句柄清单](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute)，只传新建的公告写端与空设备。显式映像、UTF-16 参数逐项编码、无 shell，保持 CREATE_NO_WINDOW 和 CREATE_NEW_PROCESS_GROUP。无需改变或恢复父标准句柄标志。清单准备失败不创建进程，不向旧路径降级。

Windows x64 受控探针在独立 [KILL_ON_JOB_CLOSE Job](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects) 内启动中间宿主和 checked 子进程。修复后外层收到 EOF。中间宿主退出后，原 UUID 认证摘要为 running。以已核实实例的进程句柄验证 Job 归属，不按成员总数推测。关闭最后的 Job 句柄后观察到该进程退出，摘要为 stale_candidate、expected_shutdown 为 unverified。未认定干净停机或跨宿主常驻。这项本机探针不代表所有宿主策略或 Linux、macOS 真机结果。

不引入服务、后台监督、自动授权、续证、写入预算变更或隐式拉起。保持控制 1.4、端点 v2、SQLite v13，无新增依赖。
