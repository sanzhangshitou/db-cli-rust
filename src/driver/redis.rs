//! Redis 驱动（redis crate）。
//!
//! Redis 没有 SQL 结果集概念，返回值可能是字符串、整数、数组、nil，
//! 因此统一放进 `ResultSet.raw`，由 JSON 序列化层原样输出。

use std::time::Duration;

use redis::Value as RValue;
use serde_json::{Map, Number, Value};
use url::Url;

use super::{classify_message, Driver, ResultSet, Stage};
use crate::config::Config;
use crate::error::{
    CliError, AUTH_FAILED, CONN_REFUSED, CONN_TIMEOUT, INVALID_ARGS, QUERY_SYNTAX, QUERY_TIMEOUT,
};

/// Redis 驱动。
///
/// `redis::Connection` 在 Drop 时关闭 socket；放进 Option 便于 close 提前释放。
#[derive(Default)]
pub struct RedisDriver {
    conn: Option<redis::Connection>,
}

impl Driver for RedisDriver {
    fn open(&mut self, cfg: &Config) -> Result<(), CliError> {
        // 用 url crate 构建连接串，用户名/密码会自动做百分号编码。
        let url = redis_url(cfg)?;
        let client =
            redis::Client::open(url.as_str()).map_err(|e| classify_redis(&e, Stage::Open))?;

        let dur = Duration::from_secs(cfg.timeout);
        let mut conn = client
            .get_connection_with_timeout(dur)
            .map_err(|e| classify_redis(&e, Stage::Open))?;
        // 读写超时，避免网络挂起导致 CLI 长时间不返回。
        conn.set_read_timeout(Some(dur))
            .map_err(|e| classify_redis(&e, Stage::Open))?;
        conn.set_write_timeout(Some(dur))
            .map_err(|e| classify_redis(&e, Stage::Open))?;

        // 用 PING 做连通性检查。
        // `let _: RValue` 是类型标注：query 是泛型方法，需要告诉它返回什么类型。
        let _: RValue = redis::cmd("PING")
            .query(&mut conn)
            .map_err(|e| classify_redis(&e, Stage::Open))?;

        self.conn = Some(conn);
        Ok(())
    }

    fn exec(&mut self, query: &str, max_rows: usize) -> Result<ResultSet, CliError> {
        // 把 "HGETALL user:1" 这样的字符串拆成参数列表。
        let args = split_command(query)
            .map_err(|e| CliError::new(QUERY_SYNTAX, e, "--query 示例: \"HGETALL user:1\""))?;

        // `&args[0]` 借用第一个元素作为命令名。
        let mut cmd = redis::cmd(&args[0]);
        for arg in &args[1..] {
            cmd.arg(arg);
        }

        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| CliError::internal("redis connection is not open"))?;
        // `&mut *conn` 重新借用，避免移动 conn。
        let value: RValue = cmd
            .query(&mut *conn)
            .map_err(|e| classify_redis(&e, Stage::Exec))?;

        // HGETALL 的返回是 [field1, value1, field2, value2, ...]，
        // 需要特殊处理成对象，并按行数截断。
        let is_hash = args[0].eq_ignore_ascii_case("HGETALL");
        let (json, truncated) = redis_result_json(value, is_hash, max_rows);

        Ok(ResultSet {
            truncated,
            raw: Some(json),
            // `..ResultSet::default()` 填充剩余字段（columns/rows 等为空）。
            ..ResultSet::default()
        })
    }

    fn close(&mut self) {
        // take() 把 Option 内部值取出，同时把 self.conn 置为 None。
        if let Some(mut conn) = self.conn.take() {
            // 尽力发送 QUIT；失败也不影响程序退出。
            let _: Result<RValue, _> = redis::cmd("QUIT").query(&mut conn);
        }
    }
}

/// 构建 redis:// URL。
fn redis_url(cfg: &Config) -> Result<String, CliError> {
    let mut url = Url::parse("redis://localhost").map_err(|e| CliError::internal(e.to_string()))?;
    url.set_host(Some(&cfg.host)).map_err(|e| {
        CliError::new(
            INVALID_ARGS,
            format!("invalid --host: {e}"),
            "检查 --host 是否正确",
        )
    })?;
    url.set_port(Some(cfg.port))
        .map_err(|_| CliError::new(INVALID_ARGS, "invalid --port", "检查 --port 是否正确"))?;

    // 与 Go 版一致：只有提供了密码才发送用户名，避免无认证服务器报错。
    if !cfg.password.is_empty() {
        // if 表达式也可以直接作为变量值。
        let user = if cfg.user.is_empty() {
            "default"
        } else {
            cfg.user.as_str()
        };
        url.set_username(user)
            .map_err(|_| CliError::new(INVALID_ARGS, "invalid --user", "检查 --user 是否正确"))?;
        url.set_password(Some(&cfg.password))
            .map_err(|_| CliError::new(INVALID_ARGS, "invalid --pwd", "检查 --pwd 是否正确"))?;
    }
    // Redis 逻辑库在 URL path 上，例如 redis://host:port/0
    url.set_path(&format!("/{}", cfg.db_index));
    Ok(url.to_string())
}

/// Redis 错误分类。
fn classify_redis(err: &redis::RedisError, stage: Stage) -> CliError {
    let msg = err.to_string();
    let upper = msg.to_uppercase();

    // redis crate 提供了语义化判断方法，比匹配字符串可靠。
    if err.is_connection_refusal() {
        return CliError::new(
            CONN_REFUSED,
            msg,
            "检查 --host/--port 是否正确，数据库是否已启动",
        );
    }
    if err.is_timeout() {
        // return match ... 直接把 match 结果作为返回值。
        return match stage {
            Stage::Open => CliError::new(
                CONN_TIMEOUT,
                msg,
                "检查 --host/--port 网络是否可达，或增大 --timeout",
            ),
            Stage::Exec => CliError::new(QUERY_TIMEOUT, msg, "增大 --timeout 或优化查询"),
        };
    }

    if upper.contains("WRONGPASS")
        || upper.contains("NOAUTH")
        || upper.contains("INVALID PASSWORD")
        || upper.contains("CLIENT SENT AUTH")
    {
        return CliError::new(
            AUTH_FAILED,
            msg,
            "检查 --pwd（Redis 6+ 还需检查 --user ACL）",
        );
    }
    if upper.contains("UNKNOWN COMMAND") || upper.contains("WRONGTYPE") || upper.contains("ERR ") {
        return CliError::new(QUERY_SYNTAX, msg, "检查 --query 的 Redis 命令与参数");
    }
    classify_message(&msg, stage)
}

/// 解析 Redis 命令字符串，支持单引号、双引号和反斜杠转义。
///
/// 这是一个小型状态机：用 Option<char> 记录当前是否在引号内，
/// 用 bool 记录是否遇到转义符。
fn split_command(s: &str) -> Result<Vec<String>, String> {
    let mut args: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in s.chars() {
        if escaped {
            // 处理 \n \r \t，其他字符原样保留。
            match ch {
                'n' => cur.push('\n'),
                'r' => cur.push('\r'),
                't' => cur.push('\t'),
                other => cur.push(other),
            }
            escaped = false;
            in_token = true;
            continue;
        }

        match quote {
            // 在引号内部：反斜杠进入转义，遇到同类引号结束引号，其余字符直接加入。
            Some(q) => {
                if ch == '\\' {
                    escaped = true;
                } else if ch == q {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            None => match ch {
                '\\' => {
                    escaped = true;
                    in_token = true;
                }
                '"' | '\'' => {
                    quote = Some(ch);
                    in_token = true;
                }
                // 空白作为参数分隔符；`c if ...` 是带守卫的模式。
                c if c.is_whitespace() => {
                    if in_token {
                        // std::mem::take 取走 cur 的内容并留下空 String，避免复制。
                        args.push(std::mem::take(&mut cur));
                        in_token = false;
                    }
                }
                c => {
                    cur.push(c);
                    in_token = true;
                }
            },
        }
    }

    if escaped {
        cur.push('\\');
        in_token = true;
    }
    if quote.is_some() {
        return Err("unterminated quote in command".to_string());
    }
    if in_token {
        args.push(cur);
    }
    if args.is_empty() {
        return Err("empty command".to_string());
    }
    Ok(args)
}

/// 把 Redis 的 key 转成字符串。
fn redis_key(value: RValue) -> String {
    match value {
        RValue::BulkString(b) => String::from_utf8_lossy(&b).into_owned(),
        RValue::SimpleString(s) => s,
        RValue::Int(i) => i.to_string(),
        other => format!("{other:?}"),
    }
}

/// Redis 值 → JSON。参数是 &RValue（借用），递归转换。
fn redis_json(v: &RValue) -> Value {
    match v {
        RValue::Nil => Value::Null,
        RValue::Int(i) => Value::Number(Number::from(*i)),
        RValue::BulkString(b) => Value::String(String::from_utf8_lossy(b).into_owned()),
        RValue::SimpleString(s) => Value::String(s.clone()),
        RValue::Okay => Value::String("OK".to_string()),
        // 多个模式共享绑定：数组和集合都转成 JSON 数组。
        RValue::Array(items) | RValue::Set(items) => {
            Value::Array(items.iter().map(redis_json).collect())
        }
        RValue::Map(pairs) => {
            let mut map = Map::new();
            for (k, val) in pairs {
                map.insert(redis_key(k.clone()), redis_json(val));
            }
            Value::Object(map)
        }
        RValue::Double(f) => Number::from_f64(*f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        RValue::Boolean(b) => Value::Bool(*b),
        RValue::VerbatimString { text, .. } => Value::String(text.clone()),
        RValue::Attribute { data, .. } => redis_json(data),
        other => Value::String(format!("{other:?}")),
    }
}

/// 按 maxRows 截断数组结果；HGETALL 以 field/value 对计数。
///
/// 参数 value 按值传入（move），因为要把 Vec 里的元素移动到 JSON 结构中，
/// 避免大量 clone。返回 (JSON 值, 是否截断)。
fn redis_result_json(value: RValue, is_hash: bool, max_rows: usize) -> (Value, bool) {
    match value {
        RValue::Array(items) => {
            if is_hash {
                let pairs = items.len() / 2;
                let keep = pairs.min(max_rows);
                let truncated = pairs > max_rows;

                let mut map = Map::new();
                // into_iter() 取得元素所有权。
                let mut iter = items.into_iter();
                // `for _ in 0..keep` 只需循环次数，不需要循环变量。
                for _ in 0..keep {
                    // 一次取两个元素：key 和 value。
                    if let (Some(k), Some(val)) = (iter.next(), iter.next()) {
                        map.insert(redis_key(k), redis_json(&val));
                    }
                }
                (Value::Object(map), truncated)
            } else {
                let truncated = items.len() > max_rows;
                let out = items
                    .into_iter()
                    .take(max_rows)
                    .map(|v| redis_json(&v))
                    .collect();
                (Value::Array(out), truncated)
            }
        }
        // 非数组（字符串/整数/nil）不需要截断。
        other => (redis_json(&other), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_commands() {
        // assert_eq! 比较两个值，失败时打印左右两边。
        assert_eq!(
            split_command("HGETALL user:1").unwrap(),
            vec!["HGETALL", "user:1"]
        );
        assert_eq!(split_command("GET \"a b\"").unwrap(), vec!["GET", "a b"]);
        assert_eq!(split_command("GET 'a b'").unwrap(), vec!["GET", "a b"]);
        assert_eq!(
            split_command("ECHO \"a\\\"b\"").unwrap(),
            vec!["ECHO", "a\"b"]
        );
        assert!(split_command("").is_err());
        assert!(split_command("GET \"unterminated").is_err());
    }

    #[test]
    fn caps_arrays() {
        // b"..." 是字节字符串字面量，to_vec() 转成 Vec<u8>。
        let arr = RValue::Array(vec![
            RValue::BulkString(b"a".to_vec()),
            RValue::BulkString(b"b".to_vec()),
            RValue::BulkString(b"c".to_vec()),
            RValue::BulkString(b"d".to_vec()),
        ]);
        let (json, truncated) = redis_result_json(arr, false, 2);
        assert!(truncated);
        // json! 宏在测试里快速构造 JSON 值。
        assert_eq!(json, serde_json::json!(["a", "b"]));
    }

    #[test]
    fn caps_hgetall_pairs() {
        let arr = RValue::Array(vec![
            RValue::BulkString(b"f1".to_vec()),
            RValue::BulkString(b"v1".to_vec()),
            RValue::BulkString(b"f2".to_vec()),
            RValue::BulkString(b"v2".to_vec()),
            RValue::BulkString(b"f3".to_vec()),
            RValue::BulkString(b"v3".to_vec()),
        ]);
        let (json, truncated) = redis_result_json(arr, true, 2);
        assert!(truncated);
        assert_eq!(json, serde_json::json!({"f1": "v1", "f2": "v2"}));
    }

    #[test]
    fn scalar_not_truncated() {
        let (json, truncated) = redis_result_json(RValue::SimpleString("PONG".into()), false, 1);
        assert!(!truncated);
        assert_eq!(json, serde_json::json!("PONG"));
    }
}
