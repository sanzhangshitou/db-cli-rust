//! 参数规范化。
//!
//! 命令行解析得到的原始值（`RawOptions`）允许字段缺失，
//! 这里把缺失值补成默认值，并做合法性校验，最终得到驱动可直接使用的 `Config`。

// Rust 的常量必须显式标注类型。i64 是有符号 64 位整数，可表示负数，
// 便于后续做 “< 1” 这类范围校验。
pub const DEFAULT_MAX_ROWS: i64 = 1000;
pub const MAX_ROWS_LIMIT: i64 = 10000;
pub const DEFAULT_TIMEOUT: i64 = 30;
pub const TIMEOUT_LIMIT: i64 = 300;

/// `--allow-ops` 支持的 SQL 操作类别；`all` 表示全部类别。
pub const ALLOW_OPS: [&str; 7] = ["dql", "dml", "ddl", "dcl", "tcl", "utility", "all"];

/// 规范化后的配置，字段都是拥有所有权的 `String` / 整数，
/// 不依赖命令行参数的临时值，可以自由跨模块传递。
///
/// `#[derive(...)]` 自动实现常用 trait：
/// - Debug：可用 `{:?}` 打印
/// - Clone：可显式复制
#[derive(Debug, Clone)]
pub struct Config {
    pub db_type: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    pub db_index: i64,
    pub query: String,
    pub format: String,
    pub max_rows: usize,
    pub timeout: u64,
    /// 为 true 时驱动会在会话层再设置只读限制。
    /// SQL 类型未传 `--allow-ops`（或仅传 dql）时为 true；Redis 恒为 false。
    pub read_only: bool,
    /// 规范化后的 `--allow-ops` 列表，取值 dql/dml/ddl/dcl/tcl/utility/all。
    pub allow_ops: Vec<String>,
}

/// 命令行原始参数。
///
/// 为什么大量字段是 `Option<T>`？
/// - `Some(x)` 表示用户显式传了该参数；
/// - `None` 表示没传，需要回填默认值。
///
/// 如果直接用 `String::new()`，就无法区分“没传”和“传了空字符串”。
///
/// `#[derive(Default)]` 会自动生成一个“所有字段取默认值”的构造函数：
/// `Option` 默认是 None，String 默认是空串，整数默认是 0。
#[derive(Debug, Default)]
pub struct RawOptions {
    pub db_type: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub password: String,
    pub database: Option<String>,
    pub db_index: Option<i64>,
    pub query: Option<String>,
    pub sql: Option<String>,
    pub format: Option<String>,
    pub max_rows: i64,
    pub timeout: i64,
    /// `--allow-ops` 的原始值，逗号分隔；空字符串表示只读。
    pub allow_ops: Option<String>,
}

/// 校验原始参数并应用按类型区分的默认值。
///
/// 返回 `Result<Config, String>`：
/// - 成功：`Ok(Config)`
/// - 失败：`Err(错误描述)`，由 cmd 层转换成 INVALID_ARGS。
pub fn normalize(raw: &RawOptions) -> Result<Config, String> {
    // as_deref(): Option<String> -> Option<&str>，不复制字符串；
    // unwrap_or("")：没有值时用空字符串；
    // trim()：去掉首尾空白；to_lowercase()：统一小写。
    let mut db_type = raw.db_type.as_deref().unwrap_or("").trim().to_lowercase();

    // match 是 Rust 的模式匹配，必须覆盖所有情况。
    // `"mysql" | "pgsql"` 表示多个模式共享同一分支（or 模式）。
    match db_type.as_str() {
        "mysql" | "pgsql" | "redis" | "sqlite" => {}
        // postgres / postgresql 是 pgsql 的别名，这里统一成 pgsql。
        "postgres" | "postgresql" => db_type = "pgsql".to_string(),
        "" => return Err("--type is required (mysql, pgsql, redis or sqlite)".to_string()),
        // `other` 绑定“其他任意值”，类似 default 分支。
        // `{other:?}` 用 Debug 格式输出（带引号），比 `{}` 更适合错误提示。
        other => {
            return Err(format!(
                "unsupported --type {other:?} (want mysql, pgsql, redis or sqlite)"
            ))
        }
    }

    let host = raw.host.as_deref().unwrap_or("").trim().to_string();
    if db_type != "sqlite" && host.is_empty() {
        return Err("--host is required".to_string());
    }

    // clone()：RawOptions 是借用进来的（&RawOptions），
    // 不能把里面的 String 直接移走，所以复制一份。
    // unwrap_or_default(): None -> String::new()
    let database = raw.database.clone().unwrap_or_default();
    if db_type == "sqlite" && database.trim().is_empty() {
        return Err("--database is required for sqlite (path to the database file)".to_string());
    }

    // is_some() 只关心“有没有值”，不关心值内容。
    if raw.query.is_some() && raw.sql.is_some() {
        return Err("--sql and --query are mutually exclusive".to_string());
    }
    // or_else 接收一个闭包，只有前面的 Option 为 None 时才执行闭包（惰性求值）。
    // `|| raw.query.clone()` 里 `||` 是零参数闭包。
    let query = raw
        .sql
        .clone()
        .or_else(|| raw.query.clone())
        .unwrap_or_default();
    if query.trim().is_empty() {
        return Err("--query (or --sql) is required".to_string());
    }

    // 表达式可以作为值赋给变量：if/else 两个分支都返回 u16。
    let port = if db_type == "sqlite" {
        // SQLite 是文件数据库，端口无意义，统一置 0。
        0
    } else {
        // 注意 unwrap_or 的参数会先求值；这里只是在 match 内部算默认端口，成本很低。
        let p = raw.port.unwrap_or(match db_type.as_str() {
            "mysql" => 3306,
            "pgsql" => 5432,
            "redis" => 6379,
            _ => 0,
        });
        if p == 0 {
            return Err("--port must be between 1 and 65535, got 0".to_string());
        }
        p
    };

    let mut user = raw.user.clone().unwrap_or_default();
    if db_type == "redis" && user.is_empty() {
        user = "default".to_string();
    }

    let db_index = raw.db_index.unwrap_or(0);
    if db_index < 0 {
        return Err(format!("--db must be non-negative, got {db_index}"));
    }

    let mut format = raw.format.as_deref().unwrap_or("").trim().to_lowercase();
    if format.is_empty() {
        format = "json".to_string();
    }
    if format != "json" && format != "table" {
        return Err(format!(
            "unsupported --format {:?} (want json or table)",
            raw.format.as_deref().unwrap_or("")
        ));
    }

    // 范围校验：只允许 1..=10000、1..=300。
    if raw.max_rows < 1 || raw.max_rows > MAX_ROWS_LIMIT {
        return Err(format!(
            "--max-rows must be between 1 and {MAX_ROWS_LIMIT}, got {}",
            raw.max_rows
        ));
    }
    if raw.timeout < 1 || raw.timeout > TIMEOUT_LIMIT {
        return Err(format!(
            "--timeout must be between 1 and {TIMEOUT_LIMIT} seconds, got {}",
            raw.timeout
        ));
    }

    // --allow-ops：空表示默认只读；未知取值或空项属于参数错误。
    let allow_ops = normalize_allow_ops(raw.allow_ops.as_deref().unwrap_or(""))?;

    // Redis 不参与分类，所有非空命令默认放行，会话级只读对它无意义。
    // SQL 只要放行了任意非 dql 类别（含 all），就关闭会话级只读。
    let read_only = if db_type == "redis" {
        false
    } else {
        !allow_ops.iter().any(|op| {
            matches!(
                op.as_str(),
                "dml" | "ddl" | "dcl" | "tcl" | "utility" | "all"
            )
        })
    };

    // 结构体简写：字段名和变量名同名时，可只写一次。
    Ok(Config {
        db_type,
        host,
        port,
        user,
        password: raw.password.clone(),
        database,
        db_index,
        query,
        format,
        // `as` 做整数类型转换。这里都已在上面校验过非负。
        max_rows: raw.max_rows as usize,
        timeout: raw.timeout as u64,
        read_only,
        allow_ops,
    })
}

/// 解析逗号分隔的 `--allow-ops` 取值。
///
/// - `raw` 为空：返回空 `Vec`，表示默认只读；
/// - 允许 `dql`、`dml`、`ddl`、`dcl`、`tcl`、`utility`、`all`；
/// - 返回去重、小写、去空白后的列表；空项或未知取值返回错误。
///
/// @author 张磊
pub fn normalize_allow_ops(raw: &str) -> Result<Vec<String>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(Vec::new());
    }

    let mut ops: Vec<String> = Vec::with_capacity(ALLOW_OPS.len());
    for part in raw.split(',') {
        let op = part.trim().to_lowercase();
        if op.is_empty() {
            return Err("--allow-ops contains an empty value".to_string());
        }
        if !ALLOW_OPS.contains(&op.as_str()) {
            return Err(format!(
                "unsupported --allow-ops value {part:?} (want dql, dml, ddl, dcl, tcl, utility or all)"
            ));
        }
        if !ops.contains(&op) {
            ops.push(op);
        }
    }
    Ok(ops)
}

// `#[cfg(test)]` 表示只在测试构建时编译这个模块。
#[cfg(test)]
mod tests {
    // `use super::*` 把父模块（config）的所有名字引入当前作用域。
    use super::*;

    fn base() -> RawOptions {
        RawOptions {
            db_type: Some("sqlite".to_string()),
            database: Some("/tmp/app.db".to_string()),
            query: Some("select 1".to_string()),
            format: Some("json".to_string()),
            max_rows: 1000,
            timeout: 30,
            // `..Default::default()` 是结构体更新语法：
            // 未列出的字段取 Default 值。
            ..Default::default()
        }
    }

    #[test]
    fn sqlite_defaults_and_read_only() {
        let mut raw = base();
        raw.port = Some(9999);
        let cfg = normalize(&raw).expect("normalize");
        assert_eq!(cfg.db_type, "sqlite");
        assert_eq!(cfg.port, 0); // sqlite 忽略端口
        assert_eq!(cfg.host, "");
        assert_eq!(cfg.user, "");
        assert!(cfg.read_only); // 默认只读
        assert!(cfg.allow_ops.is_empty());
    }

    #[test]
    fn sqlite_requires_database() {
        let mut raw = base();
        raw.database = Some("   ".to_string());
        assert!(normalize(&raw).is_err());
    }

    #[test]
    fn query_alias_conflict() {
        let mut raw = base();
        raw.sql = Some("select 2".to_string());
        // unwrap_err()：期望 Result 是 Err，取出错误值。
        let err = normalize(&raw).unwrap_err();
        assert!(err.contains("mutually exclusive"), "{err}");
    }

    #[test]
    fn validation_limits() {
        // 元组数组：元素是 (名称, 修改闭包)。
        // 这里把闭包强制转换成 fn(&mut RawOptions)，让数组元素类型一致。
        for (name, mutate) in [
            (
                "bad type",
                (|r: &mut RawOptions| r.db_type = Some("oracle".into())) as fn(&mut RawOptions),
            ),
            ("empty type", |r: &mut RawOptions| {
                r.db_type = Some(String::new())
            }),
            ("bad format", |r: &mut RawOptions| {
                r.format = Some("yaml".into())
            }),
            ("max rows", |r: &mut RawOptions| r.max_rows = 0),
            ("max rows limit", |r: &mut RawOptions| {
                r.max_rows = MAX_ROWS_LIMIT + 1
            }),
            ("timeout", |r: &mut RawOptions| r.timeout = 0),
            ("timeout limit", |r: &mut RawOptions| {
                r.timeout = TIMEOUT_LIMIT + 1
            }),
            ("negative db", |r: &mut RawOptions| r.db_index = Some(-1)),
        ] {
            let mut raw = base();
            mutate(&mut raw);
            assert!(normalize(&raw).is_err(), "{name} should fail");
        }
    }

    #[test]
    fn non_sqlite_requires_host() {
        let mut raw = base();
        raw.db_type = Some("mysql".to_string());
        raw.database = Some("app".to_string());
        let err = normalize(&raw).unwrap_err();
        assert!(err.contains("--host is required"), "{err}");
    }

    #[test]
    fn port_defaults() {
        for (typ, want) in [
            ("mysql", 3306),
            ("pgsql", 5432),
            ("postgres", 5432),
            ("redis", 6379),
        ] {
            let mut raw = base();
            raw.db_type = Some(typ.to_string());
            raw.host = Some("127.0.0.1".to_string());
            // expect()：成功时取值，失败时 panic 并显示给定消息。
            let cfg = normalize(&raw).expect("normalize");
            assert_eq!(cfg.port, want);
        }
    }

    #[test]
    fn allow_ops_default_read_only() {
        let cfg = normalize(&base()).expect("normalize");
        assert!(cfg.read_only);
        assert!(cfg.allow_ops.is_empty());
    }

    #[test]
    fn allow_ops_normalizes_case_and_duplicates() {
        let mut raw = base();
        raw.allow_ops = Some(" DML , dml ".to_string());
        let cfg = normalize(&raw).expect("normalize");
        assert!(!cfg.read_only);
        assert_eq!(cfg.allow_ops.len(), 1);
        assert_eq!(cfg.allow_ops[0], "dml");
    }

    #[test]
    fn allow_ops_dql_keeps_session_read_only() {
        let mut raw = base();
        raw.allow_ops = Some("dql".to_string());
        let cfg = normalize(&raw).expect("normalize");
        assert!(cfg.read_only);
    }

    #[test]
    fn allow_ops_write_categories_disable_session_read_only() {
        for op in ["dml", "ddl", "dcl", "tcl", "utility", "all"] {
            let mut raw = base();
            raw.allow_ops = Some(op.to_string());
            let cfg = normalize(&raw).expect("normalize");
            assert!(!cfg.read_only, "{op} should disable session read-only");
        }
    }

    #[test]
    fn redis_is_never_session_read_only() {
        let mut raw = base();
        raw.db_type = Some("redis".to_string());
        raw.host = Some("127.0.0.1".to_string());
        raw.database = Some(String::new());
        let cfg = normalize(&raw).expect("normalize");
        assert!(!cfg.read_only);
    }

    #[test]
    fn allow_ops_rejects_unknown_and_empty() {
        for (raw_value, want) in [
            ("dml,drop", "--allow-ops"),
            ("dml,,ddl", "empty"),
            ("redis", "--allow-ops"),
        ] {
            let mut raw = base();
            raw.allow_ops = Some(raw_value.to_string());
            let err = normalize(&raw).unwrap_err();
            assert!(err.contains(want), "{raw_value}: {err}");
        }
    }
}
