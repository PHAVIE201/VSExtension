//! Minimal leveled logging to stderr (VS Code shows the server's stderr in
//! the "C Nav Lite" output channel). stdout is reserved for LSP messages.

use std::io::Write;
use std::sync::atomic::{AtomicU8, Ordering};

pub const ERROR: u8 = 0;
pub const INFO: u8 = 1;
pub const DEBUG: u8 = 2;

static LEVEL: AtomicU8 = AtomicU8::new(ERROR);

pub fn set_level(name: &str) {
    let l = match name.to_ascii_lowercase().as_str() {
        "debug" | "trace" => DEBUG,
        "info" => INFO,
        _ => ERROR,
    };
    LEVEL.store(l, Ordering::Relaxed);
}

pub fn enabled(level: u8) -> bool {
    level <= LEVEL.load(Ordering::Relaxed)
}

pub fn write(level: u8, msg: std::fmt::Arguments) {
    if !enabled(level) {
        return;
    }
    let tag = match level {
        ERROR => "error",
        INFO => "info",
        _ => "debug",
    };
    let mut e = std::io::stderr().lock();
    let _ = writeln!(e, "[{tag}] {msg}");
}

#[macro_export]
macro_rules! log_error {
    ($($t:tt)*) => { $crate::log::write($crate::log::ERROR, format_args!($($t)*)) };
}
#[macro_export]
macro_rules! log_info {
    ($($t:tt)*) => { $crate::log::write($crate::log::INFO, format_args!($($t)*)) };
}
#[macro_export]
macro_rules! log_debug {
    ($($t:tt)*) => { $crate::log::write($crate::log::DEBUG, format_args!($($t)*)) };
}
