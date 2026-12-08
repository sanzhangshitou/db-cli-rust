//! SQLite 驱动（rusqlite，bundled 特性自带 C 版 SQLite）。
//!
//! SQLite 无网络连接，`--database` 就是数据库文件路径。

use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde_json::{Number, Value};

use super::{Driver, ResultSet};
use crate::config::Config;
use crate::error::{CliError, INTERNAL, INVALID_ARGS, QUERY_DENIED, QUERY_SYNTAX, QUERY_TIMEOUT};

/// SQLite 驱动。
///
/// `Option<Connection>`：连接先放在 Option 里，`close()` 可以把它置为 None；
/// Rust 在 Option 变为 None 时会自动 Drop 原来的 Connection（RAII 关闭文件句柄）。
///
/// `#[derive(Default)]` 提供全字段默认值，Option 默认 None。
#[derive(Default)]
pub struct SQLiteDriver {
    conn: Option<Connection>,
    timeout_secs: u64,
}

impl Driver for SQLiteDriver {
    fn open(&mut self, cfg: &Config) -> Result<(), CliError> {
        // `&self` / `&mut self` 是借用，不移动整个驱动对象。
        let path = cfg.database.trim();

        if path.is_empty() {
            return Err(CliError::new(
                INVALID_ARGS,
                "--database is required for sqlite",
                "使用 --database 指定 SQLite 数据库文件路径",
            ));
        }

        // 只读模式下不允许“打开不存在文件时自动创建空库”。
        if cfg.read_only && !path.starts_with("file:") && !Path::new(path).exists() {
            return Err(CliError::new(
                INVALID_ARGS,
                format!("sqlite database file {path:?} is not accessible: file not found"),
                "检查 --database 路径；只读模式不会创建新文件",
            ));
        }

        // OpenFlags 是 bitflags 类型，用 `|` 组合多个标志。
        let flags = if cfg.read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
        };

        // map_err 把底层错误转换成统一 CliError；
        // `?` 在 Err 时直接返回。
        let conn = Connection::open_with_flags(path, flags).map_err(classify_sqlite)?;
        conn.busy_timeout(Duration::from_secs(cfg.timeout))
            .map_err(classify_sqlite)?;
        if cfg.read_only {
            // PRAGMA 再兜一层：即使 SQL 绕过白名单，SQLite 也会拒绝写入。
            conn.execute_batch("PRAGMA query_only = ON;")
                .map_err(classify_sqlite)?;
        }

        self.conn = Some(conn);
        self.timeout_secs = cfg.timeout;
        Ok(())
    }

    fn exec(&mut self, query: &str, max_rows: usize) -> Result<ResultSet, CliError> {
        // as_mut() 借用 Option 内部值；ok_or_else 在 None 时构造错误；
        // `?` 取出 Connection 的 &mut 引用。
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| CliError::internal("sqlite connection is not open"))?;

        // 用 SQLite 的 progress handler 实现查询超时：
        // 每执行约 1000 条指令回调一次，返回 true 就中止查询。
        // `move` 让闭包取得 deadline 的所有权（闭包会被保存到连接里，必须 'static）。
        let deadline = Instant::now() + Duration::from_secs(self.timeout_secs);
        let _ = conn.progress_handler(1000, Some(move || Instant::now() >= deadline));

        // 这里用“立即调用的闭包”模拟 try/finally：
        // 内部返回 Result，外层无论如何都会清除 progress handler。
        let result = (|| -> Result<ResultSet, CliError> {
            let mut stmt = conn.prepare(query).map_err(classify_sqlite)?;
            // column_names() 返回迭代器，map 转成 String，collect 收集为 Vec。
            let columns: Vec<String> = stmt.column_names().map(|name| name.to_string()).collect();

            // `[]` 表示无绑定参数。
            let mut rows_iter = stmt.query([]).map_err(classify_sqlite)?;
            let mut rows: Vec<Vec<Value>> = Vec::new();
            let mut truncated = false;

            // while let：只要 next() 是 Some 就继续。
            while let Some(row) = rows_iter.next().map_err(classify_sqlite)? {
                // 已经收集到上限，但还有下一行 → 标记截断并停止。
                if rows.len() >= max_rows {
                    truncated = true;
                    break;
                }
                // with_capacity 预分配，减少扩容。
                let mut values = Vec::with_capacity(columns.len());
                for i in 0..columns.len() {
                    // get_ref 返回 ValueRef（借用行数据的枚举）。
                    let v = row.get_ref(i).map_err(classify_sqlite)?;
                    values.push(sqlite_value(v));
                }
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
        })();

        // 清除 handler，避免下次查询误用旧 deadline。
        // `None::<fn() -> bool>` 显式指定闭包类型，让泛型参数可推断。
        let _ = conn.progress_handler(0, None::<fn() -> bool>);
        result
    }

    fn close(&mut self) {
        // 置 None 会立即 Drop Connection，关闭文件句柄。
        self.conn = None;
    }
}

/// rusqlite 错误 → 统一错误码。
fn classify_sqlite(err: rusqlite::Error) -> CliError {
    // `match &err` 借用错误值，避免移动（后面还要用 err.to_string()）。
    match &err {
        rusqlite::Error::SqliteFailure(ffi, msg) => {
            // msg 是 Option<String>；clone 后作为错误文本，没有再回退到 Display。
            let text = msg.clone().unwrap_or_else(|| err.to_string());
            match ffi.code {
                ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => CliError::new(
                    QUERY_TIMEOUT,
                    text,
                    "数据库被其他连接占用，稍后重试或增大 --timeout",
                ),
                ErrorCode::ReadOnly => CliError::new(
                    QUERY_DENIED,
                    text,
                    "数据库处于只读状态；确需写入请传 --allow-ops dml 或 ddl",
                ),
                ErrorCode::CannotOpen | ErrorCode::NotADatabase => CliError::new(
                    INVALID_ARGS,
                    text,
                    "检查 --database 是否为有效的 SQLite 文件路径",
                ),
                ErrorCode::OperationInterrupted => {
                    CliError::new(QUERY_TIMEOUT, text, "增大 --timeout 或优化查询")
                }
                ErrorCode::Unknown => {
                    CliError::new(QUERY_SYNTAX, text, "检查 --query 的 SQL 语法与表/列名")
                }
                _ => CliError::new(INTERNAL, text, ""),
            }
        }
        _ => CliError::new(INTERNAL, err.to_string(), ""),
    }
}

/// SQLite 值 → JSON 值。
///
/// ValueRef<'_> 带生命周期参数，表示它借用 Row 内部的数据，
/// 因此必须在 Row 有效期内使用（这里立即转换成拥有所有权的 Value）。
fn sqlite_value(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Number(Number::from(i)),
        // Number::from_f64 对 NaN/Infinity 返回 None，用 unwrap_or 转成 null。
        ValueRef::Real(f) => Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        // Text/Blob 是 &[u8]，from_utf8_lossy 生成 Cow<str>，into_owned 取 String。
        ValueRef::Text(b) | ValueRef::Blob(b) => {
            Value::String(String::from_utf8_lossy(b).into_owned())
        }
    }
}
