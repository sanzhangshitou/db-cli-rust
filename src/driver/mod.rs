//! 数据库驱动抽象层。
//!
//! 四个 `pub mod` 分别实现 MySQL / PostgreSQL / Redis / SQLite。
//! 上层 cmd 只依赖本文件的 `Driver` trait，不关心具体数据库库 API。
//!
//! Rust 的 trait 类似其他语言的接口：定义一组方法签名，由具体类型实现。
//! `Box<dyn Driver>` 是 trait object（运行时多态），可以存放任意实现了 Driver 的类型。

pub mod mysql;
pub mod postgres;
pub mod redis;
pub mod sqlite;

use std::any::Any;
use std::io::ErrorKind;
use std::panic::{catch_unwind, AssertUnwindSafe};

use serde_json::Value;

use crate::config::Config;
use crate::error::{CliError, CONN_REFUSED, CONN_TIMEOUT, INTERNAL, QUERY_TIMEOUT};

/// 所有驱动共享的查询结果。
///
/// - SQL 类使用 `columns` / `rows` / `row_count` / `truncated`
/// - Redis 使用 `raw` 保存原始结果
#[derive(Debug, Default)]
pub struct ResultSet {
    pub columns: Vec<String>,
    // Vec<Vec<Value>>：行列表，每行是若干 JSON 值。
    pub rows: Vec<Vec<Value>>,
    pub row_count: usize,
    pub truncated: bool,
    // Option<Value>：Redis 可能有结果，也可能没有。
    pub raw: Option<Value>,
    pub elapsed_ms: u64,
}

/// 出错阶段：建连阶段还是执行阶段。
///
/// `Copy` 让枚举可以按值复制（像整数一样），避免借用麻烦。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Open,
    Exec,
}

/// 驱动统一接口。
///
/// - `&mut self`：方法需要修改自身状态（连接、句柄），但不取得所有权；
/// - `&Config`：只读借用配置；
/// - `Result<T, CliError>`：成功返回值或结构化错误。
pub trait Driver {
    fn open(&mut self, cfg: &Config) -> Result<(), CliError>;
    fn exec(&mut self, query: &str, max_rows: usize) -> Result<ResultSet, CliError>;
    /// 显式释放连接。实现必须可重复调用（幂等）。
    fn close(&mut self);
}

/// 工厂函数：根据字符串创建对应驱动。
///
/// 返回 `Box<dyn Driver>`：把具体类型装进堆上的 trait object，
/// 这样调用方不需要知道是 MySQL 还是 SQLite。
pub fn create(db_type: &str) -> Result<Box<dyn Driver>, CliError> {
    match db_type {
        // Box::new(...) 在堆上分配，并自动转换成 Box<dyn Driver>。
        "mysql" => Ok(Box::new(mysql::MySQLDriver::default())),
        "pgsql" => Ok(Box::new(postgres::PostgresDriver::default())),
        "redis" => Ok(Box::new(redis::RedisDriver::default())),
        "sqlite" => Ok(Box::new(sqlite::SQLiteDriver::default())),
        _ => Err(CliError::invalid_args(format!(
            "unsupported type {db_type:?}"
        ))),
    }
}

/// 建连 panic 保护。
///
/// `catch_unwind` 捕获 panic，返回 `Result<返回值, panic 负载>`。
/// 闭包需要满足 `UnwindSafe`，而 `&mut dyn Driver` 默认不满足，
/// 所以用 `AssertUnwindSafe` 明确告诉编译器“我知道风险，仍要捕获”。
pub fn open_guarded(d: &mut dyn Driver, cfg: &Config) -> Result<(), CliError> {
    match catch_unwind(AssertUnwindSafe(|| d.open(cfg))) {
        Ok(result) => result,
        // payload 是 Box<dyn Any + Send>，as_ref() 转成 &(dyn Any + Send)。
        Err(payload) => Err(panic_error(payload.as_ref())),
    }
}

/// 执行 panic 保护。连接在栈展开时会由 Drop 自动关闭（RAII）。
pub fn exec_guarded(
    d: &mut dyn Driver,
    query: &str,
    max_rows: usize,
) -> Result<ResultSet, CliError> {
    match catch_unwind(AssertUnwindSafe(|| d.exec(query, max_rows))) {
        Ok(result) => result,
        Err(payload) => Err(panic_error(payload.as_ref())),
    }
}

/// 把 panic 负载转换成统一 INTERNAL 错误。
pub fn panic_error(payload: &(dyn Any + Send)) -> CliError {
    CliError::new(
        INTERNAL,
        format!("driver panic: {}", CliError::panic_message(payload)),
        "内部错误；请重试，若持续出现请反馈",
    )
}

/// 根据错误文本做“尽力而为”的错误码映射。
///
/// 不同数据库驱动的错误类型各异，统一转成字符串后再匹配关键字，
/// 比逐个匹配错误枚举更简单。
pub fn classify_message(msg: &str, stage: Stage) -> CliError {
    let lower = msg.to_lowercase();

    if lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("i/o timeout")
        || lower.contains("would block")
    {
        // match 表达式作为 return 的值。
        return match stage {
            Stage::Open => CliError::new(
                CONN_TIMEOUT,
                msg,
                "检查 --host/--port 网络是否可达，或增大 --timeout",
            ),
            Stage::Exec => CliError::new(QUERY_TIMEOUT, msg, "增大 --timeout 或优化查询"),
        };
    }

    if lower.contains("connection refused")
        || lower.contains("actively refused")
        || lower.contains("no connection could be made")
        || lower.contains("connection reset")
        || lower.contains("broken pipe")
        || lower.contains("could not connect")
        || lower.contains("failed to connect")
        || lower.contains("error connecting")
        || lower.contains("connection closed")
        || lower.contains("server closed")
        || msg.contains("积极拒绝")
    {
        return CliError::new(
            CONN_REFUSED,
            msg,
            "检查 --host/--port 是否正确，数据库是否已启动",
        );
    }

    if lower.contains("no such host")
        || lower.contains("name or service not known")
        || lower.contains("dns")
    {
        return CliError::new(CONN_REFUSED, msg, "检查 --host 是否正确（域名解析失败）");
    }

    match stage {
        Stage::Open => CliError::new(
            CONN_REFUSED,
            msg,
            "检查 --host/--port 是否正确，数据库是否已启动",
        ),
        Stage::Exec => CliError::new(INTERNAL, msg, ""),
    }
}

/// 基于标准库 io::ErrorKind 的映射，比匹配字符串更可靠。
pub fn classify_io(err: &std::io::Error, stage: Stage) -> CliError {
    match err.kind() {
        ErrorKind::ConnectionRefused => CliError::new(
            CONN_REFUSED,
            err.to_string(),
            "检查 --host/--port 是否正确，数据库是否已启动",
        ),
        ErrorKind::TimedOut | ErrorKind::WouldBlock => match stage {
            Stage::Open => CliError::new(
                CONN_TIMEOUT,
                err.to_string(),
                "检查 --host/--port 网络是否可达，或增大 --timeout",
            ),
            Stage::Exec => {
                CliError::new(QUERY_TIMEOUT, err.to_string(), "增大 --timeout 或优化查询")
            }
        },
        // 其他错误回退到文本匹配。
        _ => classify_message(&err.to_string(), stage),
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // 一个只用于测试的驱动：exec 永远 panic，用来验证 panic 保护。
    struct PanicDriver;

    impl Driver for PanicDriver {
        fn open(&mut self, _cfg: &Config) -> Result<(), CliError> {
            Ok(())
        }
        fn exec(&mut self, _query: &str, _max_rows: usize) -> Result<ResultSet, CliError> {
            panic!("boom")
        }
        fn close(&mut self) {}
    }

    #[test]
    fn exec_panic_becomes_internal() {
        let mut d = PanicDriver;
        // unwrap_err()：我们期望这里返回 Err。
        let err = exec_guarded(&mut d, "select 1", 10).unwrap_err();
        assert_eq!(err.code, INTERNAL);
        assert!(
            err.message.contains("driver panic: boom"),
            "{}",
            err.message
        );
    }

    #[test]
    fn classify_transport_errors() {
        let refused = classify_message("dial tcp 127.0.0.1:1: Connection refused", Stage::Open);
        assert_eq!(refused.code, CONN_REFUSED);

        let timeout = classify_message("i/o timeout", Stage::Exec);
        assert_eq!(timeout.code, QUERY_TIMEOUT);
    }
}
