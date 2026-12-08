//! PostgreSQL 驱动（postgres crate）。
//!
//! 注意 PostgreSQL 没有 `DESCRIBE`，读结构需要查询 information_schema。
//! 这里重点处理“动态类型”：查询前不知道列是什么类型，需要按 Type 分别解码。

use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use postgres::types::{FromSql, Type};
use postgres::{Client, NoTls};
use serde_json::{Number, Value};
use url::Url;
use uuid::Uuid;

use super::{classify_message, Driver, ResultSet, Stage};
use crate::config::Config;
use crate::error::{CliError, AUTH_FAILED, INVALID_ARGS, QUERY_DENIED, QUERY_SYNTAX};

/// PostgreSQL 驱动。
///
/// `Client` 在 Drop 时关闭 socket；放进 Option 便于显式 close。
#[derive(Default)]
pub struct PostgresDriver {
    client: Option<Client>,
}

impl Driver for PostgresDriver {
    fn open(&mut self, cfg: &Config) -> Result<(), CliError> {
        let url = pg_url(cfg)?;
        // NoTls 表示不使用 TLS；sslmode 已通过 URL 参数设置为 prefer。
        let mut client =
            Client::connect(&url, NoTls).map_err(|e| classify_postgres(&e, Stage::Open))?;

        // 会话级加固（尽力而为）：只读事务 + 服务端语句超时。
        // 默认只读；传 --allow-ops dml/ddl 等写类别后不再设置会话只读。
        if cfg.read_only {
            let _ = client.batch_execute("SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY");
        }
        let _ = client.batch_execute(&format!("SET statement_timeout = {}", cfg.timeout * 1000));

        self.client = Some(client);
        Ok(())
    }

    fn exec(&mut self, query: &str, max_rows: usize) -> Result<ResultSet, CliError> {
        let client = self
            .client
            .as_mut()
            .ok_or_else(|| CliError::internal("postgres connection is not open"))?;

        // 先 prepare，而不是直接 query：这样即使结果 0 行，也能从 Statement 拿到列信息。
        let stmt = client
            .prepare(query)
            .map_err(|e| classify_postgres(&e, Stage::Exec))?;

        // `cols` 借用 stmt 内部的列描述；Column 没有实现 Clone，所以不能 to_vec()。
        let cols = stmt.columns();
        let columns: Vec<String> = cols.iter().map(|c| c.name().to_string()).collect();

        // `&[]` 表示没有绑定参数。
        let rows = client
            .query(&stmt, &[])
            .map_err(|e| classify_postgres(&e, Stage::Exec))?;

        // rows 已全部在内存中，这里按上限保留，多出来的只标记 truncated。
        let truncated = rows.len() > max_rows;

        let mut out_rows: Vec<Vec<Value>> = Vec::new();
        for row in rows.iter().take(max_rows) {
            let values = cols
                .iter()
                .enumerate()
                .map(|(i, col)| pg_value(row, i, col.type_()))
                .collect();
            out_rows.push(values);
        }

        Ok(ResultSet {
            columns,
            row_count: out_rows.len(),
            rows: out_rows,
            truncated,
            raw: None,
            elapsed_ms: 0,
        })
    }

    fn close(&mut self) {
        self.client = None;
    }
}

/// 构建 PostgreSQL 连接 URL。
///
/// 使用 url crate 而不是手拼字符串，用户名/密码中的特殊字符会自动百分号编码。
fn pg_url(cfg: &Config) -> Result<String, CliError> {
    let mut url =
        Url::parse("postgres://localhost").map_err(|e| CliError::internal(e.to_string()))?;
    url.set_host(Some(&cfg.host)).map_err(|e| {
        CliError::new(
            INVALID_ARGS,
            format!("invalid --host: {e}"),
            "检查 --host 是否正确",
        )
    })?;
    url.set_port(Some(cfg.port))
        .map_err(|_| CliError::new(INVALID_ARGS, "invalid --port", "检查 --port 是否正确"))?;

    if !cfg.user.is_empty() || !cfg.password.is_empty() {
        url.set_username(&cfg.user)
            .map_err(|_| CliError::new(INVALID_ARGS, "invalid --user", "检查 --user 是否正确"))?;
        if cfg.password.is_empty() {
            // `let _ =` 表示故意忽略返回值。
            let _ = url.set_password(None);
        } else {
            url.set_password(Some(&cfg.password))
                .map_err(|_| CliError::new(INVALID_ARGS, "invalid --pwd", "检查 --pwd 是否正确"))?;
        }
    }

    if !cfg.database.is_empty() {
        url.set_path(&format!("/{}", cfg.database));
    }

    // 用一个局部作用域限制 qp 的可变借用，之后才能调用 url.to_string()。
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("sslmode", "prefer");
        qp.append_pair("connect_timeout", &cfg.timeout.to_string());
        qp.append_pair("application_name", "dbcli");
    }
    Ok(url.to_string())
}

/// PostgreSQL 错误码（SQLSTATE）映射。
fn classify_postgres(err: &postgres::Error, stage: Stage) -> CliError {
    // err.code() 返回 Option<&SqlState>，只有服务器返回错误时才有值。
    if let Some(code) = err.code() {
        match code.code() {
            "28P01" | "28000" => {
                return CliError::new(AUTH_FAILED, err.to_string(), "检查 --user/--pwd 是否正确")
            }
            "3D000" => {
                return CliError::new(INVALID_ARGS, err.to_string(), "检查 --database 是否存在")
            }
            "42601" | "42P01" | "42703" | "42883" | "22P02" => {
                return CliError::new(
                    QUERY_SYNTAX,
                    err.to_string(),
                    "检查 --query 的 SQL 语法与表/列名",
                )
            }
            "42501" => {
                return CliError::new(
                    QUERY_DENIED,
                    err.to_string(),
                    "当前账号没有执行该语句的权限",
                )
            }
            _ => {}
        }
    }
    classify_message(&err.to_string(), stage)
}

/// 泛型读取：把某一列按 T 解码，类型不匹配或为 NULL 时返回 None。
///
/// `where T: for<'a> FromSql<'a>` 是高级 trait bound：
/// 表示“T 对任意生命周期 'a 都实现了 FromSql”，这样 postgres 才能安全解码。
fn get_opt<T>(row: &postgres::Row, i: usize) -> Option<T>
where
    T: for<'a> FromSql<'a>,
{
    // try_get 不会 panic；ok() 丢掉类型错误；flatten() 把 Option<Option<T>> 压平。
    row.try_get::<usize, Option<T>>(i).ok().flatten()
}

fn number_i64(v: Option<i64>) -> Value {
    v.map(|n| Value::Number(Number::from(n)))
        .unwrap_or(Value::Null)
}

fn number_u32(v: Option<u32>) -> Value {
    v.map(|n| Value::Number(Number::from(n)))
        .unwrap_or(Value::Null)
}

fn number_f64(v: Option<f64>) -> Value {
    // and_then：如果前面是 Some(f)，再尝试 Number::from_f64；
    // 任意一步失败都得到 None，最后 unwrap_or 成 null。
    v.and_then(Number::from_f64)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn text(v: Option<String>) -> Value {
    v.map(Value::String).unwrap_or(Value::Null)
}

/// 按 PostgreSQL 列类型解码成 JSON。
///
/// postgres_types::Type 不是枚举，而是一个带关联常量的结构体，
/// 所以这里只能用 if 比较，不能写 match。
fn pg_value(row: &postgres::Row, i: usize, ty: &Type) -> Value {
    if ty == &Type::BOOL {
        return get_opt::<bool>(row, i)
            .map(Value::Bool)
            .unwrap_or(Value::Null);
    }
    if ty == &Type::INT2 {
        return number_i64(get_opt::<i16>(row, i).map(i64::from));
    }
    if ty == &Type::INT4 {
        return number_i64(get_opt::<i32>(row, i).map(i64::from));
    }
    if ty == &Type::INT8 {
        return number_i64(get_opt::<i64>(row, i));
    }
    if ty == &Type::OID {
        return number_u32(get_opt::<u32>(row, i));
    }
    if ty == &Type::FLOAT4 {
        return number_f64(get_opt::<f32>(row, i).map(f64::from));
    }
    if ty == &Type::FLOAT8 {
        return number_f64(get_opt::<f64>(row, i));
    }
    if ty == &Type::NUMERIC {
        // NUMERIC 没有内置的通用 Rust 类型，这里用自定义 PgNumeric 解析成字符串，
        // 保证精度不丢失（JSON number 用 f64 会丢精度）。
        return get_opt::<PgNumeric>(row, i)
            .map(|d| Value::String(d.0))
            .unwrap_or(Value::Null);
    }
    if ty == &Type::JSON || ty == &Type::JSONB {
        return get_opt::<serde_json::Value>(row, i).unwrap_or(Value::Null);
    }
    if ty == &Type::BYTEA {
        return get_opt::<Vec<u8>>(row, i)
            .map(|b| Value::String(String::from_utf8_lossy(&b).into_owned()))
            .unwrap_or(Value::Null);
    }
    if ty == &Type::DATE {
        return get_opt::<NaiveDate>(row, i)
            .map(|d| Value::String(d.format("%Y-%m-%d").to_string()))
            .unwrap_or(Value::Null);
    }
    if ty == &Type::TIME {
        return get_opt::<NaiveTime>(row, i)
            .map(|t| Value::String(t.format("%H:%M:%S").to_string()))
            .unwrap_or(Value::Null);
    }
    if ty == &Type::TIMESTAMP {
        return get_opt::<NaiveDateTime>(row, i)
            .map(|t| Value::String(t.format("%Y-%m-%d %H:%M:%S").to_string()))
            .unwrap_or(Value::Null);
    }
    if ty == &Type::TIMESTAMPTZ {
        return get_opt::<DateTime<Utc>>(row, i)
            .map(|t| Value::String(t.format("%Y-%m-%d %H:%M:%S").to_string()))
            .unwrap_or(Value::Null);
    }
    if ty == &Type::UUID {
        return get_opt::<Uuid>(row, i)
            .map(|u| Value::String(u.to_string()))
            .unwrap_or(Value::Null);
    }
    if ty == &Type::TEXT
        || ty == &Type::VARCHAR
        || ty == &Type::BPCHAR
        || ty == &Type::CHAR
        || ty == &Type::NAME
        || ty == &Type::UNKNOWN
    {
        return text(get_opt::<String>(row, i));
    }

    // 少见类型的兜底：依次尝试 String / 整数 / 浮点 / bool。
    if let Some(s) = get_opt::<String>(row, i) {
        return Value::String(s);
    }
    if let Some(n) = get_opt::<i64>(row, i) {
        return Value::Number(Number::from(n));
    }
    if let Some(n) = get_opt::<f64>(row, i) {
        return number_f64(Some(n));
    }
    if let Some(b) = get_opt::<bool>(row, i) {
        return Value::Bool(b);
    }
    Value::Null
}

/// NUMERIC 的新类型（newtype）包装。
///
/// `struct PgNumeric(String)` 只包一个 String，用来“借用”标准库/第三方 trait：
/// 我们自己实现 FromSql，从而让 postgres 能把 NUMERIC 解码成这个类型。
struct PgNumeric(String);

impl<'a> FromSql<'a> for PgNumeric {
    fn from_sql(
        _ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        // `?` 会把 parse_numeric 的错误向上传递。
        Ok(PgNumeric(parse_numeric(raw)?))
    }

    // accepts 告诉 postgres：这个类型只接受 NUMERIC 列。
    fn accepts(ty: &Type) -> bool {
        ty == &Type::NUMERIC
    }
}

/// 解析 PostgreSQL NUMERIC 的二进制格式（见协议文档）。
///
/// 布局：ndigits(i16) weight(i16) sign(u16) dscale(i16) + ndigits 个 i16（base 10000）。
fn parse_numeric(raw: &[u8]) -> Result<String, Box<dyn std::error::Error + Sync + Send>> {
    if raw.len() < 8 {
        return Err("numeric value too short".into());
    }
    // from_be_bytes 读取大端序字节；`as i32` 扩展成更大整数便于运算。
    let ndigits = i16::from_be_bytes([raw[0], raw[1]]) as i32;
    let weight = i16::from_be_bytes([raw[2], raw[3]]) as i32;
    let sign = u16::from_be_bytes([raw[4], raw[5]]);
    let dscale = i16::from_be_bytes([raw[6], raw[7]]) as i32;

    // 特殊值。
    match sign {
        0xC000 => return Ok("NaN".to_string()),
        0xD000 => return Ok("Infinity".to_string()),
        0xF000 => return Ok("-Infinity".to_string()),
        _ => {}
    }

    let mut groups = Vec::new();
    for i in 0..ndigits.max(0) as usize {
        let off = 8 + i * 2;
        if off + 2 > raw.len() {
            return Err("truncated numeric value".into());
        }
        groups.push(i16::from_be_bytes([raw[off], raw[off + 1]]) as i32);
    }

    let negative = sign == 0x4000;
    let int_groups = if weight >= 0 { weight + 1 } else { 0 };
    let frac_groups = (dscale.max(0) + 3) / 4;

    // 整数部分：第一组不补零，后续每组固定 4 位。
    let mut int_part = String::new();
    for g in 0..int_groups {
        let d = groups.get(g as usize).copied().unwrap_or(0);
        if g == 0 {
            int_part.push_str(&d.to_string());
        } else {
            int_part.push_str(&format!("{d:04}"));
        }
    }
    if int_part.is_empty() {
        int_part.push('0');
    }

    // 小数部分：每组固定 4 位，最后按 dscale 截断。
    let mut frac_part = String::new();
    for g in 0..frac_groups {
        let idx = weight + g + 1;
        let d = if idx >= 0 {
            groups.get(idx as usize).copied().unwrap_or(0)
        } else {
            0
        };
        frac_part.push_str(&format!("{d:04}"));
    }
    frac_part.truncate(dscale.max(0) as usize);

    let mut out = String::new();
    if negative {
        out.push('-');
    }
    out.push_str(&int_part);
    if !frac_part.is_empty() {
        out.push('.');
        out.push_str(&frac_part);
    }
    Ok(out)
}
