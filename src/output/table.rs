//! 人类可读的表格输出。
//!
//! 实现思路与 Go 的 text/tabwriter 类似：先计算每列最大宽度，再按宽度补空格。

use std::io::Write;

use serde_json::Value;

use crate::driver::ResultSet;

/// 根据数据库类型选择表格格式。
pub fn write(w: &mut dyn Write, db_type: &str, res: &ResultSet) -> std::io::Result<()> {
    if db_type == "redis" {
        write_redis(w, res)
    } else {
        write_sql(w, res)
    }
}

/// 把单个 JSON 值转成表格单元格文本。
fn cell(v: &Value) -> String {
    // match 借用 Value：Value::String(s) 中 s 是 &String。
    match v {
        Value::Null => "NULL".to_string(),
        Value::String(s) => s.clone(),
        // 其他类型（数字/布尔/数组/对象）直接序列化成 JSON 文本。
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn write_sql(w: &mut dyn Write, res: &ResultSet) -> std::io::Result<()> {
    // 非 SELECT 语句没有列，通常也没有行。
    if res.columns.is_empty() {
        if res.truncated {
            writeln!(w, "(truncated)")?;
        }
        return Ok(());
    }

    // 初始列宽 = 表头字符数。
    // chars().count() 按 Unicode 字符计数，避免中文列名宽度算错。
    let mut widths: Vec<usize> = res.columns.iter().map(|c| c.chars().count()).collect();

    // 遍历每个单元格，更新该列最大宽度。
    for row in &res.rows {
        for (i, v) in row.iter().enumerate() {
            let len = cell(v).chars().count();
            // get(i) 返回 Option，防止数据列数比表头多时越界。
            if i < widths.len() && len > widths[i] {
                widths[i] = len;
            }
        }
    }

    write_row(w, &res.columns, &widths)?;
    for row in &res.rows {
        // map(cell) 把每个 &Value 转成 String。
        let cells: Vec<String> = row.iter().map(cell).collect();
        write_row(w, &cells, &widths)?;
    }
    if res.truncated {
        writeln!(w, "(truncated)")?;
    }
    Ok(())
}

/// 输出一行：列之间用两个空格分隔，非最后一列按宽度左对齐。
fn write_row(w: &mut dyn Write, cells: &[String], widths: &[usize]) -> std::io::Result<()> {
    for (i, c) in cells.iter().enumerate() {
        if i > 0 {
            write!(w, "  ")?;
        }
        if i + 1 == cells.len() {
            // 最后一列不补空格，避免行尾多余空白。
            write!(w, "{c}")?;
        } else {
            // get(i).copied() 把 Option<&usize> 变成 Option<usize>；
            // unwrap_or(0) 兜底。
            // `{c:<width$}` 是动态宽度左对齐格式。
            let width = widths.get(i).copied().unwrap_or(0);
            write!(w, "{c:<width$}")?;
        }
    }
    writeln!(w)
}

/// Redis 结果：对象按 key/value 展示，数组每个元素一行，其余直接输出。
fn write_redis(w: &mut dyn Write, res: &ResultSet) -> std::io::Result<()> {
    // as_ref() 把 Option<Value> 借用成 Option<&Value>，不移动内部值。
    match res.raw.as_ref() {
        None | Some(Value::Null) => writeln!(w, "NULL"),
        Some(Value::Object(map)) => {
            // keys() 迭代 key，取最大字符宽度；max() 返回 Option。
            let width = map.keys().map(|k| k.chars().count()).max().unwrap_or(0);
            for (k, v) in map {
                writeln!(w, "{k:<width$}  {}", cell(v))?;
            }
            Ok(())
        }
        Some(Value::Array(items)) => {
            for item in items {
                writeln!(w, "{}", cell(item))?;
            }
            Ok(())
        }
        Some(other) => writeln!(w, "{}", cell(other)),
    }
}
