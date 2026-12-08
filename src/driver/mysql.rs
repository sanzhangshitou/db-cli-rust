//! MySQL 驱动（mysql crate）。
//!
//! 核心流程：构建连接参数 → 建连 → 执行只读会话加固 → 执行查询 → 把行转成 JSON。

use std::time::Duration;

use mysql::prelude::*;
use mysql::{OptsBuilder, Value as MyValue};
use serde_json::{Number, Value};

use super::{classify_io, classify_message, Driver, ResultSet, Stage};
use crate::config::Config;
use crate::error::{CliError, AUTH_FAILED, INTERNAL, INVALID_ARGS, QUERY_DENIED, QUERY_SYNTAX};

/// MySQL 驱动。
///
/// `mysql::Conn` 的 Drop 会自动关闭连接；放进 Option 便于 `close()` 提前释放。
#[derive(Default)]
pub struct MySQLDriver {
    conn: Option<mysql::Conn>,
}

impl Driver for MySQLDriver {
    fn open(&mut self, cfg: &Config) -> Result<(), CliError> {
        let dur = Duration::from_secs(cfg.timeout);

        // OptsBuilder 是“建造者模式”：每个方法都接收 mut self 并返回 Self，
        // 所以可以链式调用。
        let opts = OptsBuilder::new()
            .ip_or_hostname(Some(cfg.host.clone()))
            .tcp_port(cfg.port)
            .user(Some(cfg.user.clone()))
            .pass(Some(cfg.password.clone()))
            .db_name(if cfg.database.is_empty() {
                None
            } else {
                Some(cfg.database.clone())
            })
            .tcp_connect_timeout(Some(dur))
            .read_timeout(Some(dur))
            .write_timeout(Some(dur));

        // map_err 把 mysql::Error 转成 CliError；`?` 失败即返回。
        let mut conn = mysql::Conn::new(opts).map_err(|e| classify_mysql(&e, Stage::Open))?;

        // 会话级加固：只读事务、服务端行数上限、服务端执行时间上限。
        // 默认只读；传 --allow-ops dml/ddl 等写类别后不再设置会话只读。
        // 某些版本/分支（如 MariaDB）可能不认识 MAX_EXECUTION_TIME，
        // 这里用 `let _ =` 忽略错误，作为 best-effort 第二道防线。
        let mut stmts = Vec::with_capacity(3);
        if cfg.read_only {
            stmts.push("SET SESSION TRANSACTION READ ONLY".to_string());
        }
        stmts.push(format!(
            "SET SESSION sql_select_limit = {}",
            cfg.max_rows + 1
        ));
        stmts.push(format!(
            "SET SESSION MAX_EXECUTION_TIME = {}",
            cfg.timeout * 1000
        ));
        for stmt in stmts {
            let _ = conn.query_drop(stmt);
        }

        self.conn = Some(conn);
        Ok(())
    }

    fn exec(&mut self, query: &str, max_rows: usize) -> Result<ResultSet, CliError> {
        // as_mut + ok_or_else：Option<Conn> -> Result<&mut Conn, CliError>
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| CliError::internal("mysql connection is not open"))?;

        // query_iter 返回可迭代的结果集；先拿到列元数据。
        let result = conn
            .query_iter(query)
            .map_err(|e| classify_mysql(&e, Stage::Exec))?;

        // columns() 返回 SetColumns，实现了 AsRef<[Column]>。
        // name_str() 返回 Cow<str>，into_owned() 转成 String。
        let columns: Vec<String> = result
            .columns()
            .as_ref()
            .iter()
            .map(|c| c.name_str().into_owned())
            .collect();

        let mut rows: Vec<Vec<Value>> = Vec::new();
        let mut truncated = false;

        // for row in result：按值消费迭代器，每项是 Result<Row, Error>。
        for row in result {
            let row = row.map_err(|e| classify_mysql(&e, Stage::Exec))?;
            if rows.len() >= max_rows {
                truncated = true;
                break;
            }
            // row.as_ref(i) 返回 Option<&Value>，避免复制值。
            let values = (0..row.len()).map(|i| mysql_value(row.as_ref(i))).collect();
            rows.push(values);
        }

        Ok(ResultSet {
            columns,
            row_count: rows.len(),
            rows,
            truncated,
            raw: None,
            elapsed_ms: 0,
        })
    }

    fn close(&mut self) {
        self.conn = None;
    }
}

/// MySQL 错误码映射。
fn classify_mysql(err: &mysql::Error, stage: Stage) -> CliError {
    match err {
        mysql::Error::MySqlError(me) => match me.code {
            // 认证/权限相关错误码。
            1045 | 1044 | 1698 | 1251 => CliError::new(
                AUTH_FAILED,
                me.message.clone(),
                "检查 --user/--pwd 是否正确，以及账号是否允许从当前主机登录",
            ),
            1049 => CliError::new(INVALID_ARGS, me.message.clone(), "检查 --database 是否存在"),
            // 语法错误 / 表或列不存在。
            1064 | 1146 | 1054 | 1065 => CliError::new(
                QUERY_SYNTAX,
                me.message.clone(),
                "检查 --query 的 SQL 语法与表/列名",
            ),
            1142 | 1227 => CliError::new(
                QUERY_DENIED,
                me.message.clone(),
                "当前账号没有执行该语句的权限",
            ),
            _ => CliError::new(INTERNAL, me.message.clone(), ""),
        },
        // 标准库 IO 错误：能用 ErrorKind 判断就不依赖字符串。
        mysql::Error::IoError(io) => classify_io(io, stage),
        other => classify_message(&other.to_string(), stage),
    }
}

/// MySQL 动态值 → JSON。
///
/// Value 是枚举，match 必须穷尽所有分支。
/// `&MyValue` 里的整数需要 `*i` 解引用后复制出来。
fn mysql_value(v: Option<&MyValue>) -> Value {
    match v {
        None | Some(MyValue::NULL) => Value::Null,
        Some(MyValue::Bytes(b)) => Value::String(String::from_utf8_lossy(b).into_owned()),
        Some(MyValue::Int(i)) => Value::Number(Number::from(*i)),
        Some(MyValue::UInt(u)) => Value::Number(Number::from(*u)),
        Some(MyValue::Float(f)) => f64_json(*f as f64),
        Some(MyValue::Double(f)) => f64_json(*f),
        // Date 的字段：年、月、日、时、分、秒、微秒。
        Some(MyValue::Date(y, mo, d, h, mi, s, us)) => {
            Value::String(format_date(*y, *mo, *d, *h, *mi, *s, *us))
        }
        // Time 的字段：是否负数、天数、时、分、秒、微秒。
        Some(MyValue::Time(neg, days, h, mi, s, us)) => {
            Value::String(format_time(*neg, *days, *h, *mi, *s, *us))
        }
    }
}

fn f64_json(f: f64) -> Value {
    // JSON 不支持 NaN / Infinity，from_f64 返回 None 时转为 null。
    Number::from_f64(f)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

// `{:04}` 表示宽度 4、左侧补 0；`{:02}` 同理。
fn format_date(y: u16, mo: u8, d: u8, h: u8, mi: u8, s: u8, us: u32) -> String {
    if us == 0 {
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
    } else {
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{us:06}")
    }
}

fn format_time(neg: bool, days: u32, h: u8, mi: u8, s: u8, us: u32) -> String {
    // MySQL TIME 可以超过 24 小时，所以把天数折算成小时。
    let hours = days * 24 + h as u32;
    let sign = if neg { "-" } else { "" };
    if us == 0 {
        format!("{sign}{hours:02}:{mi:02}:{s:02}")
    } else {
        format!("{sign}{hours:02}:{mi:02}:{s:02}.{us:06}")
    }
}
