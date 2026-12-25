# 自部署同步服务器

[项目首页](../README.md) · [文档索引](../docs/README.md) · [同步契约](../docs/ARCHITECTURE.md)

Rust／Axum 服务与桌面共用核心数据模型，采用单用户 Bearer token。以下 Cargo 和打包命令在仓库根目录执行。生产启动不加 `--local`；该参数用于具有本机文件能力的开发 API。

## 本机启动

设置至少 24 字符的随机令牌，不要提交到仓库：

```powershell
$env:HARNESS_SCOPE_TOKEN = python -c "import secrets; print(secrets.token_urlsafe(48))"
cargo run --release --locked -p harness-scope-service -- --db data/server.db --bind 127.0.0.1:8787
```

保留生成的令牌供客户端配置，公网访问通过 HTTPS 反向代理。在桌面「设置 → 多设备同步」填写服务器地址和相同令牌。受信任的内网部署若已提供 HTTP 地址，可在每台客户端填写该 `http://` 地址并勾选「允许 HTTP」。HTTP 会明文传输同步令牌和数据。

```powershell
cargo test -p harness-scope-service --locked
cargo build -p harness-scope-service --release --locked
```

## 墨水屏等只读设备

同步服务可选启用独立的 `GET /v1/display/snapshot`。在服务的环境文件中配置随机的 `HARNESS_SCOPE_DISPLAY_TOKEN`（至少 24 个字符，与同步 token 分开），重启服务并在 HTTPS 代理中放行这个精确路径。未配置时该路径返回 404。设备通过 `Authorization: Bearer <display-token>` 访问。同步接口继续使用 `HARNESS_SCOPE_TOKEN`。

默认响应含 `version`、Unix 秒 `asOf` 和 `subscriptions`。每个订阅有目录 ID、名称、供应商、采样毫秒时间 `observedAtMs`、余额 `balances` 与额度窗口 `windows`。`usedPercent` 为已用百分比，`resetsAt` 单位为秒；空采样保留目录和空列表。读取使用单独的只读 SQLite 连接。

附加 `?include=usageToday` 返回默认全部设备、UTC+8 当天的汇总和 24 个小时桶。未来小时为 null，已过的空小时为零。汇总含 API 等价成本的美元十进制字符串、计价覆盖数、请求数、模型用量记录数、真实消耗 Tokens 和 0–1 缓存命中率（未知时为 null）。可附加 `&deviceId=<设备ID>` 筛选用量；订阅余额在设备间共享。读取的是服务器已收到的最新有效修订，删除的请求排除。同一时间只执行一个显示查询，忙时返回 503，设备可在下一次唤醒时重试。

## Docker Compose

仓库中的 [compose.yaml](../compose.yaml) 使用同一个环境变量：

```powershell
# 当前终端已设置 HARNESS_SCOPE_TOKEN
# 后续重启也须使用同一个令牌
docker compose up --build -d
```

默认只向宿主机 `127.0.0.1:8787` 发布端口，数据库保存在命名卷 `scope-data`。HTTPS 代理需要能连接此端口。删除容器不等于备份数据；不要在需要保留数据库时删除命名卷。

## 接口与兼容

| 接口 | 用途 |
| --- | --- |
| `GET /health` | 无认证的版本、schema、协议和能力检查 |
| `POST /v1/push` | 上传请求事实和设备名称 |
| `GET /v1/changes?after=0&limit=500&protocolVersion=4` | 分页下载请求变化 |
| `POST /v1/subscriptions/push` | 上传共享订阅和真实采样 |
| `GET /v1/subscriptions/changes` | 分页下载共享订阅历史 |

健康检查以外的接口需要 Bearer token。纯同步服务使用 schema v12，桌面端使用 v11，请求协议仍为 v4。健康检查声明 `claude_request_timing_v2`、`subscription_history_v1`、`request_tariff_v1` 和 `model_usage_v2` 能力。支持相应记录能力的 v10 和 v11 设备可以继续同步。涉及新增记录能力时先更新服务端，再更新各客户端。[Image Studio 模型用量](../docs/GPT_IMG_STUDIO.md)在旧服务端上暂缓上传，其他来源继续同步。

Google 额度历史使用服务端能力 `google_subscription_history_v1`。升级前客户端保留 Google 待传采样，其他订阅照常同步。服务端在旧客户端的订阅目录与分页中排除 Google；新版客户端首次启用此能力时重新读取历史，按采样 ID 去重。

客户端仅向声明 `request_tariff_v1` 的服务器上传含条件价表快照的记录，否则保留这些待传项并继续同步普通记录。下载使用 `recordCapabilities=request_tariff_v1`；遇到含新快照的分页时，服务器拒绝未声明该能力的旧客户端，避免其反序列化时丢失规则信息。该能力独立于 schema 和请求协议版本。

请求上传支持 gzip，下载按 Accept-Encoding 协商 gzip；解压后上传上限为 5 MiB。代理也应限制传输体，并仅开放上述同步接口。正文、项目路径、API Key 和自定义查询脚本不在同步负载中。

## Debian 部署模板

[deploy/](deploy/) 提供构建、systemd、Nginx、证书和定时备份模板。部署时向 [install.sh](deploy/install.sh) 和 [enable-https.sh](deploy/enable-https.sh) 传入相同的域名。脚本会生成对应域名的 Nginx 站点配置，填入 `server_name`、证书路径和日志文件名。部署前检查 [build.sh](deploy/build.sh) 和 systemd 单元的安装根目录、工具链及资源限制是否适合目标机器。

部署机需准备 Python 3、Nginx、Certbot、curl、tar 及 Rust 构建所需系统依赖。模板的默认布局为：

| 路径 | 内容 |
| --- | --- |
| `/opt/harness-scope/src/` | 源码快照 |
| `/opt/harness-scope/build-tools/` | 脚本隔离安装的工具链与 Cargo 缓存 |
| `/opt/harness-scope/build-target/` | Linux 构建产物 |
| `/opt/harness-scope/releases/`、`current` | 发布目录与当前版本链接 |
| `/etc/harness-scope/server.env` | 同步令牌，root 所有、0600 |
| `/var/lib/harness-scope/server.db` | 服务端数据库 |
| `/var/backups/harness-scope/` | 一致性备份 |

先生成源码包；下例 SSH 别名 `scope-server` 需替换为自己的主机配置：

```powershell
python server/deploy/package_source.py output/deploy/harness-scope-source.tar.gz
ssh scope-server "install -d -m 0755 /opt/harness-scope/src"
scp output/deploy/harness-scope-source.tar.gz scope-server:/opt/harness-scope/source.tar.gz
ssh scope-server "tar -xzf /opt/harness-scope/source.tar.gz -C /opt/harness-scope/src"
```

升级时等旧构建结束再更新源码；在服务器执行：

```bash
bash /opt/harness-scope/src/server/deploy/build.sh
# 升级现有服务时先做一致性备份，并传入该服务已有的域名
bash /opt/harness-scope/src/server/deploy/install.sh scope.example.com
```

构建脚本当前固定 Rust 1.91.0、单构建任务，不修改全局 PATH。安装脚本要求 root，创建专用无登录用户、发布目录、服务和备份计时器；首次生成令牌，后续保留现有令牌与数据库。服务仅监听 loopback，以 SIGINT 优雅停机。

将 `scope.example.com` 换成自己的域名。配置 DNS 和 80／443 端口访问后，以 root 运行以下命令申请证书。如果传入第二个参数，脚本会先检查该域名的 IPv4 解析结果是否包含指定地址。下例中的 `192.0.2.10` 为文档示例值。

```bash
bash /opt/harness-scope/src/server/deploy/enable-https.sh scope.example.com 192.0.2.10
```

脚本使用 Certbot webroot，续期成功后检查并重载 Nginx。客户端填写自己的 HTTPS 地址，例如 `https://scope.example.com`。

## 同步验证

对已有数据的服务使用只读探测。令牌文件格式为 `HARNESS_SCOPE_TOKEN=...`，存放在被忽略的位置：

```powershell
cargo run --locked -p harness-scope-service --example sync_probe -- --url https://scope.example.com --token-file output/deploy/server.env --read-only
```

将示例域名改为自己的地址。该模式创建临时客户端并验证认证及下载，不上传合成记录。

不带 `--read-only` 的探测会写入合成设备和用量，只能对独立空测试服务器运行：

```powershell
cargo run --locked -p harness-scope-service --example sync_probe -- --url http://127.0.0.1:8787 --token-file output/deploy/test-server.env
```

测试服务器应使用独立数据库和令牌。工具验证重试、双向同步、幂等、修订、分页和重启；订阅历史的并发与冲突另由 [subscription_sync.rs](tests/subscription_sync.rs) 回归覆盖。

## 升级、备份与恢复

Linux 备份任务需要 Python 3.9+ 和 `zstd` 命令。计时器每日运行，随机延迟至多 30 分钟。默认保留最近 14 个时间戳的快照，异机备份需另行配置。[backup.py](deploy/backup.py) 使用 SQLite Backup API 读取已提交数据，包含 WAL 中的变更。快照以 Zstandard 级别 3 压缩，解压后核对 SHA-256、`quick_check`、外键和实例元数据。原子发布 `.sqlite.zst` 后才轮换旧备份。预留足够空间同时存放两份未压缩副本和一份压缩文件。

```bash
systemctl start harness-scope-backup.service
journalctl -u harness-scope-backup.service -n 10 --no-pager
# 可选，逐份转换旧定时备份，只有解压校验一致后才移除对应的未压缩文件
runuser -u harness-scope -- python3 /opt/harness-scope/current/backup.py --compress-existing
# 将 ARCHIVE 替换为压缩文件路径，NEW_DB 必须是私有目录内尚未使用的文件名
python3 /opt/harness-scope/current/backup.py --restore ARCHIVE NEW_DB
```

数据库升级先在一致性副本上验证。`--db COPY --compact` 执行迁移、VACUUM 和 WAL 截断后退出，不启动监听，只能在该数据库未被服务使用时执行。v6 升级用 [audit_v6.py](deploy/audit_v6.py) 比较升级前后副本；[audit_v4.py](deploy/audit_v4.py) 仅用于对应旧版迁移审计，不混用。

v6→v7 使用 [audit_v7.py](deploy/audit_v7.py) 核对纯同步服务器副本的所有原有表、载荷、费用、设备和游标完全不变：`python3 server/deploy/audit_v7.py BEFORE.db AFTER.db --report migration.json`。不要只修改 `PRAGMA user_version`；应运行新版程序完成事务迁移。不清库、不重计价，保留匹配的旧数据库与旧程序以便回滚。

v7→v8 使用 [audit_v8.py](deploy/audit_v8.py)：`python3 server/deploy/audit_v8.py BEFORE.db AFTER.db --report migration.json`。该审计要求纯同步服务器的离线一致性副本，逐表比较所有原始事实和同步元数据，并核对旧查询投影不变；仅允许新增初始为空的 `model_usage` 列、更新对应触发器及查询缓存版本加一。先复制备份作为 AFTER，再用对应的 v8 程序执行 `--db AFTER.db --compact`，通过审计后才升级正式库。升级后检查公网 `/health` 同时返回 `schemaVersion: 8` 和 `model_usage_v2`，再核对桌面端积压的模型用量已上传且 Token、费用及供应商快照一致。旧客户端读取含模型用量的分页时必须支持 `model_usage_v2`，否则会收到明确的升级提示。

v8→v9 使用同一 `--db AFTER.db --compact` 入口，在打开查询连接前完成一次 16 KiB 页整理。核对 `PRAGMA user_version` 为 9、`PRAGMA journal_mode` 为 `wal`、`PRAGMA integrity_check` 为 `ok`。以设备、记录 ID 和修订逐条比对 JSON 载荷、变更序号、待传项和订阅采样。包含桌面来源的副本还需还原路径字典并逐行解压扫描缓存对账。同步协议继续为 v4，服务器启动时保留已有来源配置。

v8 或 v9 升至 v10 时，先在一致性副本上运行相同的 `--compact` 入口。纯服务器保留所有 `server_records` 与变化序号。桌面副本另加 `--local`，按日压缩用量并回收空闲页。停止写入、保留旧程序和数据库后，用同一经过验收的程序迁移正式库。核对方法见 [v10 验收](../docs/STORAGE_V10.md#成品验收)。

v10 或 v11 纯同步库升级到 [v12](../crates/core/src/schema_v12.sql) 时，`server_changes` 保留原来的 `seq` 和自增高水位，用稳定的整数 `rid` 关联 `server_facts`。修订沿用同一 `rid`，仅更高修订获得新序号。查询视图 `server_records` 按需还原记录。块号与整数关联键仅用于本库，客户端继续按原有设备 ID、记录 ID、修订和游标同步。

按北京时间保留当天及之前 13 个自然日的用量原文。更早的用量和删除墓碑按日无损归档，订阅历史沿用原表。后台每次处理至多 256 条，每批间隔 1 秒，空闲或失败后等待 60 秒。按序号读取历史时最多缓存 32 个块，压缩与解压数据合计上限 16 MiB。离线 `--compact` 会先完成归档，再整理数据库。

从仓库根目录对独立副本执行以下验收。对账覆盖 SQLite 完整性、外键、解压后的原文、修订、变更序号、实例和订阅。混合版本脚本会启动回环服务，模拟两台设备上传、归档、重启和分页下载。

```bash
python3 scripts/audit_storage.py COPY.db before.json
harness-scope-service --db COPY.db --compact
python3 scripts/audit_storage.py COPY.db after.json --compare before.json
python3 server/deploy/verify_mixed_sync.py --v10 SERVICE_10 --v11 SERVICE_11 --v12 SERVICE_12
```

正式切换前暂停主服务与备份任务，生成最终备份并保留旧二进制，按副本上验证的流程升级。回滚需恢复匹配的旧数据库和程序。先停止写入，为当前库另做一致性备份并处理切换后已确认的变更。直接恢复旧库会丢失这些变更。不得用旧主文件覆盖在线数据库或混用其他快照的 WAL、SHM。

恢复历史快照时，为 `meta.server_instance_id` 写入 JSON 字符串编码的新 UUID，再启动服务。来源设备下一次连接会重建请求镜像并补传本机事实、墓碑及共享采样；订阅历史的已下载缓存保留。只有仍持有本机数据且重新上线的设备能补齐缺失记录。

服务端请求变更表只保存各记录最新序号位置，不保存每次修订的完整副本。墓碑和最新位置不能按日期直接删除；正常空间回收使用停机后的 `--compact`。

## 日常检查

```bash
systemctl status harness-scope.service
journalctl -u harness-scope.service -n 50 --no-pager
systemctl list-timers harness-scope-backup.timer
curl --fail http://127.0.0.1:8787/health
```

同时检查公网 HTTPS 健康接口和需要认证的下载接口，避免只验证本机端口。令牌不写入仓库、命令参数或报告；升级共享历史时确认代理已开放两条订阅路由。

支持 `subscription_metrics_v1` 的客户端可协商通用余额与窗口额度。已有供应商在传输中携带原始数据及其指标投影，服务端核对两者并沿用原有记录 ID。旧客户端继续接收原格式。新版供应商可以直接提交版本 1 的指标。
