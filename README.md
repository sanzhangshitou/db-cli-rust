# dbcli（Rust 版）

面向 AI Agent 的通用数据库查询 CLI。统一参数、稳定 JSON 输出，一次调用即可查询 MySQL、PostgreSQL、Redis 与 SQLite。与 Go 版功能一致，仅实现语言不同。

**核心约定：SQL 默认只读，Redis 命令默认全部允许。**

- 默认输出机器可读 JSON；人类表格用 `--format table` 显式开启
- SQL 默认只执行 DQL；其他语句在连接数据库前被拒绝，返回 `QUERY_DENIED` + `error.manual_sql`
- `--allow-ops` 按操作分类（dql/dml/ddl/dcl/tcl/utility/all）显式放行 SQL
- Redis 不参与分类：`GET`、`SET`、`DEL`、`FLUSHALL`、`EVAL`、`KEYS` 等均可执行
- 结构化错误：有限错误码 + 可操作 `suggestion` + 约定退出码
- `--help` / `--schema` 自描述，Agent 一次探测即可构造调用
- 防失控：行数上限（默认 1000，最大 10000）、超时（默认 30s，最大 300s）
- 单文件二进制（依赖 SQLite 时使用 `rusqlite` 的 bundled 特性）

## 支持的类型

| 类型 | 说明 | 默认端口 | 连接参数 |
| :--- | :--- | :--- | :--- |
| `mysql` | MySQL | 3306 | `--host` `--port` `--user` `--pwd` `--database` |
| `pgsql` | PostgreSQL（别名 `postgres` / `postgresql`） | 5432 | 同上 |
| `redis` | Redis | 6379 | `--host` `--port` `--user`（默认 `default`）`--pwd` `--db` |
| `sqlite` | SQLite 文件 | — | `--database <file>`（必填），host/port/user/pwd 忽略 |

## 构建与测试

需要 Rust 1.85+。SQLite 使用 `rusqlite` 的 bundled 特性，构建时需要本机 C 编译器。

```bash
cargo build --release      # 产物 target/release/dbcli(.exe)
cargo test                 # 单元测试 / CLI 端到端测试
```

或使用 Makefile：

```bash
make build    # release 构建
make test     # 运行测试
make lint     # fmt --check + clippy -D warnings
make check    # lint + test
```

## 发布

推送标签即自动构建并发布到 GitHub Release（`.github/workflows/release.yml`）：

```bash
git tag v1.1.1
git push origin v1.1.1
```

| 平台 | 附件 | 解压后 |
| :--- | :--- | :--- |
| Linux amd64 | `dbcli-linux-amd64-<tag>.tar.gz` | `dbcli` |
| Linux arm64 | `dbcli-linux-arm64-<tag>.tar.gz` | `dbcli` |
| Windows amd64 | `dbcli-windows-amd64-<tag>.zip` | `dbcli.exe` |

附件同时包含 `README.md`、`LICENSE` 与 `checksums.txt`（SHA-256 校验和）。

## 快速开始

### 只读查询（默认）

```bash
# MySQL
dbcli --type mysql --host 127.0.0.1 --port 3306 --user root \
      --pwd "$DBCLI_PWD" --database app --query "select now()"

# PostgreSQL
dbcli --type pgsql --host 127.0.0.1 --port 5432 --user postgres \
      --pwd "$DBCLI_PWD" --database app --query "select now()"

# Redis（所有命令可用）
dbcli --type redis --host 127.0.0.1 --port 6379 --pwd "$DBCLI_PWD" \
      --db 0 --query "HGETALL user:1"

# SQLite
dbcli --type sqlite --database ./app.db --query "select * from users limit 10"

# 表格输出
dbcli -t sqlite -d ./app.db -q "select * from users" --format table
```

### 需要执行写操作时（SQL）

```bash
# 仅放开 DML
dbcli -t mysql -H 127.0.0.1 -u root -d app --pwd "$DBCLI_PWD" \
      --allow-ops dml -q "update users set name = 'x' where id = 1"

# 放开 DDL + DCL
dbcli -t pgsql -H 127.0.0.1 -u postgres -d app --pwd "$DBCLI_PWD" \
      --allow-ops ddl,dcl -q "grant select on t to u"

# 放开全部 SQL 类别
dbcli -t pgsql -H 127.0.0.1 -u postgres -d app --pwd "$DBCLI_PWD" \
      --allow-ops all -q "vacuum analyze users"
```

## 参数

| 参数 | 别名 | 必填 | 默认 | 说明 |
| :--- | :--- | :--- | :--- | :--- |
| `--type` | `-t` | 是 | — | `mysql` / `pgsql` / `redis` / `sqlite` |
| `--host` | `-H` | 除 sqlite 外必填 | — | 主机名或 IP |
| `--port` | `-P` | 否 | 按 type 回填 | 3306 / 5432 / 6379；sqlite 忽略 |
| `--user` | `-u` | 否 | redis 为 `default` | 用户名；sqlite 忽略 |
| `--pwd` | — | 否 | — | 密码，不推荐直接写在命令行 |
| `--pwd-file` | — | 否 | — | 从文件读取密码 |
| `--database` | `-d` | sqlite 必填 | — | MySQL/PostgreSQL 库名；SQLite 文件路径 |
| `--db` | — | 否 | `0` | Redis 逻辑库编号 |
| `--query` | `-q` | 是 | — | SQL（默认只读）或 Redis 命令（全部允许） |
| `--sql` | — | 否 | — | `--query` 的别名，不可与 `--query` 同用 |
| `--format` | — | 否 | `json` | `json` / `table` |
| `--max-rows` | — | 否 | `1000` | 结果行数上限（1–10000），超出置 `truncated: true` |
| `--timeout` | — | 否 | `30` | 超时秒数（1–300） |
| `--read-only` | — | 否 | `true` | 保留仅为兼容旧调用；SQL 是否可写由 `--allow-ops` 控制 |
| `--allow-ops` | — | 否 | 空（只读） | 逗号分隔的 SQL 类别：`dql`、`dml`、`ddl`、`dcl`、`tcl`、`utility`、`all`；不传则只能执行 DQL。Redis 忽略该参数 |
| `--help` | `-h` | 否 | — | 输出帮助；stdout 非 TTY 时自动输出 JSON |
| `--schema` | — | 否 | — | 输出严格机器可读契约 |

### 密码传递优先级

`--pwd` > `DBCLI_PWD` 环境变量 > `--pwd-file` > `--pwd -`（从 stdin 读取）。

推荐：

```bash
export DBCLI_PWD='secret'
dbcli -t mysql -H 127.0.0.1 -u root -d app -q "select 1"

# 或
echo 'secret' | dbcli -t mysql -H 127.0.0.1 -u root -d app -q "select 1" --pwd -
```

### 自描述

Agent 首次调用建议先执行：

```bash
dbcli --help    # 非 TTY 时输出 JSON：参数、示例、输出样例、错误码
dbcli --schema  # 始终输出 JSON：严格类型契约
```

`--help` 在终端（TTY）下输出文本，在管道/子进程（非 TTY）下输出 JSON；可用 `--help --format json` 或 `--help --format text` 强制覆盖。

## SQL 操作分类与 --allow-ops

不传 `--allow-ops` 时 SQL 严格只读，仅执行 DQL。传入一个或多个类别（逗号分隔）后，对应类别才会放行。

| 类别 | 包含语句 |
| :--- | :--- |
| `dql` | `SELECT`、`VALUES`、`TABLE`、`SHOW`、`DESCRIBE`/`DESC`、`EXPLAIN`、`WITH`（默认已允许） |
| `dml` | `INSERT`、`UPDATE`、`DELETE`、`MERGE`、`REPLACE`、`COPY` |
| `ddl` | `CREATE`、`ALTER`、`DROP`、`TRUNCATE`、`RENAME`、`COMMENT`、`ATTACH`、`DETACH`、`REFRESH`、`SECURITY` |
| `dcl` | `GRANT`、`REVOKE` |
| `tcl` | `BEGIN`、`START`、`COMMIT`、`ROLLBACK`、`SAVEPOINT`、`RELEASE`、`LOCK`、`UNLOCK`、`DECLARE`、`SET TRANSACTION` |
| `utility` | `SET`、`USE`、`CALL`、`EXECUTE`、`DO`、`VACUUM`、`ANALYZE`、`REINDEX`、`PRAGMA`、`PREPARE`、`LISTEN`、`NOTIFY`、`LOAD`、`CLUSTER`、`CHECKPOINT`、`KILL`、`FLUSH` 等管理类 |
| `all` | 以上全部，并允许未识别的厂商语句 |

始终生效的限制：

- 未放行的 SQL 不会连接数据库，直接返回 `QUERY_DENIED` 与 `error.manual_sql`
- 多语句（含 `;`）始终拒绝；放行写类别后仅允许语句末尾一个 `;`
- `WITH` / `EXPLAIN` 会扫描语句体，按内部实际操作校验类别
- `SELECT ... INTO OUTFILE/DUMPFILE` 始终拒绝
- 加锁读（`FOR UPDATE` / `FOR SHARE` / `LOCK IN SHARE MODE`）需要 `dml`
- 关键字规则为“尽力而为”，高风险场景仍建议使用只读账号

### 会话级第二道防线

SQL 默认只读时，驱动还会在会话层限制写入：

| 类型 | 措施 |
| :--- | :--- |
| MySQL | `SET SESSION TRANSACTION READ ONLY`；`sql_select_limit`（max-rows+1）、`MAX_EXECUTION_TIME` 始终启用 |
| PostgreSQL | `SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY`；`statement_timeout` 始终启用 |
| SQLite | `PRAGMA query_only = ON`；`PRAGMA busy_timeout` 始终启用；只读模式不会创建新文件 |

放行任意非 `dql` 类别后，会关闭会话级只读。

## Redis 行为

Redis 不参与 SQL 分类，也没有命令白名单：

- 所有非空命令默认执行，包括 `SET`、`DEL`、`HSET`、`FLUSHALL`、`EVAL`、`CONFIG`、`KEYS`
- `--allow-ops` 对 Redis 无效
- `KEYS` 在大 keyspace 上可能占用大量 CPU，仍建议优先使用 `SCAN`
- 数组型结果按 `--max-rows` 截断并置 `truncated: true`

## 输出契约

### SQL（mysql / pgsql / sqlite）

```json
{
  "ok": true,
  "type": "sqlite",
  "columns": ["id", "name"],
  "rows": [[1, "alice"]],
  "row_count": 1,
  "truncated": false,
  "elapsed_ms": 3
}
```

### Redis

Redis 返回值形态异构，不套 `columns`/`rows`，原样放入 `result`（`HGETALL` 会转为对象）：

```json
{
  "ok": true,
  "type": "redis",
  "result": {"field1": "v1", "field2": "v2"},
  "truncated": false,
  "elapsed_ms": 1
}
```

### 错误

连接类错误：

```json
{
  "ok": false,
  "error": {
    "code": "CONN_REFUSED",
    "message": "dial tcp 127.0.0.1:3306: connect: connection refused",
    "suggestion": "检查 --host/--port 是否正确，数据库是否已启动"
  }
}
```

SQL 操作未被放行时，`error.manual_sql` 携带原语句，供 Agent 提示用户手动执行：

```json
{
  "ok": false,
  "error": {
    "code": "QUERY_DENIED",
    "message": "statement UPDATE (dml) is not allowed (default is read-only; pass --allow-ops dml to allow it)",
    "suggestion": "默认只读，已阻止未放行的操作；确需执行请显式传 --allow-ops <类别>（dql,dml,ddl,dcl,tcl,utility 或 all），或将 error.manual_sql 交给用户手动执行",
    "manual_sql": "UPDATE users SET name = 'x' WHERE id = 1"
  }
}
```

### 错误码

| code | 含义 |
| :--- | :--- |
| `INVALID_ARGS` | 参数缺失或非法 |
| `CONN_REFUSED` | 连接被拒 |
| `CONN_TIMEOUT` | 连接超时 |
| `AUTH_FAILED` | 认证失败 |
| `QUERY_SYNTAX` | 查询语法错误 |
| `QUERY_DENIED` | SQL 操作未放行 / 权限不足 |
| `QUERY_TIMEOUT` | 查询超时 |
| `ROW_LIMIT` | 结果被截断（`ok` 仍为 `true`，`truncated: true`） |
| `INTERNAL` | 未分类错误 |

### 退出码

| 退出码 | 含义 |
| :--- | :--- |
| `0` | 成功（含截断、`--help`、`--schema`） |
| `1` | 业务错误（连接、查询、权限等） |
| `2` | 参数错误（`INVALID_ARGS`） |

## 测试

```bash
cargo test
```

覆盖：参数规范化（含 `--allow-ops` 六类）、SQLite 驱动 CRUD/NULL/截断、SQL 默认只读与 `manual_sql`、六类操作放行、Redis 全命令放行与结果截断、错误码映射、CLI 端到端（含 `--help`/`--schema`）。

## 交叉编译

Rust 交叉编译需要为目标平台安装对应 target 与链接器：

```bash
rustup target add x86_64-unknown-linux-gnu
cargo build --release --target x86_64-unknown-linux-gnu
```

SQLite 使用 bundled 特性编译 C 源码，交叉编译时还需要目标平台的 C 编译器。

## 目录结构

```text
src/
├── main.rs
├── cmd/
│   ├── root.rs            # 参数解析、校验、按 type 分发
│   └── help.rs            # --help / --schema 输出（TTY 分流）
├── config.rs              # 参数 → 规范化 Config
├── driver/
│   ├── mod.rs             # Driver trait + 结果结构 + 错误分类
│   ├── mysql.rs
│   ├── postgres.rs
│   ├── redis.rs
│   └── sqlite.rs
├── output/
│   ├── mod.rs             # JSON 输出
│   └── table.rs           # 表格输出
├── guard.rs               # SQL 操作分类校验；Redis 仅校验非空
└── error.rs               # 统一错误模型
```

## 注意事项

- SQL 默认只读：未放行的写语句只会以 `error.manual_sql` 返回；确需执行时显式传 `--allow-ops dql|dml|ddl|dcl|tcl|utility|all`
- Redis 不参与分类：所有命令默认允许，包含 `FLUSHALL`、`EVAL` 等高风险命令，请自行控制权限
- 不提供交互式 shell、连接池复用与结果流式输出；每次调用为短生命周期进程
- `--pwd` 会进入 shell history / 进程列表，生产环境请使用环境变量、密码文件或 stdin

## 许可证

[MIT](LICENSE) © dbcli contributors
