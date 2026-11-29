//! 只读白名单校验。
//!
//! 这是纯函数模块：输入查询字符串，输出 `Result<(), String>`。
//! 成功时 `Ok(())`（`()` 是“空元组”，表示没有额外返回值）；
//! 失败时 `Err(原因)`，由调用方转换成 QUERY_DENIED。

/// 根据数据库类型选择 SQL 或 Redis 的校验规则。
pub fn check(db_type: &str, query: &str) -> Result<(), String> {
    // if/else 也是表达式，两个分支都返回 Result，因此可以直接作为函数返回值。
    if db_type == "redis" {
        check_redis(query)
    } else {
        check_sql(query)
    }
}

// 常量数组：`[元素类型; 长度]` 中的长度是编译期常量。
// `&str` 是字符串切片，数组存的是指向静态字符串的借用。
const SQL_ALLOWED: [&str; 6] = ["SELECT", "SHOW", "DESCRIBE", "DESC", "EXPLAIN", "WITH"];

const SQL_WRITE_WORDS: [&str; 21] = [
    "INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE", "CREATE", "DROP", "ALTER", "TRUNCATE",
    "GRANT", "REVOKE", "CALL", "SET", "LOCK", "COPY", "VACUUM", "REINDEX", "ATTACH", "DETACH",
    "EXECUTE", "EXEC",
];

fn check_sql(query: &str) -> Result<(), String> {
    // `body` 是 &str（借用原字符串的切片），不会复制整个查询。
    let body = strip_leading_comments(query).trim();
    if body.is_empty() {
        // 错误信息需要 String，因此把字面量转成 String。
        return Err("empty query is not allowed in read-only mode".to_string());
    }
    // 单引号传 char（字符），双引号传 &str（字符串）。
    if body.contains(';') {
        return Err("multiple statements are not allowed in read-only mode".to_string());
    }

    let first = first_keyword(body);
    if first.is_empty() {
        return Err("unable to determine statement type in read-only mode".to_string());
    }
    // `first` 是 String，数组里是 &str。
    // as_str() 把 String 借用成 &str；contains 需要 &&str，所以再取引用。
    if !SQL_ALLOWED.contains(&first.as_str()) {
        return Err(format!(
            "statement {first} is not allowed in read-only mode (allowed: SELECT, SHOW, DESCRIBE, EXPLAIN, WITH)"
        ));
    }

    // 把整条语句按“非字母数字下划线”切成单词并转大写。
    let toks = words(&body.to_uppercase());

    // 对首关键字再次做模式匹配。
    match first.as_str() {
        "WITH" | "EXPLAIN" => {
            // `&toks` 借用 Vec 进行迭代，不移动所有权。
            for w in &toks {
                if SQL_WRITE_WORDS.contains(&w.as_str()) {
                    return Err(format!(
                        "{first} query contains write operation {w}, denied in read-only mode"
                    ));
                }
            }
        }
        "SELECT" => {
            if has_locking_clause(&toks) {
                return Err(
                    "locking reads (FOR UPDATE / FOR SHARE / LOCK IN SHARE MODE) are not allowed in read-only mode"
                        .to_string(),
                );
            }
            // 两个条件用 || 连接，任一命中就拒绝。
            if has_sequence(&toks, &["INTO", "OUTFILE"])
                || has_sequence(&toks, &["INTO", "DUMPFILE"])
            {
                return Err("SELECT INTO file is not allowed in read-only mode".to_string());
            }
        }
        // `_` 匹配剩余所有情况。
        _ => {}
    }
    Ok(())
}

/// 去掉查询开头的空白与注释。
///
/// 返回 `&str` 借用原字符串，生命周期由输入决定（这里省略了显式生命周期标注，
/// 编译器会自动推断“输出活得和输入一样久”）。
fn strip_leading_comments(mut s: &str) -> &str {
    // `mut s` 允许重新给 s 赋值，让它不断指向剩余片段。
    loop {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("--") {
            // 行注释：找到换行符则跳过整行，否则整条语句都是注释。
            match rest.find('\n') {
                // 字符串切片：&rest[i+1..] 表示从 i+1 到末尾。
                Some(i) => s = &rest[i + 1..],
                None => return "",
            }
            continue;
        }
        if let Some(rest) = s.strip_prefix("/*") {
            match rest.find("*/") {
                Some(i) => s = &rest[i + 2..],
                None => return "",
            }
            continue;
        }
        return s;
    }
}

/// 取开头的连续字母作为关键字。
fn first_keyword(s: &str) -> String {
    // 迭代器链：
    // chars() 逐字符遍历；take_while 遇到非字母就停；collect 收集成 String；
    // to_uppercase 统一大写。
    s.chars()
        .take_while(|c| c.is_alphabetic())
        .collect::<String>()
        .to_uppercase()
}

/// 按“非字母/数字/下划线”切词。
fn words(s: &str) -> Vec<String> {
    // split 接收一个闭包作为分隔条件；filter 去掉空串；map 转成 String；collect 收集。
    s.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .map(|w| w.to_string())
        .collect()
}

fn has_locking_clause(toks: &[String]) -> bool {
    // enumerate 同时给出下标和元素。
    for (i, w) in toks.iter().enumerate() {
        if w == "LOCK" {
            return true;
        }
        if w == "FOR" {
            // min 防止切片越界：最多看到 i+3。
            let end = (i + 4).min(toks.len());
            for next in &toks[i + 1..end] {
                if next == "UPDATE" || next == "SHARE" {
                    return true;
                }
            }
        }
    }
    false
}

/// 判断 tokens 中是否出现连续的子序列 seq。
fn has_sequence(toks: &[String], seq: &[&str]) -> bool {
    if seq.is_empty() || toks.len() < seq.len() {
        return false;
    }
    // windows(n) 生成所有长度为 n 的连续窗口。
    // any 判断是否存在一个窗口满足条件；all 判断窗口内每个位置都匹配。
    // zip 把两个迭代器按位置配对。
    toks.windows(seq.len())
        .any(|win| win.iter().zip(seq.iter()).all(|(a, b)| a.as_str() == *b))
}

const REDIS_READ_ONLY: [&str; 42] = [
    "GET",
    "MGET",
    "STRLEN",
    "GETRANGE",
    "EXISTS",
    "TYPE",
    "TTL",
    "PTTL",
    "SCAN",
    "RANDOMKEY",
    "DBSIZE",
    "PING",
    "ECHO",
    "INFO",
    "TIME",
    "MEMORY",
    "HGET",
    "HMGET",
    "HGETALL",
    "HKEYS",
    "HVALS",
    "HLEN",
    "HEXISTS",
    "HSCAN",
    "LLEN",
    "LRANGE",
    "LINDEX",
    "SMEMBERS",
    "SISMEMBER",
    "SCARD",
    "SSCAN",
    "ZRANGE",
    "ZREVRANGE",
    "ZRANGEBYSCORE",
    "ZSCORE",
    "ZCARD",
    "ZCOUNT",
    "ZSCAN",
    "XLEN",
    "XRANGE",
    "XREVRANGE",
    "HSTRLEN",
];

fn check_redis(query: &str) -> Result<(), String> {
    // split_whitespace 按任意空白切分，返回迭代器。
    let mut parts = query.split_whitespace();

    // let-else：模式匹配失败时必须走 else 分支，而 else 分支必须“发散”
    // （return / break / panic），这样后续代码才能安全使用 first。
    let Some(first) = parts.next() else {
        return Err("empty command is not allowed in read-only mode".to_string());
    };

    // trim_matches 接收闭包，去掉首尾的引号；然后转大写。
    let cmd = first.trim_matches(|c| c == '"' || c == '\'').to_uppercase();
    if !REDIS_READ_ONLY.contains(&cmd.as_str()) {
        return Err(format!(
            "Redis command {cmd} is not allowed in read-only mode"
        ));
    }
    Ok(())
}

// 测试模块：只读规则的正反用例。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_whitelist() {
        // is_ok() 判断 Result 是否为 Ok。
        for q in [
            "select 1",
            "  SELECT id FROM t WHERE id = 1",
            "select * from t where name = 'update'",
            "show tables",
            "describe t",
            "desc t",
            "explain select 1",
            "with x as (select 1) select * from x",
            "-- leading comment\nselect 1",
            "/* block */ select 1",
        ] {
            assert!(check("sqlite", q).is_ok(), "{q} should be allowed");
        }

        // is_err() 判断 Result 是否为 Err。
        for q in [
            "insert into t values (1)",
            "update t set a = 1",
            "delete from t",
            "drop table t",
            "create table t(id int)",
            "pragma journal_mode = wal",
            "set a = 1",
            "select 1; select 2",
            "select 1;",
            "with x as (select 1) insert into t select * from x",
            "explain analyze delete from t",
            "select * from t for update",
            "select * from t for share",
            "select * from t lock in share mode",
            "select * into outfile '/tmp/x' from t",
            "",
            "   ",
        ] {
            assert!(check("sqlite", q).is_err(), "{q} should be denied");
        }
    }

    #[test]
    fn redis_whitelist() {
        for q in [
            "GET user:1",
            "PING",
            "MGET a b",
            "HGET user:1 name",
            "HGETALL user:1",
            "SCAN 0 MATCH user:* COUNT 10",
            "TTL k",
            "TYPE k",
            "EXISTS k",
        ] {
            assert!(check("redis", q).is_ok(), "{q} should be allowed");
        }
        for q in [
            "SET k v",
            "DEL k",
            "FLUSHALL",
            "EVAL \"return 1\" 0",
            "KEYS *",
            "",
        ] {
            assert!(check("redis", q).is_err(), "{q} should be denied");
        }
    }
}
