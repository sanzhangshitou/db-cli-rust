//! SQL 操作分类校验；Redis 仅校验命令非空。
//!
//! 这是纯函数模块：输入查询字符串，输出 `Result<(), String>`。
//! 成功时 `Ok(())`（`()` 是“空元组”，表示没有额外返回值）；
//! 失败时 `Err(原因)`，由调用方转换成 QUERY_DENIED。

/// 根据数据库类型选择校验规则，等价于未传 `--allow-ops`（严格只读）。
///
/// 生产路径统一调用 `check_with_ops`；这里保留给测试构造“默认只读”场景。
#[cfg(test)]
pub fn check(db_type: &str, query: &str) -> Result<(), String> {
    check_with_ops(db_type, query, &[])
}

/// 按 `--allow-ops` 放开指定类别的 SQL 操作。
///
/// - `db_type`：数据库类型；
/// - `query`：待执行的 SQL 或 Redis 命令；
/// - `allow_ops`：dql/dml/ddl/dcl/tcl/utility/all，为空时 SQL 严格只读。
///
/// Redis 不参与分类：所有非空命令默认放行，`allow_ops` 对其无效。
///
/// @author 张磊
pub fn check_with_ops(db_type: &str, query: &str, allow_ops: &[String]) -> Result<(), String> {
    if db_type == "redis" {
        return check_redis(query);
    }
    check_sql(query, &AllowedOps { ops: allow_ops })
}

/// 已放行类别的查询封装；`all` 等价于全部类别。
struct AllowedOps<'a> {
    ops: &'a [String],
}

impl AllowedOps<'_> {
    /// 判断某个类别是否已放行；`all` 放行所有类别。
    ///
    /// @author 张磊
    fn has(&self, category: &str) -> bool {
        self.ops
            .iter()
            .any(|op| op.as_str() == category || op.as_str() == "all")
    }

    /// 是否放行了任意写类别（用于末尾分号与多语句处理）。
    ///
    /// @author 张磊
    fn any_write(&self) -> bool {
        self.ops.iter().any(|op| {
            matches!(
                op.as_str(),
                "dml" | "ddl" | "dcl" | "tcl" | "utility" | "all"
            )
        })
    }
}

/// 把 SQL 首关键字映射到操作类别：
///
/// - dql：查询（SELECT/VALUES/TABLE/SHOW/DESCRIBE/EXPLAIN/WITH）
/// - dml：数据变更（INSERT/UPDATE/DELETE/MERGE/REPLACE/COPY）
/// - ddl：结构定义（CREATE/ALTER/DROP/TRUNCATE/RENAME/COMMENT/ATTACH/DETACH/REFRESH/SECURITY）
/// - dcl：权限控制（GRANT/REVOKE）
/// - tcl：事务与锁控制（BEGIN/START/COMMIT/ROLLBACK/SAVEPOINT/RELEASE/LOCK/UNLOCK/DECLARE）
/// - utility：会话、维护、过程调用等管理类（SET/USE/CALL/EXECUTE/VACUUM/ANALYZE/...）
///
/// @author 张磊
fn sql_category(word: &str) -> Option<&'static str> {
    match word {
        // DQL
        "SELECT" | "VALUES" | "TABLE" | "SHOW" | "DESCRIBE" | "DESC" | "EXPLAIN" | "WITH" => {
            Some("dql")
        }
        // DML
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "REPLACE" | "COPY" => Some("dml"),
        // DDL
        "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "RENAME" | "COMMENT" | "ATTACH" | "DETACH"
        | "REFRESH" | "SECURITY" => Some("ddl"),
        // DCL
        "GRANT" | "REVOKE" => Some("dcl"),
        // TCL
        "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "LOCK" | "UNLOCK"
        | "DECLARE" => Some("tcl"),
        // Utility
        "SET" | "USE" | "CALL" | "EXECUTE" | "EXEC" | "DO" | "VACUUM" | "ANALYZE" | "REINDEX"
        | "PRAGMA" | "PREPARE" | "DEALLOCATE" | "DISCARD" | "LISTEN" | "NOTIFY" | "UNLISTEN"
        | "LOAD" | "CLUSTER" | "CHECKPOINT" | "KILL" | "FLUSH" | "RESET" | "SHUTDOWN"
        | "INSTALL" | "UNINSTALL" | "REASSIGN" | "FETCH" | "MOVE" | "CLOSE" => Some("utility"),
        _ => None,
    }
}

/// 判断类别是否需要在 `--allow-ops` 中显式放行（dql 默认允许）。
///
/// @author 张磊
fn is_write_category(cat: &str) -> bool {
    matches!(cat, "dml" | "ddl" | "dcl" | "tcl" | "utility")
}

fn check_sql(query: &str, allowed: &AllowedOps) -> Result<(), String> {
    // `body` 是 &str（借用原字符串的切片），不会复制整个查询。
    let body = strip_leading_comments(query).trim();
    if body.is_empty() {
        return Err("empty query is not allowed".to_string());
    }

    // 放开任意写类别后允许语句末尾一个分号，但仍拒绝多语句。
    let body = if allowed.any_write() {
        body.strip_suffix(';').map(str::trim).unwrap_or(body)
    } else {
        body
    };
    // 单引号传 char（字符），双引号传 &str（字符串）。
    if body.contains(';') {
        return Err("multiple statements are not allowed".to_string());
    }

    let first = first_keyword(body);
    if first.is_empty() {
        return Err("unable to determine statement type".to_string());
    }

    // 把整条语句按“非字母数字下划线”切成单词并转大写。
    let toks = words(&body.to_uppercase());
    let mut category = sql_category(&first);
    // SET TRANSACTION 归入 TCL；其余 SET 归入 utility。
    if first == "SET" && toks.len() > 1 && toks[1] == "TRANSACTION" {
        category = Some("tcl");
    }

    match category {
        Some("dql") => check_read_query(&first, &toks, allowed),
        Some(cat) => {
            if allowed.has(cat) {
                Ok(())
            } else {
                Err(format!(
                    "statement {first} ({cat}) is not allowed (default is read-only; pass --allow-ops {cat} to allow it)"
                ))
            }
        }
        // 未识别的厂商语句只有 all 才放行。
        None => {
            if allowed.has("all") {
                Ok(())
            } else {
                Err(format!(
                    "statement {first} is not allowed (default is read-only; pass --allow-ops all if you really need it)"
                ))
            }
        }
    }
}

/// `EXPLAIN` 的选项词，扫描语句体前需要跳过，
/// 避免把 `ANALYZE` 等选项误判为 utility 操作。
const EXPLAIN_OPTIONS: [&str; 17] = [
    "ANALYZE", "VERBOSE", "COSTS", "BUFFERS", "TIMING", "SUMMARY", "SETTINGS", "WAL", "FORMAT",
    "TRUE", "FALSE", "ON", "OFF", "JSON", "TEXT", "XML", "YAML",
];

/// 校验 DQL 语句：默认允许，但拦截其中的写操作与危险导出。
fn check_read_query(first: &str, toks: &[String], allowed: &AllowedOps) -> Result<(), String> {
    // WITH / EXPLAIN 的语句体可能真正执行写入，必须扫描语句体。
    // EXPLAIN 的选项（ANALYZE/VERBOSE/BUFFERS 等）不是操作，跳过它们再从真正的语句开始扫描。
    if first == "WITH" || first == "EXPLAIN" {
        let mut start = 0;
        if first == "EXPLAIN" {
            start = 1;
            while start < toks.len() && EXPLAIN_OPTIONS.contains(&toks[start].as_str()) {
                start += 1;
            }
        }
        for word in &toks[start..] {
            if let Some(cat) = sql_category(word) {
                if is_write_category(cat) && !allowed.has(cat) {
                    return Err(format!(
                        "{first} query contains {cat} operation {word}; pass --allow-ops {cat} to allow it (default is read-only)"
                    ));
                }
            }
        }
    }

    if first == "SELECT" && has_locking_clause(toks) && !allowed.has("dml") {
        return Err(
            "locking reads (FOR UPDATE / FOR SHARE / LOCK IN SHARE MODE) require --allow-ops dml"
                .to_string(),
        );
    }
    // 两个条件用 || 连接，任一命中就拒绝。
    if has_sequence(toks, &["INTO", "OUTFILE"]) || has_sequence(toks, &["INTO", "DUMPFILE"]) {
        return Err("SELECT INTO file is not allowed".to_string());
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

/// Redis 不参与 SQL 操作分类，只校验命令非空；所有命令默认放行。
fn check_redis(query: &str) -> Result<(), String> {
    // split_whitespace 按任意空白切分，返回迭代器。
    if query.split_whitespace().next().is_none() {
        return Err("empty command is not allowed".to_string());
    }
    Ok(())
}

// 测试模块：只读规则与 --allow-ops 放行的正反用例。
#[cfg(test)]
mod tests {
    use super::*;

    fn ops(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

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
    fn allow_ops_categories() {
        let cases: [(&str, &str, &[&str], bool); 27] = [
            ("dml insert", "insert into t values (1)", &["dml"], true),
            ("dml update", "update t set a = 1", &["dml"], true),
            (
                "dml delete trailing semicolon",
                "delete from t where id = 1;",
                &["dml"],
                true,
            ),
            (
                "dml does not allow ddl",
                "create table t(id int)",
                &["dml"],
                false,
            ),
            (
                "ddl create database",
                "create database trae",
                &["ddl"],
                true,
            ),
            (
                "ddl does not allow dml",
                "insert into t values (1)",
                &["ddl"],
                false,
            ),
            (
                "all allows both",
                "insert into t values (1)",
                &["all"],
                true,
            ),
            ("all allows ddl", "drop table t", &["all"], true),
            ("dcl grant", "grant select on t to u", &["dcl"], true),
            (
                "ddl does not allow dcl",
                "grant select on t to u",
                &["ddl"],
                false,
            ),
            ("tcl commit", "commit", &["tcl"], true),
            ("tcl begin", "begin", &["tcl"], true),
            (
                "tcl lock table",
                "lock table t in exclusive mode",
                &["tcl"],
                true,
            ),
            (
                "tcl set transaction",
                "set transaction read write",
                &["tcl"],
                true,
            ),
            (
                "utility set",
                "set search_path = public",
                &["utility"],
                true,
            ),
            (
                "tcl does not allow utility set",
                "set search_path = public",
                &["tcl"],
                false,
            ),
            ("utility vacuum", "vacuum t", &["utility"], true),
            ("ddl rename", "rename table a to b", &["ddl"], true),
            (
                "all allows unknown statement",
                "dbcc checkdb",
                &["all"],
                true,
            ),
            ("unknown statement denied", "dbcc checkdb", &["ddl"], false),
            ("dql select always allowed", "select 1", &["dql"], true),
            (
                "multi statement still denied",
                "insert into t values (1); delete from t",
                &["dml"],
                false,
            ),
            (
                "with insert allowed by dml",
                "with x as (select 1) insert into t select * from x",
                &["dml"],
                true,
            ),
            (
                "with insert denied without dml",
                "with x as (select 1) insert into t select * from x",
                &["ddl"],
                false,
            ),
            (
                "explain analyze delete allowed by dml",
                "explain analyze delete from t",
                &["dml"],
                true,
            ),
            (
                "locking read allowed by dml",
                "select * from t for update",
                &["dml"],
                true,
            ),
            (
                "locking read denied without dml",
                "select * from t for update",
                &[],
                false,
            ),
        ];
        for (name, query, allowed, want) in cases {
            let got = check_with_ops("mysql", query, &ops(allowed)).is_ok();
            assert_eq!(got, want, "{name}: query {query:?} with {allowed:?}");
        }

        // 无论放行哪些类别，SELECT ... INTO 文件始终拒绝。
        assert!(check_with_ops(
            "mysql",
            "select * into outfile '/tmp/x' from t",
            &ops(&["all"])
        )
        .is_err());
    }

    #[test]
    fn redis_all_commands() {
        for q in [
            "GET user:1",
            "PING",
            "HGETALL user:1",
            "SCAN 0 MATCH user:* COUNT 10",
            "SET k v",
            "DEL k",
            "HSET h f v",
            "FLUSHALL",
            "EVAL \"return 1\" 0",
            "KEYS *",
        ] {
            for allow in [&[][..], &["dml"][..], &["all"][..]] {
                assert!(
                    check_with_ops("redis", q, &ops(allow)).is_ok(),
                    "{q} should be allowed with {allow:?}"
                );
            }
        }
        // 空命令仍然拒绝。
        assert!(check("redis", "   ").is_err());
    }
}
