//! `--help` / `--schema` 输出。
//!
//! 这里演示了：
//! - `serde_json::json!` 宏：快速构造 JSON 值；
//! - 原始字符串 `r#"..."#`：里面可以自由写引号，不需要转义；
//! - `Option::map` 与带守卫的 `match`。

use std::io::Write;

use serde_json::json;

/// CLI 版本号：--help / --schema 都从这里取值，避免多处修改。
pub const VERSION: &str = "1.0.1";

const USAGE: &str = "dbcli --type <type> [--host <host>] [--port <port>] [--user <user>] [--pwd <pwd>] [--database <db>] [--allow-ops <ops>] --query <query>";

// 错误码常量数组。`[&str; 9]` 中的 9 是编译期长度。
const ERROR_CODES: [&str; 9] = [
    "INVALID_ARGS",
    "CONN_REFUSED",
    "CONN_TIMEOUT",
    "AUTH_FAILED",
    "QUERY_SYNTAX",
    "QUERY_DENIED",
    "QUERY_TIMEOUT",
    "ROW_LIMIT",
    "INTERNAL",
];

fn error_codes() -> Vec<&'static str> {
    // to_vec() 把数组复制成 Vec，方便交给 json! 宏。
    ERROR_CODES.to_vec()
}

fn exit_codes() -> serde_json::Value {
    // json! 宏会在编译期展开成构建 JSON 的代码。
    json!({"0": "success", "1": "business error", "2": "invalid args"})
}

fn args_doc() -> serde_json::Value {
    // 参数描述同时被 --help 和 --schema 复用，保证对外契约一致。
    json!([
        {"name": "type", "alias": "-t", "required": true, "type": "enum", "enum": ["mysql", "pgsql", "redis", "sqlite"], "description": "Database type (postgres is accepted as alias of pgsql)"},
        {"name": "host", "alias": "-H", "required": false, "type": "string", "description": "Hostname or IP (required for mysql/pgsql/redis, ignored for sqlite)"},
        {"name": "port", "alias": "-P", "required": false, "type": "int", "default_by_type": {"mysql": 3306, "pgsql": 5432, "redis": 6379}, "description": "Port (not used for sqlite)"},
        {"name": "user", "alias": "-u", "required": false, "type": "string", "default_by_type": {"redis": "default"}, "description": "Username (not used for sqlite)"},
        {"name": "pwd", "required": false, "type": "string", "description": "Password. NOT RECOMMENDED. Prefer DBCLI_PWD env or --pwd-file or --pwd -"},
        {"name": "pwd-file", "required": false, "type": "string", "description": "Read password from file (trailing newline stripped)"},
        {"name": "database", "alias": "-d", "required": false, "type": "string", "description": "Database name (MySQL/PostgreSQL) or SQLite database file path (required for sqlite)"},
        {"name": "db", "required": false, "type": "int", "default": 0, "description": "Redis logical DB index"},
        {"name": "query", "alias": "-q", "required": true, "type": "string", "description": "SQL statement (mysql/pgsql/sqlite, read-only by default) or Redis command (redis, all commands allowed)"},
        {"name": "sql", "required": false, "type": "string", "description": "Alias of --query"},
        {"name": "format", "required": false, "type": "enum", "enum": ["json", "table"], "default": "json", "description": "Output format"},
        {"name": "max-rows", "required": false, "type": "int", "default": 1000, "description": "Max rows to return (1-10000)"},
        {"name": "timeout", "required": false, "type": "int", "default": 30, "description": "Timeout in seconds (1-300)"},
        {"name": "read-only", "required": false, "type": "bool", "default": true, "description": "Kept for compatibility. Read-only is the default; use --allow-ops to enable other operations"},
        {"name": "allow-ops", "required": false, "type": "list", "enum": ["dql", "dml", "ddl", "dcl", "tcl", "utility", "all"], "default": "read-only", "description": "Comma-separated SQL operation categories to allow: dql (SELECT/VALUES/TABLE/SHOW/DESCRIBE/EXPLAIN/WITH, already allowed), dml (INSERT/UPDATE/DELETE/MERGE/REPLACE/COPY), ddl (CREATE/ALTER/DROP/TRUNCATE/RENAME/COMMENT/ATTACH/DETACH/...), dcl (GRANT/REVOKE), tcl (BEGIN/START/COMMIT/ROLLBACK/SAVEPOINT/RELEASE/LOCK/...), utility (SET/USE/CALL/EXECUTE/VACUUM/ANALYZE/PRAGMA/...), all. Default (empty) is READ-ONLY SQL. Redis ignores this option: all Redis commands are allowed"},
        {"name": "help", "alias": "-h", "required": false, "type": "bool", "default": false, "description": "Print help. JSON when stdout is not a TTY"},
        {"name": "schema", "required": false, "type": "bool", "default": false, "description": "Print machine-readable schema and exit"}
    ])
}

/// 组装 JSON 版帮助文档。
fn help_doc() -> serde_json::Value {
    // 先取一份 error_codes，避免在 json! 宏里重复求值。
    let error_codes = error_codes();
    json!({
        "name": "dbcli",
        "version": VERSION,
        "description": "Universal database query CLI for AI agents. SQL is read-only by default (opt in to other operation classes with --allow-ops); Redis commands are all allowed. Supports MySQL, PostgreSQL, Redis, SQLite.",
        "usage": USAGE,
        "args": args_doc(),
        "examples": [
            {"description": "MySQL: query current time", "cmd": "dbcli --type mysql --host 127.0.0.1 --port 3306 --user root --pwd $DBCLI_PWD --database app --query \"select now()\""},
            {"description": "PostgreSQL: query current time", "cmd": "dbcli --type pgsql --host 127.0.0.1 --port 5432 --user postgres --pwd $DBCLI_PWD --database app --query \"select now()\""},
            {"description": "Redis: read a hash", "cmd": "dbcli --type redis --host 127.0.0.1 --port 6379 --pwd $DBCLI_PWD --db 0 --query \"HGETALL user:1\""},
            {"description": "SQLite: query current time", "cmd": "dbcli --type sqlite --database ./app.db --query \"select datetime('now')\""},
            {"description": "MySQL: allow DML only (default is read-only)", "cmd": "dbcli --type mysql --host 127.0.0.1 --port 3306 --user root --pwd $DBCLI_PWD --database app --allow-ops dml --query \"update users set name = 'x' where id = 1\""},
            {"description": "PostgreSQL: allow DDL only", "cmd": "dbcli --type pgsql --host 127.0.0.1 --port 5432 --user postgres --pwd $DBCLI_PWD --database app --allow-ops ddl --query \"create database trae\""}
        ],
        "output_schema": {
            "success_sql": {"ok": true, "type": "mysql", "columns": ["now()"], "rows": [["2026-11-29 10:00:00"]], "row_count": 1, "truncated": false, "elapsed_ms": 3},
            "success_redis": {"ok": true, "type": "redis", "result": {"field1": "v1", "field2": "v2"}, "truncated": false, "elapsed_ms": 1},
            "error": {"ok": false, "error": {"code": "CONN_REFUSED", "message": "...", "suggestion": "..."}},
            "write_denied": {"ok": false, "error": {"code": "QUERY_DENIED", "message": "statement UPDATE (dml) is not allowed (default is read-only; pass --allow-ops dml to allow it)", "suggestion": "默认只读，已阻止未放行的操作；确需执行请显式传 --allow-ops <类别>（dql,dml,ddl,dcl,tcl,utility 或 all），或将 error.manual_sql 交给用户手动执行", "manual_sql": "UPDATE users SET name = 'x' WHERE id = 1"}}
        },
        "error_codes": error_codes,
        "exit_codes": exit_codes()
    })
}

/// 输出帮助。
///
/// 规则与 Go 版一致：
/// - stdout 是 TTY → 文本；
/// - stdout 不是 TTY（Agent 子进程）→ JSON；
/// - 显式 `--format json|text` 覆盖默认行为。
pub fn print_help(w: &mut dyn Write, force_format: Option<&str>, tty: bool) {
    // `!tty`：非终端默认 JSON。
    let mut use_json = !tty;

    // map 把 Option<&str> 转成 Option<String>，再按值匹配。
    // `Some(f) if f == "json"` 是带守卫的模式：只有条件成立才进入该分支。
    match force_format.map(|s| s.to_lowercase()) {
        Some(f) if f == "json" => use_json = true,
        Some(f) if f == "table" || f == "text" => use_json = false,
        _ => {}
    }

    if use_json {
        // to_writer_pretty 输出带缩进的多行 JSON，方便人类阅读。
        // `&mut *w` 重新借用 trait object。
        let _ = serde_json::to_writer_pretty(&mut *w, &help_doc());
        let _ = writeln!(w);
    } else {
        // replace 把模板里的 {{VERSION}} 替换成真实版本号。
        let _ = write!(w, "{}", TEXT_HELP.replace("{{VERSION}}", VERSION));
    }
}

/// 输出严格机器可读的 schema（始终 JSON，不受 TTY 影响）。
pub fn print_schema(w: &mut dyn Write) {
    let doc = json!({
        "name": "dbcli",
        "version": VERSION,
        "types": ["mysql", "pgsql", "redis", "sqlite"],
        "args": args_doc(),
        "output_format": "json",
        "error_codes": error_codes(),
        "exit_codes": exit_codes()
    });
    let _ = serde_json::to_writer_pretty(&mut *w, &doc);
    let _ = writeln!(w);
}

// 原始字符串：`r#" ... "#` 里的双引号、反斜杠都不需要转义。
// 模板中用 {{VERSION}} 占位，运行时通过 replace 替换（不能用 format!，
// 因为正文里包含大量未转义的 `{`、`}` JSON 示例）。
const TEXT_HELP: &str = r#"dbcli v{{VERSION}} — Universal database query CLI for AI agents

USAGE
  dbcli --type <type> [--host <host>] [--port <port>] [--user <user>] [--pwd <pwd>] [--database <db>] [--allow-ops <ops>] --query <query>

SQL READ-ONLY BY DEFAULT
  Without --allow-ops, only DQL (read) statements are executed:
  SELECT, VALUES, TABLE, SHOW, DESCRIBE, EXPLAIN, WITH
  Any other SQL operation returns QUERY_DENIED and is never sent to the database.
  Redis does NOT use this classification: all Redis commands are allowed.

TYPES
  mysql     MySQL         default port 3306
  pgsql     PostgreSQL    default port 5432  (alias: postgres)
  redis     Redis         default port 6379
  sqlite    SQLite        file-based, no host/port; use --database <file>

ARGS
  -t, --type       enum     required   mysql | pgsql | redis | sqlite
  -H, --host       string   optional   required for mysql/pgsql/redis; ignored for sqlite
  -P, --port       int      optional   default per type (3306/5432/6379); ignored for sqlite
  -u, --user       string   optional   redis default: "default"; ignored for sqlite
      --pwd        string   optional   NOT RECOMMENDED; prefer DBCLI_PWD / --pwd-file / --pwd -
      --pwd-file   string   optional   read password from file
  -d, --database   string   optional   MySQL/PostgreSQL database name, or SQLite file path (required for sqlite)
      --db         int      optional   redis logical DB, default 0
  -q, --query      string   required   SQL (read-only by default) or Redis command (all allowed)
      --sql        string   optional   alias of --query
      --format     enum     optional   json (default) | table
      --max-rows   int      optional   default 1000, max 10000
      --timeout    int      optional   seconds, default 30, max 300
      --read-only  bool     optional   kept for compatibility; reads are the default
      --allow-ops  list     optional   comma-separated SQL classes:
                                       dql | dml | ddl | dcl | tcl | utility | all
                                       default empty = READ-ONLY (only dql: select/values/table/show/describe/explain/with)
                                       ignored for redis (all Redis commands allowed)
  -h, --help       bool     optional   print help (JSON when not a TTY)
      --schema     bool     optional   print machine-readable schema and exit

EXAMPLES
  MySQL:  dbcli -t mysql  -H 127.0.0.1 -P 3306 -u root     --pwd $DBCLI_PWD -d app -q "select now()"
  PgSQL:  dbcli -t pgsql  -H 127.0.0.1 -P 5432 -u postgres --pwd $DBCLI_PWD -d app -q "select now()"
  Redis:  dbcli -t redis  -H 127.0.0.1 -P 6379              --pwd $DBCLI_PWD --db 0 -q "HGETALL user:1"
  SQLite: dbcli -t sqlite --database ./app.db -q "select datetime('now')"
  Write:  dbcli -t mysql  -H 127.0.0.1 -P 3306 -u root     --pwd $DBCLI_PWD -d app --allow-ops dml -q "update t set name='x' where id=1"
  DDL:    dbcli -t pgsql  -H 127.0.0.1 -P 5432 -u postgres --pwd $DBCLI_PWD -d app --allow-ops ddl -q "create database trae"
  Multi:  dbcli -t pgsql  -H 127.0.0.1 -P 5432 -u postgres --pwd $DBCLI_PWD -d app --allow-ops ddl,dcl -q "grant select on t to u"
  Redis:  all commands are allowed; --allow-ops is not required (e.g. -q "SET k v")

OUTPUT (default JSON)
  success (sql):   {"ok":true,"type":"mysql","columns":[...],"rows":[[...]],"row_count":1,"truncated":false,"elapsed_ms":3}
  success (redis): {"ok":true,"type":"redis","result":...,"truncated":false,"elapsed_ms":1}
  error:           {"ok":false,"error":{"code":"CONN_REFUSED","message":"...","suggestion":"..."}}
  write denied:    {"ok":false,"error":{"code":"QUERY_DENIED","message":"...","suggestion":"...","manual_sql":"UPDATE ..."}}
                   returned only when --allow-ops did not allow the SQL operation (default is read-only);
                   pass the matching class (dml/ddl/dcl/tcl/utility or all) to execute it, or show manual_sql to the user.

ERROR CODES
  INVALID_ARGS  CONN_REFUSED  CONN_TIMEOUT  AUTH_FAILED  QUERY_SYNTAX
  QUERY_DENIED  QUERY_TIMEOUT ROW_LIMIT     INTERNAL

EXIT CODES
  0 success   1 business error   2 invalid args

Run `dbcli --schema` for a strict machine-readable contract.
"#;
