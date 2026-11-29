//! 程序入口。
//!
//! `mod xxx;` 用来声明模块，Rust 会在 `src/xxx.rs` 或 `src/xxx/mod.rs` 中
//! 查找对应代码。模块默认私有，跨模块访问需要 `pub`。

mod cmd;
mod config;
mod driver;
mod error;
mod guard;
mod output;

fn main() {
    // panic hook：Rust 发生 panic 时默认会往 stderr 打印 "thread ... panicked"。
    // 本工具会把捕获到的 panic 转成结构化 INTERNAL 错误，所以设置一个空 hook，
    // 避免 stderr 出现噪音。`Box::new(...)` 是因为 hook 需要堆上的 trait object。
    std::panic::set_hook(Box::new(|_| {}));

    // std::env::args() 返回迭代器：第 0 个元素是可执行文件路径，skip(1) 跳过它。
    // collect() 把剩余元素收集成 Vec<String>，类型标注帮助编译器推断。
    let args: Vec<String> = std::env::args().skip(1).collect();

    let code = cmd::root::run(&args);

    // 注意先让 run 返回，再调用 process::exit。
    // 如果 run 内部直接 exit，栈上变量的 Drop（RAII 析构）不会执行，连接可能不关闭。
    std::process::exit(code);
}
