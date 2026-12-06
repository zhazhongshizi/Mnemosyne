# ADR-003 · SQLite 驱动、恢复和检索

**状态** proposed，Phase 1 选型门槛。单服务单写者适合使用 SQLite 事务；异步 RPC 不应被同步 SQLite 长事务阻塞。

**候选与决定** 候选 rusqlite（专用数据库线程及有界通道）和 sqlx（异步调用及控制连接池）。建议先验证 rusqlite 的 bundled SQLite、FTS5 和在线备份，避免三个系统各自的 SQLite 编译选项改变功能。只有测得线程/取消成本不适合时再比较 sqlx。不在 Phase 0 引入任一驱动。

**后果与验证** 进入存储实现前，三平台须运行迁移、崩溃重启、带 WAL 的备份恢复和外键测试。索引测试至少含连续中文、带下划线标识符和路径片段，分别检查 FTS 与精确查询。恢复应核对历史修订和查询结果；仅复制活跃主库无法涵盖 WAL 中已提交的数据。[SQLite WAL](https://sqlite.org/wal.html) · [备份](https://sqlite.org/backup.html) · [FTS5](https://sqlite.org/fts5.html)
