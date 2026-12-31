//! C Nav Lite language server library: a tag-parser style "Go to
//! Definition" server for (embedded) C/C++ that needs no build and no
//! `compile_commands.json`.
#![forbid(unsafe_code)]

#[macro_use]
pub mod log;
pub mod cache;
pub mod calls;
pub mod compact;
pub mod config;
pub mod dialect;
pub mod docs;
pub mod extract;
pub mod features;
pub mod hash;
pub mod hover;
pub mod index;
pub mod indexer;
pub mod lexer;
pub mod resolve;
pub mod scan;
pub mod server;
pub mod storage;
pub mod symbols;
pub mod text;
pub mod uri;
