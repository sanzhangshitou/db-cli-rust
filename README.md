# dbcli（Rust 版）

面向 AI Agent 的通用数据库查询 CLI，与 Go 版本功能一致，仅实现语言不同。

- 类型：MySQL / PostgreSQL / Redis / SQLite
- 强制只读：任何写语句都不会执行，返回 `QUERY_DENIED` + `error.manual_sql`
- 默认输出机器可读 JSON，`--format table` 输出表格
- `--help` / `--schema` 自描述（stdout 非 TTY 时 `--help` 输出 JSON）
- 受控资源：行数上限、超时、会话级只读；驱动 panic 转为 `INTERNAL`，连接由 RAII 释放

## 构建与测试

需要 Rust 1.85+（SQLite 使用 `rusqlite` 的 bundled 特性，需要本机 C 编译器）。

```bash
cargo build --release      # 产物 target/release/dbcli(.exe)
cargo test                 # 单元测试 / CLI 端到端测试
```

或使用 Makefile：

```bash
make build    # release 构建
make test     # 运行测试
make lint     # fmt --check + clippy -D warnings
```

## 快速开始

```bash
# MySQL
dbcli --type mysql --host 127.0.0.1 --port 3306 --user root \
      --pwd "$DBCLI_PWD" --database app --query "select now()"

# PostgreSQL
dbcli --type pgsql --host 127.0.0.1 --port 5432 --user postgres \
      --database app --query "select now()"

# Redis
dbcli --type redis --host 127.0.0.1 --port 6379 --db 0 --query "HGETALL user:1"

# SQLite
dbcli --type sqlite --database ./app.db --query "select * from users limit 10"

# 表格输出
dbcli -t sqlite -d ./app.db -q "select * from users" --format table
```

## 参数

| 参数 | 别名 | 说明 |
| :--- | :--- | :--- |
| `--type` | `-t` | `mysql` / `pgsql`（别名 `postgres`）/ `redis` / `sqlite` |
| `--host` | `-H` | 非 sqlite 必填 |
| `--port` | `-P` | 默认 3306 / 5432 / 6379；sqlite 忽略 |
| `--user` | `-u` | Redis 默认 `default` |
| `--pwd` / `--pwd-file` | — | 密码优先级：`--pwd` > `DBCLI_PWD` > `--pwd-file` > `--pwd -` |
| `--database` | `-d` | MySQL/PostgreSQL 库名；SQLite 文件路径（必填） |
| `--db` | — | Redis 逻辑库编号，默认 0 |
| `--query` / `--sql` | `-q` | 只读 SQL 或 Redis 读命令，二者不可同时出现 |
| `--format` | — | `json`（默认）/ `table` |
| `--max-rows` | — | 默认 1000，范围 1–10000 |
| `--timeout` | — | 默认 30s，范围 1–300s |
| `--read-only` | — | 始终启用，仅为兼容旧调用保留 |
| `--help` / `--schema` | `-h` | 自描述输出，退出码 0 |

## 只读与安全

SQL 白名单：`SELECT`、`SHOW`、`DESCRIBE`、`EXPLAIN`、`WITH`。

- `WITH` / `EXPLAIN` 会扫描语句体，拦截 `INSERT/UPDATE/DELETE/...`
- 拒绝 `FOR UPDATE` / `FOR SHARE` / `LOCK IN SHARE MODE`、`INTO OUTFILE`、含 `;` 的多语句
- Redis 仅允许读命令，`KEYS` 已移除（请用 `SCAN`）
- 会话级加固：
  - MySQL：`SET SESSION TRANSACTION READ ONLY`、`sql_select_limit`、`MAX_EXECUTION_TIME`
  - PostgreSQL：`SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY`、`statement_timeout`
  - SQLite：只读打开 + `PRAGMA query_only`、`busy_timeout`
  - Redis：读命令白名单 + 数组结果按 `--max-rows` 截断

写操作返回示例：

```json
{"ok":false,"error":{"code":"QUERY_DENIED","message":"...","suggestion":"dbcli 为只读工具，已阻止修改数据；请将 error.manual_sql 交给用户手动执行","manual_sql":"UPDATE users SET name = 'x'"}}
```

## 输出

SQL：

```json
{"ok":true,"type":"sqlite","columns":["id","name"],"rows":[[1,"alice"]],"row_count":1,"truncated":false,"elapsed_ms":2}
```

Redis：

```json
{"ok":true,"type":"redis","result":{"field1":"v1"},"truncated":false,"elapsed_ms":1}
```

错误码：`INVALID_ARGS`、`CONN_REFUSED`、`CONN_TIMEOUT`、`AUTH_FAILED`、`QUERY_SYNTAX`、`QUERY_DENIED`、`QUERY_TIMEOUT`、`ROW_LIMIT`、`INTERNAL`。  
退出码：`0` 成功、`1` 业务错误、`2` 参数错误。

## 目录结构

```text
src/
├── main.rs
├── cmd/{root.rs, help.rs}
├── config.rs
├── driver/{mod.rs, mysql.rs, postgres.rs, redis.rs, sqlite.rs}
├── output/{mod.rs, table.rs}
├── guard.rs
└── error.rs
```

## 许可证

[MIT](LICENSE) © dbcli contributors
