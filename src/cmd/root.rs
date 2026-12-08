//! CLI 主流程：参数解析 → 密码解析 → 参数校验 → 只读校验 → 执行 → 输出。
//!
//! 这个文件包含较多 Rust 常见写法：clap 派生宏、trait object、闭包、
//! `Result` 的 `?`、`Option` 的 `as_deref`、catch_unwind 等。

use std::io::{BufRead, IsTerminal, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Instant;

use clap::builder::BoolishValueParser;
use clap::Parser;

use crate::cmd::help;
use crate::config::{self, Config, RawOptions};
use crate::driver::{self, ResultSet};
use crate::error::{CliError, INTERNAL, INVALID_ARGS};
use crate::guard;
use crate::output;

/// clap 的参数定义结构体。
///
/// `#[derive(Parser)]` 会根据字段自动生成命令行解析代码。
/// `#[command(...)]` 是给整个命令的配置：
/// - `disable_help_flag/disable_version_flag`：禁用 clap 自带 help/version，
///   因为我们自己实现了 `--help`，需要特殊的 TTY 分流逻辑；
/// - `color = Never`：错误信息不带 ANSI 颜色，方便 Agent 解析。
#[derive(Parser, Debug)]
#[command(
    name = "dbcli",
    disable_help_flag = true,
    disable_version_flag = true,
    color = clap::ColorChoice::Never
)]
struct Cli {
    // 所有可能“没传”的参数都用 Option<T>。
    // `#[arg(short = 't', long = "type")]` 表示同时支持 -t 和 --type。
    #[arg(short = 't', long = "type")]
    db_type: Option<String>,

    #[arg(short = 'H', long = "host")]
    host: Option<String>,

    // u16 让 clap 在解析阶段就拒绝超出 0..65535 的值。
    #[arg(short = 'P', long = "port")]
    port: Option<u16>,

    #[arg(short = 'u', long = "user")]
    user: Option<String>,

    #[arg(long = "pwd")]
    pwd: Option<String>,

    #[arg(long = "pwd-file")]
    pwd_file: Option<String>,

    #[arg(short = 'd', long = "database")]
    database: Option<String>,

    #[arg(long = "db")]
    db_index: Option<i64>,

    #[arg(short = 'q', long = "query")]
    query: Option<String>,

    #[arg(long = "sql")]
    sql: Option<String>,

    // format 也用 Option：需要区分“没传”（help 时按 TTY 决定格式）
    // 和“显式传 json/table”。
    #[arg(long = "format")]
    format: Option<String>,

    // default_value_t 让 clap 在未传时直接填默认值，字段类型是 i64 而不是 Option。
    #[arg(long = "max-rows", default_value_t = config::DEFAULT_MAX_ROWS)]
    max_rows: i64,

    #[arg(long = "timeout", default_value_t = config::DEFAULT_TIMEOUT)]
    timeout: i64,

    // read-only 兼容参数：
    // - num_args = 0..=1：可以只写 --read-only，也可以 --read-only=false；
    // - require_equals：只接受 `=false` 形式，避免把下一个位置参数吃掉；
    // - default_missing_value：只写 --read-only 时等价于 true；
    // - BoolishValueParser：接受 true/false/yes/no 等写法。
    #[arg(
        long = "read-only",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        value_parser = BoolishValueParser::new()
    )]
    read_only: Option<bool>,

    // --allow-ops：逗号分隔的 SQL 操作类别；不传则 SQL 严格只读。
    #[arg(long = "allow-ops")]
    allow_ops: Option<String>,

    // 自定义 help/schema 开关，使用 SetTrue action（出现即为 true）。
    #[arg(short = 'h', long = "help", action = clap::ArgAction::SetTrue)]
    help: bool,

    #[arg(long = "schema", action = clap::ArgAction::SetTrue)]
    schema: bool,
}

/// 生产入口：接管真实 stdin/stdout。
pub fn run(args: &[String]) -> i32 {
    let stdin = std::io::stdin();
    // lock() 拿到带缓冲的锁，避免每次读写都加锁。
    let mut stdin_lock = stdin.lock();

    let stdout = std::io::stdout();
    // is_terminal() 判断 stdout 是否连接到终端，用来决定 --help 默认格式。
    let tty = stdout.is_terminal();
    let mut stdout_lock = stdout.lock();

    run_with(args, &mut stdin_lock, &mut stdout_lock, tty)
}

/// 可测试入口：stdin/stdout 用 trait object 注入，测试时传内存对象。
pub fn run_with(
    args: &[String],
    stdin: &mut dyn BufRead,
    stdout: &mut dyn Write,
    tty: bool,
) -> i32 {
    // 先把输出写进内存缓冲区：如果执行中途 panic，可以清空半截 JSON，
    // 只输出一条完整的 INTERNAL 错误。
    let mut buf: Vec<u8> = Vec::new();

    // 闭包 `|out| execute(args, stdin, out, tty)` 捕获 args/stdin/tty，
    // out 由 execute_with_recovery 在调用时传入。
    let code = execute_with_recovery(|out| execute(args, stdin, out, tty), &mut buf);

    // 统一在最后写 stdout；忽略写失败（例如管道被关闭）。
    let _ = stdout.write_all(&buf);
    code
}

/// 捕获 panic，转换成结构化 INTERNAL 错误。
///
/// 泛型 `F: FnOnce(&mut Vec<u8>) -> i32`：只调用一次的闭包，返回退出码。
/// `catch_unwind` 需要闭包满足 UnwindSafe；这里用 AssertUnwindSafe 承诺
/// “即使闭包内部有可变状态，也知道自己在做什么”。
fn execute_with_recovery<F>(f: F, out: &mut Vec<u8>) -> i32
where
    F: FnOnce(&mut Vec<u8>) -> i32,
{
    match catch_unwind(AssertUnwindSafe(|| f(out))) {
        Ok(code) => code,
        Err(payload) => {
            // 丢弃 panic 前写入的半截内容。
            out.clear();
            let e = CliError::new(
                INTERNAL,
                format!(
                    "internal panic: {}",
                    CliError::panic_message(payload.as_ref())
                ),
                "内部错误；请重试，若持续出现请反馈",
            );
            let _ = output::write_failure(out, &e);
            1
        }
    }
}

/// 正常执行流程。
fn execute(args: &[String], stdin: &mut dyn BufRead, out: &mut dyn Write, tty: bool) -> i32 {
    // clap 期望 argv[0] 是程序名；这里把 "dbcli" 拼到参数前面。
    // once + chain 都是迭代器适配器，惰性求值。
    let argv = std::iter::once("dbcli".to_string()).chain(args.iter().cloned());
    let cli = match Cli::try_parse_from(argv) {
        Ok(cli) => cli,
        Err(e) => {
            // clap 的错误字符串可能包含多行和 Usage，这里只取第一行做 message。
            let text = e.to_string();
            let first = text.lines().next().unwrap_or("invalid arguments").trim();
            let msg = first.strip_prefix("error: ").unwrap_or(first);
            let _ = output::write_failure(out, &CliError::invalid_args(msg));
            return 2;
        }
    };

    // --help / --schema 是“正常请求”：不校验必填参数，直接输出并返回 0。
    if cli.help {
        // as_deref(): Option<String> -> Option<&str>
        help::print_help(out, cli.format.as_deref(), tty);
        return 0;
    }
    if cli.schema {
        help::print_schema(out);
        return 0;
    }

    // --read-only 仅为兼容旧调用保留，实际是否可写由 --allow-ops 决定；
    // 这里显式表明该参数被解析但不使用，避免未使用警告。
    let _ = cli.read_only;

    let password = match resolve_password(cli.pwd.as_deref(), cli.pwd_file.as_deref(), stdin) {
        Ok(p) => p,
        Err(msg) => {
            let _ = output::write_failure(out, &CliError::invalid_args(msg));
            return 2;
        }
    };

    // 把 clap 结构体转换成内部 RawOptions。
    // 注意：cli 的字段被逐个 move 进 raw，之后不能再使用 cli。
    let raw = RawOptions {
        db_type: cli.db_type,
        host: cli.host,
        port: cli.port,
        user: cli.user,
        password,
        database: cli.database,
        db_index: cli.db_index,
        query: cli.query,
        sql: cli.sql,
        format: cli.format,
        max_rows: cli.max_rows,
        timeout: cli.timeout,
        allow_ops: cli.allow_ops,
    };

    let cfg = match config::normalize(&raw) {
        Ok(cfg) => cfg,
        Err(msg) => {
            let _ = output::write_failure(out, &CliError::invalid_args(msg));
            return 2;
        }
    };

    // 只读校验在建立连接之前进行：未放行的写语句不会碰到数据库。
    // 默认只读；传 --allow-ops 后仅放开指定类别。
    // 被拒绝时把原始 SQL 放进 manual_sql，供 Agent 提示用户手动执行。
    if let Err(msg) = guard::check_with_ops(&cfg.db_type, &cfg.query, &cfg.allow_ops) {
        let _ = output::write_failure(out, &CliError::denied(msg, &cfg.query));
        return 1;
    }

    run_query(&cfg, out)
}

/// 创建驱动、执行查询并输出。
fn run_query(cfg: &Config, out: &mut dyn Write) -> i32 {
    // create 返回 Box<dyn Driver>：具体是哪种数据库由运行时决定。
    let mut driver = match driver::create(&cfg.db_type) {
        Ok(d) => d,
        Err(e) => {
            let _ = output::write_failure(out, &e);
            return exit_code(&e);
        }
    };

    let start = Instant::now();

    // 立即调用的闭包 (|| { ... })()，用来把 open+exec 包成一个 Result，
    // 方便在统一位置做 close 和错误处理（类似 try/finally）。
    let result: Result<ResultSet, CliError> = (|| {
        driver::open_guarded(driver.as_mut(), cfg)?;
        driver::exec_guarded(driver.as_mut(), &cfg.query, cfg.max_rows)
    })();

    // 无论成功失败都显式关闭连接。
    // 即使这里 panic，driver 的 Drop 也会兜底关闭。
    driver.close();

    match result {
        Ok(mut res) => {
            // elapsed_ms 包含建连 + 查询的总耗时。
            res.elapsed_ms = start.elapsed().as_millis() as u64;
            match output::write_success(out, &cfg.db_type, &res, &cfg.format) {
                Ok(()) => 0,
                Err(_) => 1,
            }
        }
        Err(e) => {
            let _ = output::write_failure(out, &e);
            exit_code(&e)
        }
    }
}

/// 密码优先级：--pwd > DBCLI_PWD > --pwd-file > --pwd -（stdin）。
fn resolve_password(
    pwd: Option<&str>,
    pwd_file: Option<&str>,
    stdin: &mut dyn BufRead,
) -> Result<String, String> {
    if let Some(p) = pwd {
        if !p.is_empty() && p != "-" {
            return Ok(p.to_string());
        }
    }

    // std::env::var 返回 Result：变量不存在是 Err，不是 panic。
    if let Ok(env) = std::env::var("DBCLI_PWD") {
        if !env.is_empty() {
            return Ok(env);
        }
    }

    if let Some(path) = pwd_file {
        if !path.is_empty() {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("failed to read --pwd-file: {e}"))?;
            return Ok(trim_newlines(&text));
        }
    }

    if pwd == Some("-") {
        let mut s = String::new();
        // read_to_string 会一直读到 EOF；测试时用 Cursor 模拟 stdin。
        stdin
            .read_to_string(&mut s)
            .map_err(|e| format!("failed to read password from stdin: {e}"))?;
        return Ok(trim_newlines(&s));
    }
    Ok(String::new())
}

fn trim_newlines(s: &str) -> String {
    // trim_end_matches 接收字符数组作为模式，去掉末尾所有 \r 和 \n。
    s.trim_end_matches(['\r', '\n']).to_string()
}

fn exit_code(e: &CliError) -> i32 {
    if e.code == INVALID_ARGS {
        2
    } else {
        1
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::sqlite::SQLiteDriver;
    use crate::driver::Driver;
    use serde_json::Value;
    use std::io::Cursor;
    use tempfile::TempDir;

    /// 用内存 stdin/stdout 调用 CLI，返回退出码和输出文本。
    fn run_args(args: &[&str]) -> (i32, String) {
        let mut stdin = Cursor::new(Vec::<u8>::new());
        let mut out: Vec<u8> = Vec::new();
        let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let code = run_with(&argv, &mut stdin, &mut out, false);
        // from_utf8 失败说明输出不是 UTF-8；测试里直接 unwrap。
        (code, String::from_utf8(out).unwrap())
    }

    fn temp_db_path(dir: &TempDir) -> String {
        dir.path().join("app.db").to_string_lossy().into_owned()
    }

    fn sqlite_config(path: &str, read_only: bool) -> Config {
        Config {
            db_type: "sqlite".to_string(),
            host: String::new(),
            port: 0,
            user: String::new(),
            password: String::new(),
            database: path.to_string(),
            db_index: 0,
            query: String::new(),
            format: "json".to_string(),
            max_rows: 1000,
            timeout: 10,
            read_only,
            allow_ops: Vec::new(),
        }
    }

    /// 测试夹具：直接用驱动写入数据（CLI 本身是只读的）。
    fn seed(path: &str, stmts: &[&str]) {
        let mut d = SQLiteDriver::default();
        d.open(&sqlite_config(path, false)).expect("seed open");
        for stmt in stmts {
            d.exec(stmt, 1000).expect("seed exec");
        }
        d.close();
    }

    #[test]
    fn help_and_schema_include_sqlite() {
        let (code, out) = run_args(&["--help"]);
        assert_eq!(code, 0);
        // serde_json::Value 支持用 ["key"] 下标访问对象字段。
        let doc: Value = serde_json::from_str(&out).expect("help json");
        let args = doc["args"].as_array().expect("args");
        let type_arg = args.iter().find(|a| a["name"] == "type").expect("type");
        let enums = type_arg["enum"].as_array().expect("enum");
        assert!(enums.iter().any(|e| e == "sqlite"));
        let ro = args
            .iter()
            .find(|a| a["name"] == "read-only")
            .expect("read-only");
        assert_eq!(ro["default"], true);

        let allow_ops = args
            .iter()
            .find(|a| a["name"] == "allow-ops")
            .expect("allow-ops");
        assert_eq!(allow_ops["default"], "read-only");
        assert_eq!(allow_ops["enum"][1], "dml");
        assert!(allow_ops["description"]
            .as_str()
            .unwrap_or_default()
            .to_uppercase()
            .contains("READ-ONLY"));

        let (code, out) = run_args(&["--schema"]);
        assert_eq!(code, 0);
        let doc: Value = serde_json::from_str(&out).expect("schema json");
        assert!(doc["types"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == "sqlite"));
    }

    #[test]
    fn text_help_forced() {
        let (code, out) = run_args(&["--help", "--format", "text"]);
        assert_eq!(code, 0);
        assert!(out.contains("USAGE"), "{out}");
        assert!(out.contains("dbcli v1.0.1"), "{out}");
        assert!(out.contains("SQL READ-ONLY BY DEFAULT"), "{out}");
        assert!(out.contains("--allow-ops"), "{out}");
    }

    #[test]
    fn sqlite_end_to_end() {
        let dir = TempDir::new().unwrap();
        let path = temp_db_path(&dir);
        seed(
            &path,
            &[
                "create table t(id integer primary key, name text, note text)",
                "insert into t(id, name, note) values (1,'alice',null),(2,'bob','n'),(3,'carol','c'),(4,'dave','d'),(5,'eve','e')",
            ],
        );

        let (code, out) = run_args(&[
            "-t",
            "sqlite",
            "-d",
            &path,
            "-H",
            "ignored",
            "-P",
            "1234",
            "-q",
            "select id, name, note from t order by id",
            "--max-rows",
            "3",
        ]);
        assert_eq!(code, 0, "{out}");
        let doc: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(doc["ok"], true);
        assert_eq!(doc["type"], "sqlite");
        assert_eq!(doc["row_count"], 3);
        assert_eq!(doc["truncated"], true);
        assert_eq!(doc["columns"][0], "id");
        assert_eq!(doc["rows"][0][1], "alice");
        assert!(doc["rows"][0][2].is_null());

        let (code, out) = run_args(&[
            "-t",
            "sqlite",
            "-d",
            &path,
            "-q",
            "select count(*) as c from t",
        ]);
        assert_eq!(code, 0);
        let doc: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(doc["rows"][0][0], 5);

        let (code, out) = run_args(&[
            "-t",
            "sqlite",
            "-d",
            &path,
            "-q",
            "select name from t where id = 1",
            "--format",
            "table",
        ]);
        assert_eq!(code, 0);
        assert!(out.contains("alice"), "{out}");
    }

    #[test]
    fn write_denied_returns_manual_sql() {
        let dir = TempDir::new().unwrap();
        let path = temp_db_path(&dir);
        seed(
            &path,
            &[
                "create table t(id integer primary key, name text)",
                "insert into t(id, name) values (1, 'alice')",
            ],
        );

        let write = "update t set name = 'hacked' where id = 1";
        // 分别测试“不传 --read-only”和“显式 --read-only=false”，都必须拒绝。
        for extra in [None, Some("--read-only=false")] {
            let mut args = vec!["-t", "sqlite", "-d", &path, "-q", write];
            if let Some(flag) = extra {
                args.push(flag);
            }
            let (code, out) = run_args(&args);
            assert_eq!(code, 1, "{out}");
            let doc: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(doc["error"]["code"], "QUERY_DENIED");
            assert_eq!(doc["error"]["manual_sql"], write);
        }

        // 确认数据没有被修改。
        let (code, out) = run_args(&["-t", "sqlite", "-d", &path, "-q", "select name from t"]);
        assert_eq!(code, 0);
        let doc: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(doc["rows"][0][0], "alice");
    }

    #[test]
    fn allow_ops_enables_writes_by_category() {
        let dir = TempDir::new().unwrap();
        let path = temp_db_path(&dir);
        seed(
            &path,
            &[
                "create table t(id integer primary key, name text)",
                "insert into t(id, name) values (1, 'alice')",
            ],
        );

        // 放行 dml 后可以写入。
        let (code, out) = run_args(&[
            "-t",
            "sqlite",
            "-d",
            &path,
            "--allow-ops",
            "dml",
            "-q",
            "insert into t(id, name) values (2, 'bob')",
        ]);
        assert_eq!(code, 0, "{out}");

        let (code, out) = run_args(&[
            "-t",
            "sqlite",
            "-d",
            &path,
            "-q",
            "select name from t order by id",
        ]);
        assert_eq!(code, 0, "{out}");
        let doc: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(doc["rows"][1][0], "bob");

        // dml 不包含 ddl：建表仍被拒绝，并返回 manual_sql。
        let (code, out) = run_args(&[
            "-t",
            "sqlite",
            "-d",
            &path,
            "--allow-ops",
            "dml",
            "-q",
            "create table x(id integer)",
        ]);
        assert_eq!(code, 1, "{out}");
        let doc: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(doc["error"]["code"], "QUERY_DENIED");
        assert!(!doc["error"]["manual_sql"]
            .as_str()
            .unwrap_or_default()
            .is_empty());

        // all 放开 DDL。
        let (code, out) = run_args(&[
            "-t",
            "sqlite",
            "-d",
            &path,
            "--allow-ops",
            "all",
            "-q",
            "create table x(id integer)",
        ]);
        assert_eq!(code, 0, "{out}");

        // 非法取值属于参数错误。
        let (code, out) = run_args(&[
            "-t",
            "sqlite",
            "-d",
            &path,
            "--allow-ops",
            "bogus",
            "-q",
            "select 1",
        ]);
        assert_eq!(code, 2, "{out}");
        let doc: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(doc["error"]["code"], "INVALID_ARGS");
    }

    #[test]
    fn sqlite_errors_and_limits() {
        let dir = TempDir::new().unwrap();
        let path = temp_db_path(&dir);
        seed(&path, &["create table t(id integer primary key)"]);
        let missing = dir.path().join("missing.db").to_string_lossy().into_owned();

        // 元组：(参数, 期望退出码, 期望错误码)
        let cases: Vec<(Vec<&str>, i32, &str)> = vec![
            (vec!["-t", "sqlite", "-q", "select 1"], 2, "INVALID_ARGS"),
            (
                vec!["-t", "sqlite", "-d", &path, "-q", "select * from nope"],
                1,
                "QUERY_SYNTAX",
            ),
            (
                vec!["-t", "sqlite", "-d", &missing, "-q", "select 1"],
                2,
                "INVALID_ARGS",
            ),
            (
                vec![
                    "-t",
                    "sqlite",
                    "-d",
                    &path,
                    "-q",
                    "select 1",
                    "--max-rows",
                    "10001",
                ],
                2,
                "INVALID_ARGS",
            ),
            (
                vec![
                    "-t",
                    "sqlite",
                    "-d",
                    &path,
                    "-q",
                    "select 1",
                    "--timeout",
                    "301",
                ],
                2,
                "INVALID_ARGS",
            ),
        ];

        for (args, want_code, want_err) in cases {
            let (code, out) = run_args(&args);
            assert_eq!(code, want_code, "{args:?} => {out}");
            let doc: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(doc["error"]["code"], want_err, "{out}");
            assert!(!doc["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .is_empty());
        }
        // 只读打开不存在的文件时，不应创建文件。
        assert!(!std::path::Path::new(&missing).exists());
    }

    #[test]
    fn panic_recovery_returns_internal() {
        let mut buf: Vec<u8> = Vec::new();
        // 故意 panic，验证 execute_with_recovery 能吞掉并输出 INTERNAL。
        let code = execute_with_recovery(|_out| panic!("boom"), &mut buf);
        assert_eq!(code, 1);
        let doc: Value = serde_json::from_slice(&buf).unwrap();
        assert_eq!(doc["error"]["code"], "INTERNAL");
        assert!(doc["error"]["message"]
            .as_str()
            .unwrap()
            .contains("internal panic: boom"));
    }
}
