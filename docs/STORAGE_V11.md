# v11 存储与维护

[文档索引](README.md) · [归档块格式](STORAGE_V10.md) · [同步契约](ARCHITECTURE.md)

## 桌面数据的保留方式

按数据库固定的归档时区，今天及之前 13 个自然日保留未压缩原文。例如今天是 12 月 25 日，12 月 12 日零点及以后的记录保留原文，12 月 11 日及以前的记录可归档。更换界面时区不会移动归档边界。

[归档任务](../crates/core/src/archive.rs)在每轮采集后按来源各处理一个有界批次。本机与镜像事实沿用 v10 的按日分块格式，账号和订阅采样逐条压缩。提交前验证压缩往返，保留记录身份、修订、原始字节和待传状态。已归档的历史可继续查询、重新计价并同步。列表和汇总读取投影，详情和上传按需读取原文。

## 查询字典与同步

[v11 迁移](../crates/core/src/schema_v11.sql)将已有投影中的会话 ID 和请求元数据分别写入 `usage_sessions` 和 `usage_metadata`。物理表 `usage_rows` 保存可空整数引用。会话筛选先查字典，按整数键匹配。只读视图 `usage_index` 还原原字段，保留完整字符串、空字符串与 NULL 的区别。

[安装投影](../crates/core/src/query_store.rs)时在同一事务中比较行数、身份及各列还原值，通过后才替换旧表并更新 schema。已归档的请求直接复制原投影。新写入与修订由触发器同步维护字典和投影。仅压缩原文时不递增用量版本。

同步协议保持 v4。字典 ID 和块号只在本库有意义。[同步服务 v12](../server/README.md#升级备份与恢复) 通过 `server_records` 视图还原完整原文，保留变化序号，独立归档用量。纯同步服务不运行桌面定期整理。v10 与 v11 客户端可分批升级。旧程序无法直接打开升级后的数据库。

## 定期整理

[桌面维护](../crates/core/src/compaction.rs)在当轮没有待归档数据时检查持久化的到期时间。到期后用 SQLite 空闲页和 `dbstat` 页内未用字节估算空间。两者之和达到 16 MiB 且占主库至少 12% 时，先尝试 WAL 检查点，再执行 `VACUUM`。该估计为上限，整理后的页也会留有余量。

- 未达阈值时 7 天后再检查。成功整理后 30 天再检查，离线桌面整理也会更新该时间。
- 检查点被读者阻塞或整理失败时保留数据，通常 24 小时后再试。整理成功后如有新读者，WAL 截断可以延迟。
- 整理期间写入可能等待。请给临时数据库和 WAL 留出磁盘空间。页大小变更仅由旧版升级或离线维护处理。

## 离线验收

关闭目标应用，用 SQLite Backup API 生成一致性备份并保留对应旧程序。在仓库根目录对桌面数据库的独立副本执行以下命令。将 `COPY.db` 替换为实际副本路径。纯同步服务器使用[服务端升级流程](../server/README.md#升级备份与恢复)。

```sh
python scripts/audit_storage.py COPY.db before.json
cargo run --locked --release -p harness-scope-service --bin harness-scope-service -- --db COPY.db --local --compact
python scripts/audit_storage.py COPY.db after.json --compare before.json
cargo run --locked --release -p harness-scope-core --example verify_v10_ranges -- COPY.db
python server/deploy/verify_mixed_sync.py --v10 PATH_TO_V10_SERVICE --v11 PATH_TO_V11_SERVICE
```

核对 v11、16 KiB 页、WAL、完整性和外键。对账覆盖原始用量与镜像、投影、冻结价格、计时、两类待传队列、游标和订阅采样。混合版本脚本使用本机回环服务，两个版本的客户端各上传 202 条修订，包含各一条墓碑。v11 客户端在首次上传前先归档。需要保留测试库时可传入 `--work-dir` 指定已有的临时目录。

回退前先停止应用并保存升级后新增数据的一致性副本。成组恢复升级前数据库与匹配程序，保留账号配置和凭据。还原旧快照不会自动保留升级后尚未同步的本机变更。
