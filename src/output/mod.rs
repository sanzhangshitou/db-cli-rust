//! 输出层：把查询结果序列化成 JSON 或表格。
//!
//! `Serialize` 派生宏会根据字段名生成 JSON 键；
//! `#[serde(rename = "type")]` 是因为 `type` 是 Rust 关键字，字段只能叫 db_type。

pub mod table;

use std::io::Write;

use serde::Serialize;
use serde_json::Value;

use crate::driver::ResultSet;
use crate::error::CliError;

/// SQL 成功响应。
///
/// 结构体只借用 ResultSet 的数据（`&'a [String]` 等），
/// 序列化时不需要把整批结果再复制一遍。
#[derive(Serialize)]
struct SqlSuccess<'a> {
    ok: bool,
    #[serde(rename = "type")]
    db_type: &'a str,
    columns: &'a [String],
    rows: &'a [Vec<Value>],
    row_count: usize,
    truncated: bool,
    elapsed_ms: u64,
}

/// Redis 成功响应：结果形态异构，统一放在 result 字段。
#[derive(Serialize)]
struct RedisSuccess<'a> {
    ok: bool,
    #[serde(rename = "type")]
    db_type: &'a str,
    result: &'a Value,
    truncated: bool,
    elapsed_ms: u64,
}

/// 按 format 选择 JSON 或表格输出。
///
/// `&mut dyn Write` 是 trait object，测试时可传 Vec<u8>，生产时传 stdout。
pub fn write_success(
    w: &mut dyn Write,
    db_type: &str,
    res: &ResultSet,
    format: &str,
) -> std::io::Result<()> {
    if format == "table" {
        // 提前 return，避免继续走 JSON 分支。
        return table::write(w, db_type, res);
    }
    if db_type == "redis" {
        // `res.raw` 是 Option<&Value>，unwrap_or 需要一个兜底引用。
        // Value::Null 是临时值，先绑定到局部变量，保证引用生命周期足够长。
        let null = Value::Null;
        let doc = RedisSuccess {
            ok: true,
            db_type,
            result: res.raw.as_ref().unwrap_or(&null),
            truncated: res.truncated,
            elapsed_ms: res.elapsed_ms,
        };
        return write_json(w, &doc);
    }
    let doc = SqlSuccess {
        ok: true,
        db_type,
        columns: &res.columns,
        rows: &res.rows,
        row_count: res.row_count,
        truncated: res.truncated,
        elapsed_ms: res.elapsed_ms,
    };
    write_json(w, &doc)
}

/// 泛型函数：`impl Serialize` 表示“任何可序列化的类型”。
/// `&mut *w` 是对 trait object 的重新借用，避免把 w 本身移动走。
fn write_json(w: &mut dyn Write, value: &impl Serialize) -> std::io::Result<()> {
    serde_json::to_writer(&mut *w, value)?;
    writeln!(w)
}

/// 错误响应复用 error 模块的序列化逻辑。
pub fn write_failure(w: &mut dyn Write, e: &CliError) -> std::io::Result<()> {
    crate::error::write_error(w, e)
}
