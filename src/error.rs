//! 统一错误模型。
//!
//! Rust 用 `Result<T, E>` 表示可能失败的操作，用 `Option<T>` 表示可能不存在的值。
//! 本模块定义 `CliError`，它会被序列化为 `{"code": "...", "message": "...", ...}`。

use std::any::Any;
use std::io::Write;

use serde::Serialize;

// `&str` 是字符串切片（借用），`&'static str` 表示生命周期为整个程序的字符串常量。
// 错误码都是编译期常量，因此用 &'static str 避免运行时分配。
pub const INVALID_ARGS: &str = "INVALID_ARGS";
pub const CONN_REFUSED: &str = "CONN_REFUSED";
pub const CONN_TIMEOUT: &str = "CONN_TIMEOUT";
pub const AUTH_FAILED: &str = "AUTH_FAILED";
pub const QUERY_SYNTAX: &str = "QUERY_SYNTAX";
pub const QUERY_DENIED: &str = "QUERY_DENIED";
pub const QUERY_TIMEOUT: &str = "QUERY_TIMEOUT";
#[allow(dead_code)]
pub const ROW_LIMIT: &str = "ROW_LIMIT";
pub const INTERNAL: &str = "INTERNAL";

/// 结构化错误。
///
/// - `code`：静态错误码，不需要堆分配。
/// - `message` / `suggestion`：需要动态拼接，使用拥有所有权的 `String`。
/// - `manual_sql`：`Option<String>` 表示“可能有、也可能没有”，没有时 JSON 中省略。
#[derive(Debug, Clone)]
pub struct CliError {
    pub code: &'static str,
    pub message: String,
    pub suggestion: String,
    pub manual_sql: Option<String>,
}

// `impl CliError { ... }` 为类型添加方法（类似其他语言的成员函数）。
impl CliError {
    /// `impl Into<String>` 是泛型参数：只要传入值能转成 String 都可以，
    /// 例如 `&str`、`String`。这样调用方不必手动 `.to_string()`。
    pub fn new(
        code: &'static str,
        message: impl Into<String>,
        suggestion: impl Into<String>,
    ) -> Self {
        // `Self` 指当前类型 CliError。
        // `message.into()` 完成 `&str -> String` 或 `String -> String` 的转换。
        Self {
            code,
            message: message.into(),
            suggestion: suggestion.into(),
            manual_sql: None,
        }
    }

    pub fn invalid_args(message: impl Into<String>) -> Self {
        Self::new(INVALID_ARGS, message, "运行 dbcli --help 查看参数用法")
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(INTERNAL, message, "")
    }

    pub fn denied(message: impl Into<String>, manual_sql: &str) -> Self {
        // `mut` 表示这个局部变量可以被修改。
        let mut e = Self::new(
            QUERY_DENIED,
            message,
            "默认只读，已阻止未放行的操作；确需执行请显式传 --allow-ops <类别>（dql,dml,ddl,dcl,tcl,utility 或 all），或将 error.manual_sql 交给用户手动执行",
        );
        // `Some(...)` 把 String 包进 Option，表示“有值”。
        e.manual_sql = Some(manual_sql.to_string());
        // 函数最后一个表达式就是返回值，无需 `return`。
        e
    }

    /// 从 `catch_unwind` 捕获到的 panic 负载中提取可读消息。
    ///
    /// `&(dyn Any + Send)` 是 trait object：Any 允许运行时判断具体类型，
    /// Send 表示可以跨线程传递。`downcast_ref::<T>()` 尝试把 Any 转成具体类型，
    /// 成功返回 Some(&T)，失败返回 None。
    pub fn panic_message(payload: &(dyn Any + Send)) -> String {
        if let Some(s) = payload.downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = payload.downcast_ref::<String>() {
            s.clone() // clone() 复制一份 String，原值仍可用
        } else {
            "unknown panic".to_string()
        }
    }
}

// serde 的 Serialize 派生宏会自动生成“把结构体转 JSON”的代码。
// `'a` 是生命周期参数：ErrorBody 不拥有字符串，只是借用外部 String，
// 这样序列化时不需要额外复制。
#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    message: &'a str,
    suggestion: &'a str,
    // 当 Option 为 None 时跳过该字段，不输出 "manual_sql": null。
    #[serde(skip_serializing_if = "Option::is_none")]
    manual_sql: Option<&'a str>,
}

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    ok: bool,
    error: ErrorBody<'a>,
}

/// 把错误写成一行 JSON。
///
/// `&mut dyn Write` 表示“任何支持写入的对象”，如 stdout、Vec<u8>、文件。
/// 用 trait object 让测试可以传入内存缓冲区。
pub fn write_error(w: &mut dyn Write, e: &CliError) -> std::io::Result<()> {
    let env = ErrorEnvelope {
        ok: false,
        error: ErrorBody {
            code: e.code,
            message: &e.message, // &String 会自动解引用成 &str
            suggestion: &e.suggestion,
            // as_deref(): Option<String> -> Option<&str>，避免复制字符串
            manual_sql: e.manual_sql.as_deref(),
        },
    };

    // `?` 运算符：如果返回 Err，就直接把错误返回给调用方；
    // 成功则取出 Ok 里的值继续执行。
    serde_json::to_writer(&mut *w, &env)?;
    // writeln! 写入换行，并返回 io::Result
    writeln!(w)
}
