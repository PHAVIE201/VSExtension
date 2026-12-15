//! C Nav Lite language server: entry point (LSP over stdin/stdout).
#![forbid(unsafe_code)]

fn main() {
    let mut args = std::env::args().skip(1);
    if let Some(a) = args.next() {
        match a.as_str() {
            "--version" | "-V" => {
                println!("c-nav-lite-server {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--stdio" => {}
            _ => {
                eprintln!(
                    "usage: c-nav-lite-server [--stdio | --version]  (speaks LSP on stdin/stdout)"
                );
                std::process::exit(2);
            }
        }
    }
    let (conn, io_threads) = lsp_server::Connection::stdio();
    let result = c_nav_lite::server::run(conn);
    if let Err(e) = result {
        c_nav_lite::log_error!("fatal: {e}");
        std::process::exit(1);
    }
    if let Err(e) = io_threads.join() {
        c_nav_lite::log_error!("io: {e}");
    }
}
