undefined
首批开发证据：隔离 Linux x86_64，rustc 1.96.0，`cargo test --offline --locked -p mnemosyne-storage --test hardening` **PASS（7/7）**。已运行三项备份相关断言：daemon 原始恢复拒绝，以及已有验证库的有效恢复、异常候选和 macOS 路径别名所涉及的通用条款（这不是 macOS 实测）。范围仅 Storage；三平台 CI 待此提交。
