//! LSP main loop.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crossbeam_channel::Sender;
use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidChangeWatchedFiles, DidChangeWorkspaceFolders, DidCloseTextDocument,
    DidOpenTextDocument, DidSaveTextDocument, Notification as _,
};
use lsp_types::request::{
    DocumentSymbolRequest, GotoDeclaration, GotoDefinition, References, Request as _,
    WorkspaceSymbolRequest,
};
use lsp_types::{
    DeclarationCapability, DocumentSymbolResponse, GotoDefinitionResponse, InitializeParams, OneOf,
    ReferenceParams, SaveOptions, ServerCapabilities, TextDocumentSyncCapability,
    TextDocumentSyncKind, TextDocumentSyncOptions, TextDocumentSyncSaveOptions,
    WorkspaceFoldersServerCapabilities, WorkspaceServerCapabilities, WorkspaceSymbolParams,
    WorkspaceSymbolResponse,
};
use serde_json::Value;

use crate::config::Config;
use crate::docs::Docs;
use crate::extract::Parsers;
use crate::features::{self, RefJob};
use crate::indexer::{Cmd, Indexer, Shared};
use crate::resolve::{self, Mode};
use crate::scan::Root;
use crate::uri::{path_key, uri_to_path};

type BoxErr = Box<dyn std::error::Error + Send + Sync>;

/// Slow requests (references, workspace symbols) run on this thread so the
/// main loop stays responsive.
struct Worker {
    tx: Option<Sender<Box<dyn FnOnce() + Send>>>,
    handle: Option<JoinHandle<()>>,
}

impl Worker {
    fn new() -> Worker {
        let (tx, rx) = crossbeam_channel::unbounded::<Box<dyn FnOnce() + Send>>();
        let handle = std::thread::Builder::new()
            .name("requests".into())
            .spawn(move || {
                for job in rx {
                    if catch_unwind(AssertUnwindSafe(job)).is_err() {
                        crate::log_error!("request worker: internal error (recovered)");
                    }
                }
            })
            .ok();
        Worker {
            tx: Some(tx),
            handle,
        }
    }

    fn run(&self, job: Box<dyn FnOnce() + Send>) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(job).is_ok())
    }

    fn stop(&mut self) {
        self.tx.take();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub struct Server {
    conn_tx: Sender<Message>,
    shared: Arc<Shared>,
    docs: Docs,
    parsers: Parsers,
    indexer_tx: Sender<Cmd>,
    indexer: Option<JoinHandle<()>>,
    worker: Worker,
    cancelled: Arc<Mutex<Vec<RequestId>>>,
    cancel_flag: Arc<AtomicBool>,
}

pub fn capabilities(cfg: &Config) -> ServerCapabilities {
    ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::INCREMENTAL),
                will_save: None,
                will_save_wait_until: None,
                save: Some(TextDocumentSyncSaveOptions::SaveOptions(SaveOptions {
                    include_text: Some(false),
                })),
            },
        )),
        definition_provider: Some(OneOf::Left(true)),
        declaration_provider: Some(DeclarationCapability::Simple(true)),
        document_symbol_provider: Some(OneOf::Left(true)),
        workspace_symbol_provider: Some(OneOf::Left(true)),
        references_provider: if cfg.references.enable {
            Some(OneOf::Left(true))
        } else {
            None
        },
        workspace: Some(WorkspaceServerCapabilities {
            workspace_folders: Some(WorkspaceFoldersServerCapabilities {
                supported: Some(true),
                change_notifications: Some(OneOf::Left(true)),
            }),
            file_operations: None,
        }),
        ..Default::default()
    }
}

#[allow(deprecated)]
fn roots_from(init: &InitializeParams) -> Vec<Root> {
    let mut roots = Vec::new();
    if let Some(folders) = &init.workspace_folders {
        for f in folders {
            if let Some(p) = uri_to_path(f.uri.as_str()) {
                roots.push(Root::new(p));
            }
        }
    }
    if roots.is_empty() {
        if let Some(p) = init.root_uri.as_ref().and_then(|u| uri_to_path(u.as_str())) {
            roots.push(Root::new(p));
        }
    }
    roots
}

pub fn run(conn: Connection) -> Result<(), BoxErr> {
    let (id, params) = conn.initialize_start()?;
    let init: InitializeParams = serde_json::from_value(params)?;
    let cfg = Config::from_json(init.initialization_options.clone());
    crate::log::set_level(&cfg.log_level);
    let roots = roots_from(&init);
    crate::log_info!(
        "c-nav-lite-server {} starting; roots: {:?}",
        env!("CARGO_PKG_VERSION"),
        roots
            .iter()
            .map(|r| r.path.display().to_string())
            .collect::<Vec<_>>()
    );
    let result = serde_json::json!({
        "capabilities": capabilities(&cfg),
        "serverInfo": { "name": "c-nav-lite", "version": env!("CARGO_PKG_VERSION") },
    });
    conn.initialize_finish(id, result)?;

    let shared = Arc::new(Shared::new(cfg, roots));
    let (itx, irx) = crossbeam_channel::unbounded();
    let indexer = Indexer::new(shared.clone(), irx, conn.sender.clone()).spawn()?;
    let _ = itx.send(Cmd::Start);
    let mut server = Server {
        conn_tx: conn.sender.clone(),
        shared,
        docs: Docs::default(),
        parsers: Parsers::new(),
        indexer_tx: itx,
        indexer: Some(indexer),
        worker: Worker::new(),
        cancelled: Arc::new(Mutex::new(Vec::new())),
        cancel_flag: Arc::new(AtomicBool::new(false)),
    };
    let r = server.main_loop(&conn);
    server.stop();
    r
}

impl Server {
    fn stop(&mut self) {
        self.shared.request_stop();
        self.cancel_flag.store(true, Ordering::SeqCst);
        let _ = self.indexer_tx.send(Cmd::Shutdown);
        if let Some(h) = self.indexer.take() {
            let _ = h.join();
        }
        self.worker.stop();
    }

    fn main_loop(&mut self, conn: &Connection) -> Result<(), BoxErr> {
        for msg in &conn.receiver {
            match msg {
                Message::Request(req) => {
                    if req.method == "shutdown" {
                        // Stop background work (and write the cache) before
                        // acknowledging, then wait for `exit`.
                        self.stop();
                        conn.handle_shutdown(&req)?;
                        return Ok(());
                    }
                    let id = req.id.clone();
                    let method = req.method.clone();
                    let r = catch_unwind(AssertUnwindSafe(|| self.on_request(req)));
                    if r.is_err() {
                        crate::log_error!("internal error in {method} (recovered)");
                        self.respond_err(id, ErrorCode::InternalError, "internal error");
                    }
                }
                Message::Notification(n) => {
                    if n.method == "exit" {
                        return Ok(());
                    }
                    let method = n.method.clone();
                    if catch_unwind(AssertUnwindSafe(|| self.on_notification(n))).is_err() {
                        crate::log_error!("internal error in {method} (recovered)");
                    }
                }
                Message::Response(_) => {}
            }
        }
        Ok(())
    }

    fn respond(&self, id: RequestId, v: impl serde::Serialize) {
        let r = Response::new_ok(id, v);
        let _ = self.conn_tx.send(Message::Response(r));
    }

    fn respond_err(&self, id: RequestId, code: ErrorCode, msg: &str) {
        let _ = self.conn_tx.send(Message::Response(Response::new_err(
            id,
            code as i32,
            msg.to_string(),
        )));
    }

    fn on_request(&mut self, req: Request) {
        let Request { id, method, params } = req;
        crate::log_debug!("request {method}");
        match method.as_str() {
            GotoDefinition::METHOD | GotoDeclaration::METHOD => {
                let mode = if method == GotoDefinition::METHOD {
                    Mode::Definition
                } else {
                    Mode::Declaration
                };
                let p: lsp_types::GotoDefinitionParams = match serde_json::from_value(params) {
                    Ok(p) => p,
                    Err(e) => {
                        return self.respond_err(id, ErrorCode::InvalidParams, &e.to_string())
                    }
                };
                let uri = p
                    .text_document_position_params
                    .text_document
                    .uri
                    .as_str()
                    .to_string();
                let pos = p.text_document_position_params.position;
                let t = std::time::Instant::now();
                let res = self.goto(&uri, pos, mode);
                crate::log_debug!("{method}: {} result(s) in {:?}", res.len(), t.elapsed());
                if res.is_empty() {
                    self.respond(id, Value::Null);
                } else {
                    self.respond(id, GotoDefinitionResponse::Array(res));
                }
            }
            DocumentSymbolRequest::METHOD => {
                let p: lsp_types::DocumentSymbolParams = match serde_json::from_value(params) {
                    Ok(p) => p,
                    Err(e) => {
                        return self.respond_err(id, ErrorCode::InvalidParams, &e.to_string())
                    }
                };
                let uri = p.text_document.uri.as_str().to_string();
                let key = self.docs.get(&uri).and_then(|d| d.key.clone());
                let Some(an) = self
                    .docs
                    .analysis(&uri, &mut self.parsers, &self.shared.opts)
                else {
                    return self.respond(id, Value::Null);
                };
                let ix = self.shared.read();
                let syms = features::document_symbols(&an, &ix, key.as_deref());
                drop(ix);
                self.respond(id, DocumentSymbolResponse::Nested(syms));
            }
            WorkspaceSymbolRequest::METHOD => {
                let p: WorkspaceSymbolParams = match serde_json::from_value(params) {
                    Ok(p) => p,
                    Err(e) => {
                        return self.respond_err(id, ErrorCode::InvalidParams, &e.to_string())
                    }
                };
                let shared = self.shared.clone();
                let tx = self.conn_tx.clone();
                let max = shared.cfg.workspace_symbol.max_results;
                let cancelled = self.cancelled.clone();
                let flag = self.cancel_flag.clone();
                let rid = id.clone();
                let ok = self.worker.run(Box::new(move || {
                    if take_cancelled(&cancelled, &rid) {
                        let _ = tx.send(cancelled_response(rid));
                        return;
                    }
                    let ix = shared.read();
                    let r = features::workspace_symbols(&ix, &p.query, max, &flag);
                    drop(ix);
                    let _ = tx.send(Message::Response(Response::new_ok(
                        rid,
                        WorkspaceSymbolResponse::Nested(r),
                    )));
                }));
                if !ok {
                    self.respond_err(id, ErrorCode::InternalError, "worker unavailable");
                }
            }
            References::METHOD => {
                if !self.shared.cfg.references.enable {
                    return self.respond(id, Value::Null);
                }
                let p: ReferenceParams = match serde_json::from_value(params) {
                    Ok(p) => p,
                    Err(e) => {
                        return self.respond_err(id, ErrorCode::InvalidParams, &e.to_string())
                    }
                };
                let uri = p
                    .text_document_position
                    .text_document
                    .uri
                    .as_str()
                    .to_string();
                let Some(job) = self.reference_job(
                    &uri,
                    p.text_document_position.position,
                    p.context.include_declaration,
                ) else {
                    return self.respond(id, Value::Null);
                };
                let shared = self.shared.clone();
                let tx = self.conn_tx.clone();
                let cancelled = self.cancelled.clone();
                let flag = self.cancel_flag.clone();
                let rid = id.clone();
                let ok = self.worker.run(Box::new(move || {
                    if take_cancelled(&cancelled, &rid) {
                        let _ = tx.send(cancelled_response(rid));
                        return;
                    }
                    let r = features::references(
                        job,
                        &shared.index,
                        &shared.opts.keywords,
                        shared.cfg.max_file_size(),
                        &flag,
                    );
                    let _ = tx.send(Message::Response(Response::new_ok(rid, r)));
                }));
                if !ok {
                    self.respond_err(id, ErrorCode::InternalError, "worker unavailable");
                }
            }
            "cNavLite/rebuildIndex" => {
                self.shared.abort.store(true, Ordering::SeqCst);
                let _ = self.indexer_tx.send(Cmd::Rebuild);
                self.respond(id, "rebuilding");
            }
            "cNavLite/clearCache" => {
                let _ = self.indexer_tx.send(Cmd::ClearCache(id));
            }
            "cNavLite/stats" => {
                let ix = self.shared.read();
                let st = ix.stats();
                drop(ix);
                let s = self.shared.status();
                self.respond(
                    id,
                    serde_json::json!({
                        "files": st.files,
                        "symbols": st.symbols,
                        "names": st.names,
                        "deadSymbols": st.dead_symbols,
                        "indexBytes": st.heap_bytes,
                        "symbolBytes": st.sym_bytes,
                        "nameBytes": st.name_bytes,
                        "fileBytes": st.file_bytes,
                        "indexing": s.indexing,
                        "done": s.done,
                        "total": s.total,
                        "lastIndexMs": s.last_index_ms as u64,
                        "lastIndexFiles": s.last_index_files,
                        "cacheLoadMs": s.cache_load_ms.map(|v| v as u64),
                        "cacheBytes": s.cache_bytes,
                        "failedFiles": s.failed,
                        "openDocuments": self.docs.docs.len(),
                        "threads": self.shared.cfg.threads,
                        "version": env!("CARGO_PKG_VERSION"),
                    }),
                );
            }
            _ => self.respond_err(id, ErrorCode::MethodNotFound, "method not supported"),
        }
    }

    fn goto(
        &mut self,
        uri: &str,
        pos: lsp_types::Position,
        mode: Mode,
    ) -> Vec<lsp_types::Location> {
        let Some(an) = self
            .docs
            .analysis(uri, &mut self.parsers, &self.shared.opts)
        else {
            return Vec::new();
        };
        let Some(doc) = self.docs.get(uri) else {
            return Vec::new();
        };
        let ix = self.shared.read();
        resolve::goto(
            &ix,
            doc,
            &an,
            pos,
            mode,
            &mut self.parsers,
            &self.shared.opts,
        )
    }

    fn reference_job(
        &mut self,
        uri: &str,
        pos: lsp_types::Position,
        include_declaration: bool,
    ) -> Option<RefJob> {
        let an = self
            .docs
            .analysis(uri, &mut self.parsers, &self.shared.opts)?;
        let doc = self.docs.get(uri)?;
        let offset = doc.offset(pos);
        let word = crate::text::word_at(&an.buf, offset)?;
        let name = an.buf[word.clone()].to_vec();
        // Local variable: only its scope in this document.
        let mut local_range = None;
        if let Some((tref, base)) =
            an.tree_at(offset, doc.lang, &mut self.parsers, &self.shared.opts)
        {
            let tree = tref.get();
            if let Some(n) = tree
                .root_node()
                .descendant_for_byte_range(word.start - base, word.end - base)
            {
                if n.kind() == "identifier"
                    && n.byte_range() == (word.start - base..word.end - base)
                {
                    if let Some(l) = resolve::find_local(n, &an.buf[base..], &name) {
                        local_range = Some(base + l.scope.start_byte()..base + l.scope.end_byte());
                    }
                }
            }
        }
        let current_dir = doc.path.as_deref().and_then(Path::parent).map(path_key);
        let open = self
            .docs
            .docs
            .values()
            .filter(|d| d.uri != uri)
            .filter_map(|d| d.key.clone().map(|k| (k, d.uri.clone(), d.text.clone())))
            .collect();
        Some(RefJob {
            name,
            include_declaration,
            max: self.shared.cfg.references.max_results,
            current: Some((doc.uri.clone(), doc.text.clone())),
            local_range,
            current_key: doc.key.clone(),
            current_dir,
            open,
            roots: self
                .shared
                .filter()
                .roots
                .iter()
                .map(|r| r.path.clone())
                .collect(),
        })
    }

    fn on_notification(&mut self, n: Notification) {
        let Notification { method, params } = n;
        match method.as_str() {
            DidOpenTextDocument::METHOD => {
                if let Ok(p) =
                    serde_json::from_value::<lsp_types::DidOpenTextDocumentParams>(params)
                {
                    let uri = p.text_document.uri.as_str().to_string();
                    self.docs
                        .open(uri.clone(), p.text_document.text, p.text_document.version);
                    if let Some(path) = self.docs.get(&uri).and_then(|d| d.path.clone()) {
                        self.file_changed(vec![path]);
                    }
                }
            }
            DidChangeTextDocument::METHOD => {
                if let Ok(p) =
                    serde_json::from_value::<lsp_types::DidChangeTextDocumentParams>(params)
                {
                    self.docs.change(
                        p.text_document.uri.as_str(),
                        p.text_document.version,
                        p.content_changes,
                    );
                }
            }
            DidCloseTextDocument::METHOD => {
                if let Ok(p) =
                    serde_json::from_value::<lsp_types::DidCloseTextDocumentParams>(params)
                {
                    self.docs.close(p.text_document.uri.as_str());
                }
            }
            DidSaveTextDocument::METHOD => {
                if let Ok(p) =
                    serde_json::from_value::<lsp_types::DidSaveTextDocumentParams>(params)
                {
                    if let Some(path) = uri_to_path(p.text_document.uri.as_str()) {
                        self.file_changed(vec![path]);
                    }
                }
            }
            DidChangeWatchedFiles::METHOD => {
                if let Ok(p) =
                    serde_json::from_value::<lsp_types::DidChangeWatchedFilesParams>(params)
                {
                    let paths: Vec<PathBuf> = p
                        .changes
                        .iter()
                        .filter_map(|c| uri_to_path(c.uri.as_str()))
                        .collect();
                    self.file_changed(paths);
                }
            }
            DidChangeWorkspaceFolders::METHOD => {
                if let Ok(p) =
                    serde_json::from_value::<lsp_types::DidChangeWorkspaceFoldersParams>(params)
                {
                    let mut roots: Vec<Root> = self.shared.filter().roots.clone();
                    for r in &p.event.removed {
                        if let Some(path) = uri_to_path(r.uri.as_str()) {
                            let k = path_key(&path);
                            roots.retain(|x| x.key != k);
                        }
                    }
                    for a in &p.event.added {
                        if let Some(path) = uri_to_path(a.uri.as_str()) {
                            let root = Root::new(path);
                            if !roots.iter().any(|x| x.key == root.key) {
                                roots.push(root);
                            }
                        }
                    }
                    self.shared.abort.store(true, Ordering::SeqCst);
                    let _ = self.indexer_tx.send(Cmd::SetRoots(roots));
                }
            }
            "$/cancelRequest" => {
                if let Ok(p) = serde_json::from_value::<lsp_types::CancelParams>(params) {
                    let id: RequestId = match p.id {
                        lsp_types::NumberOrString::Number(n) => n.into(),
                        lsp_types::NumberOrString::String(s) => s.into(),
                    };
                    if let Ok(mut c) = self.cancelled.lock() {
                        c.push(id);
                        if c.len() > 256 {
                            c.drain(..128);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn file_changed(&self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            let _ = self.indexer_tx.send(Cmd::Changed(paths));
        }
    }
}

fn take_cancelled(c: &Mutex<Vec<RequestId>>, id: &RequestId) -> bool {
    match c.lock() {
        Ok(mut v) => match v.iter().position(|x| x == id) {
            Some(i) => {
                v.remove(i);
                true
            }
            None => false,
        },
        Err(_) => false,
    }
}

fn cancelled_response(id: RequestId) -> Message {
    Message::Response(Response::new_err(
        id,
        ErrorCode::RequestCanceled as i32,
        "cancelled".into(),
    ))
}
