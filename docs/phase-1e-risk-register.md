# Phase 1E · 风险登记

开发基线：`962bcb2382c7af498bb11ab8426be2aaf4978f0e`，PLAN v0.3。仅限隔离的新建合成库、合成备份及专用凭据。本登记不是最终验收，**真实数据、既有历史快照、线上恢复、真实自举仍为 NO-GO**。

| 风险／历史来源 | 实际影响与已有证据 | Phase 1E 处理及验收标准 | 平台范围／状态 |
| --- | --- | --- | --- |
| E1 · [1C.1 终审 High](phase-1c1-review.md)、[1C.3 终审 §2.7](phase-1c3-final-review.md) | 旧同版本合法快照可能带回撤销凭据、陈旧授权、Purge 内容、写代次、回执及时间状态。旧预检只能证明结构兼容。 | 禁止 daemon 目标库原始页覆盖。按 [ADR-008 提案](adr/008-offline-recovery.md)验证同安装独立见证、受限离线封存、撤旧授权与代次、非平凡正向恢复、边缘拒绝和不明结果只读对账。无独立可信状态不能宣称识别整体回退。 | 通用原始覆盖拒绝已做合成回归；受限候选与故障证据待补。真实数据、旧快照、线上恢复门禁 |
| E2.1 · [1B.1 终审 M1b](phase-1b-hardening-review.md)、[1C.1 工作区检查](phase-1c1-review.md) | 私有叶、NOFOLLOW 和别名回归不能证明祖先、权限检查、同对象打开/替换全部绑定；目录移动可能仍显示旧登记。 | 保护受信目录锚点，在 PAL 验证实际对象和完整祖先链；分别核对数据/运行/备份和恢复边界、Windows reparse、Unix symlink、工作区别名。支持范围外安全拒绝。 | Tier 1 各自验证；非默认挂载和 WSL 不借用本地文件系统结论。PARTIAL，拟支持真实路径的门禁 |
| E2.2 · [1C.1 凭据审查](phase-1c1-review.md)、[1C.3 终审 §3](phase-1c3-final-review.md) | 已有验证值、撤销与保护文件的合成覆盖；真实钥匙串、凭据生命周期和签发未知结果仍有专项缺口。 | Windows Credential Manager、macOS Keychain、Linux Secret Service、保护文件分别验证签发、读取、轮换、撤销和部分失效；普通 Agent 不回退 admin。 | 真实桌面钥匙串专项 NOT RUN；原生编译不能替代。受支持真实环境的门禁 |
| E3.1 · [1C.2 §7](phase-1c2-review.md)、[1C.3 §3](phase-1c3-final-review.md) | SQLite/请求事务故障和合成重启已有证据；切换、COMMIT 结果不明、恢复见证更新中断、真实断电仍不同。 | 验证正文、修订、索引、审计和回执一致性；恢复各边界只读核对，不猜回滚、不自动重放；区分进程退出、合成 I/O 和实际断电。 | 核心 PARTIAL；真实断电 NOT RUN，恢复与真实接入门禁 |
| E3.2 · [1C.3 §2.2](phase-1c3-final-review.md) | 项目条件在排序与分页前，但全局 BM25 统计可能影响项目内排序，查询耗时受数据库整体状态影响。 | 定义排名和时序保证；用隔离合成语料核实候选、排序、资源、分页和短词。逻辑隔离不等于统计或时序隔离。 | Tier 1 PARTIAL；合成开发可继续，真实支持范围待定 |
| E3.3 · [1C.3 §3](phase-1c3-final-review.md)、[1D 终审](phase-1d-final-review.md) | 来源与人工审核分离，核心不自动执行正文或跟随证据；模型行为不是强制安全边界。 | 核查返回的 provenance，用无害合成文本验证不触发外部动作；不承诺消除模型提示注入。 | 核心证据可沿用，新增 NOT RUN；受控真实试用前确定约束 |
| E3.4 · [1C.2 Low](phase-1c2-review.md)、[1C.3 §2.5–6](phase-1c3-final-review.md) | 单次/查询/队列有界不等于库内增长有界。已有大型合成清除、WAL BUSY 后续回归；不能证明外部备份或物理介质清除。 | 度量项目和主体的正文、修订、索引、审计、回执预算；明确拒绝或人工维护，不静默裁历史；持续区分逻辑清除和介质擦除。 | 三平台 PARTIAL，真实容量与介质治理门禁 |
| E4 · [1D 最终复核](phase-1d-final-review.md) | Windows 双官方 CLI/双 Desktop 合成主流程验收；真实客户端边缘证据保留。 | Linux/macOS 官方 CLI 与 Desktop、App Stop、同会话重连、真实派发后取消/丢回执、完整逐调用轨迹、未测包装分别登记；不复跑已有充分证据的模型。 | DEFERRED / NOT RUN / PARTIAL，不阻塞合成开发 |

本批云端证据：Linux x86_64 / Rust 1.96.0，`cargo test --offline --locked -p mnemosyne-storage` 共 **45 PASS**，含 x2 daemon 快照拒绝、迁移后重启检查及合成验证库正向恢复。此处没有三平台结果、旧快照实际恢复或真实数据结果。
