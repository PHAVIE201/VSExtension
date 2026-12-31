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
    CallHierarchyIncomingCalls, CallHierarchyOutgoingCalls, CallHierarchyPrepare,
    DocumentSymbolRequest, GotoDeclaration, GotoDefinition, HoverRequest, References, Request as _,
    WorkspaceSymbolRequest,
};
use lsp_types::{
    CallHierarchyServerCapability, DeclarationCapability, DocumentSymbolResponse,
    GotoDefinitionResponse, Hover, HoverContents, HoverProviderCapability, InitializeParams,
    MarkupContent, MarkupKind, OneOf, ReferenceParams, SaveOptions, ServerCapabilities,
    TextDocumentSyncCapability, TextDocumentSyncKind, TextDocumentSyncOptions,
    TextDocumentSyncSaveOptions, WorkspaceFoldersServerCapabilities, WorkspaceServerCapabilities,
    WorkspaceSymbolParams, WorkspaceSymbolResponse,
};
use serde_json::Value;

use crate::calls;
use crate::config::Config;
use crate::docs::Docs;
use crate::extract::Parsers;
use crate::features::{self, FallbackJob, RefJob};
use crate::hover;
use crate::indexer::{Cmd, Indexer, Shared};
use crate::resolve::{self, Mode};
use crate::scan::Root;
use crate::symbols::SymKind;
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
    hover_cache: Arc<Mutex<hover::Cache>>,
}

/// Where the text shown in a hover comes from.
enum HoverSource {
    Text(Arc<String>),
    File(PathBuf),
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
        hover_provider: cfg
            .hover
            .enable
            .then_some(HoverProviderCapability::Simple(true)),
        call_hierarchy_provider: cfg
            .call_hierarchy
            .enable
            .then_some(CallHierarchyServerCapability::Simple(true)),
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
        hover_cache: Arc::new(Mutex::new(hover::Cache::default())),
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
                    if mode == Mode::Definition && self.shared.cfg.definition_fallback {
                        if let Some(job) = self.fallback_job(&uri, pos) {
                            return self.run_fallback(id, job);
                        }
                    }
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
            HoverRequest::METHOD => {
                if !self.shared.cfg.hover.enable {
                    return self.respond(id, Value::Null);
                }
                let p: lsp_types::HoverParams = match serde_json::from_value(params) {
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
                self.hover(id, &uri, p.text_document_position_params.position);
            }
            CallHierarchyPrepare::METHOD => {
                if !self.shared.cfg.call_hierarchy.enable {
                    return self.respond(id, Value::Null);
                }
                let p: lsp_types::CallHierarchyPrepareParams = match serde_json::from_value(params)
                {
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
                let items =
                    self.prepare_call_hierarchy(&uri, p.text_document_position_params.position);
                if items.is_empty() {
                    self.respond(id, Value::Null);
                } else {
                    self.respond(id, items);
                }
            }
            CallHierarchyIncomingCalls::METHOD => {
                let p: lsp_types::CallHierarchyIncomingCallsParams =
                    match serde_json::from_value(params) {
                        Ok(p) => p,
                        Err(e) => {
                            return self.respond_err(id, ErrorCode::InvalidParams, &e.to_string())
                        }
                    };
                let name = calls::item_name(&p.item);
                let live = self.docs.live_docs();
                let ix = self.shared.read();
                let r = calls::incoming(&ix, &live, &name);
                drop(ix);
                self.respond(id, r);
            }
            CallHierarchyOutgoingCalls::METHOD => {
                let p: lsp_types::CallHierarchyOutgoingCallsParams =
                    match serde_json::from_value(params) {
                        Ok(p) => p,
                        Err(e) => {
                            return self.respond_err(id, ErrorCode::InvalidParams, &e.to_string())
                        }
                    };
                let name = calls::item_name(&p.item);
                let uri = p.item.uri.as_str().to_string();
                let key = uri_to_path(&uri).map(|p| path_key(&p));
                let live = self.docs.live_docs();
                let ix = self.shared.read();
                let r = calls::outgoing(&ix, &live, &uri, key.as_deref(), &name);
                drop(ix);
                self.respond(id, r);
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
                        "calls": st.calls,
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

    fn root_paths(&self) -> Vec<PathBuf> {
        self.shared
            .filter()
            .roots
            .iter()
            .map(|r| r.path.clone())
            .collect()
    }

    /// `dir/file.c:12`, relative to the workspace folder holding the file.
    fn location_label(&self, path: &Path, line: u32) -> String {
        let filter = self.shared.filter();
        let rel = filter
            .roots
            .iter()
            .find_map(|r| path.strip_prefix(&r.path).ok())
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| {
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
        format!("{rel}:{}", line + 1)
    }

    fn fallback_job(&mut self, uri: &str, pos: lsp_types::Position) -> Option<FallbackJob> {
        let doc = self.docs.get(uri)?;
        let text = doc.text.clone();
        let offset = doc.offset(pos);
        let word = crate::text::word_at(text.as_bytes(), offset)?;
        let name = text.as_bytes()[word.clone()].to_vec();
        if features::is_keyword(&name)
            || !features::is_code_identifier(
                text.as_bytes(),
                word.start,
                &self.shared.opts.keywords,
            )
        {
            return None;
        }
        let open = self
            .docs
            .docs
            .values()
            .filter(|d| d.uri != uri)
            .filter_map(|d| d.key.clone().map(|k| (k, d.uri.clone(), d.text.clone())))
            .collect();
        Some(FallbackJob {
            name,
            current: Some((doc.uri.clone(), text)),
            current_key: doc.key.clone(),
            current_dir: doc.path.as_deref().and_then(Path::parent).map(path_key),
            open,
            roots: self.root_paths(),
            def_macros: self.shared.opts.def_macros.clone(),
        })
    }

    fn run_fallback(&self, id: RequestId, job: FallbackJob) {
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
            let r = features::fallback_definitions(
                job,
                &shared.index,
                &shared.opts.keywords,
                shared.cfg.max_file_size(),
                &flag,
            );
            let v = if r.is_empty() {
                Value::Null
            } else {
                serde_json::to_value(GotoDefinitionResponse::Array(r)).unwrap_or(Value::Null)
            };
            let _ = tx.send(Message::Response(Response::new_ok(rid, v)));
        }));
        if !ok {
            self.respond(id, Value::Null);
        }
    }

    fn hover(&mut self, id: RequestId, uri: &str, pos: lsp_types::Position) {
        let Some(an) = self
            .docs
            .analysis(uri, &mut self.parsers, &self.shared.opts)
        else {
            return self.respond(id, Value::Null);
        };
        let Some(doc) = self.docs.get(uri) else {
            return self.respond(id, Value::Null);
        };
        let lang = if doc.lang == crate::extract::Lang::Cpp {
            "cpp"
        } else {
            "c"
        };
        let ix = self.shared.read();
        let outcome = resolve::analyze(
            &ix,
            doc,
            &an,
            pos,
            Mode::Definition,
            &mut self.parsers,
            &self.shared.opts,
        );
        let lsp_range = |a: usize, b: usize| {
            let (sl, sc) = an.li.position(&an.buf, a);
            let (el, ec) = an.li.position(&an.buf, b);
            lsp_types::Range::new(
                lsp_types::Position::new(sl, sc),
                lsp_types::Position::new(el, ec),
            )
        };
        let (cand, word, more) = match outcome {
            resolve::Outcome::Local { name, decl } => {
                // Local variable / parameter / label: its declaration text.
                let bytes = doc.text.as_bytes();
                let d = &bytes[decl.start.min(bytes.len())..decl.end.min(bytes.len())];
                let mut lines: Vec<&str> = Vec::new();
                let text = crate::text::lossy(d);
                for l in text.lines().take(hover::MAX_CODE_LINES) {
                    lines.push(l);
                }
                let s = hover::Snippet {
                    code: lines.join("\n").trim().to_string(),
                    note: Some("local".into()),
                };
                let (line, _) = an.li.position(&an.buf, name);
                let label = match &doc.path {
                    Some(p) => self.location_label(p, line),
                    None => format!("line {}", line + 1),
                };
                let w = crate::text::word_at(&an.buf, name).unwrap_or(name..name);
                let range = Some(lsp_range(w.start, w.end));
                drop(ix);
                return self.respond(
                    id,
                    Hover {
                        contents: HoverContents::Markup(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value: hover::render(&s, lang, &label, 0),
                        }),
                        range,
                    },
                );
            }
            resolve::Outcome::Cands {
                cands, word, name, ..
            } if !cands.is_empty() => {
                let more = cands.len() - 1;
                let c = &cands[0];
                let t = hover::Target {
                    kind: c.kind,
                    def: c.def,
                    line: c.line,
                    col: c.col,
                    name: name.clone(),
                    container: c.container.to_vec(),
                };
                let src = match c.file {
                    None => (
                        HoverSource::Text(doc.text.clone()),
                        doc.uri.clone(),
                        doc.version as u64,
                        doc.path.clone(),
                    ),
                    Some(f) => match self.docs.by_key(&f.key) {
                        Some(d) => (
                            HoverSource::Text(d.text.clone()),
                            d.uri.clone(),
                            d.version as u64,
                            d.path.clone(),
                        ),
                        None => (
                            HoverSource::File(PathBuf::from(&f.path)),
                            f.key.clone(),
                            f.mtime.wrapping_mul(1_000_003) ^ f.size,
                            Some(PathBuf::from(&f.path)),
                        ),
                    },
                };
                (Some((t, src)), word, more)
            }
            _ => (None, 0..0, 0),
        };
        drop(ix);
        let Some((target, (source, key, stamp, path))) = cand else {
            return self.respond(id, Value::Null);
        };
        let range = lsp_range(word.start, word.end);
        let label = path
            .as_deref()
            .map(|p| self.location_label(p, target.line))
            .unwrap_or_else(|| format!("line {}", target.line + 1));
        let cache_key = format!(
            "{key}\u{0}{}\u{0}{}\u{0}{}",
            target.line, target.col, target.kind as u8
        );
        let roots = self.root_paths();
        let max = self.shared.cfg.max_file_size();
        let cache = self.hover_cache.clone();
        let tx = self.conn_tx.clone();
        let cancelled = self.cancelled.clone();
        let rid = id.clone();
        let lang = lang.to_string();
        let ok = self.worker.run(Box::new(move || {
            if take_cancelled(&cancelled, &rid) {
                let _ = tx.send(cancelled_response(rid));
                return;
            }
            let lock = |c: &Mutex<hover::Cache>| {
                c.lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&cache_key, stamp)
            };
            let snip = match lock(&cache) {
                Some(s) => Some(s),
                None => {
                    let w = match &source {
                        HoverSource::Text(t) => {
                            Some(hover::window_from_bytes(t.as_bytes(), target.line))
                        }
                        HoverSource::File(p) => {
                            let roots = features::canonical_roots(&roots);
                            if features::file_readable(p, &roots, max) {
                                std::fs::File::open(p)
                                    .and_then(|f| hover::window_from_reader(f, target.line))
                                    .ok()
                            } else {
                                None
                            }
                        }
                    };
                    let s = w.and_then(|w| hover::snippet(&w, &target)).map(Arc::new);
                    if let Some(s) = &s {
                        cache.lock().unwrap_or_else(|p| p.into_inner()).put(
                            cache_key,
                            stamp,
                            s.clone(),
                        );
                    }
                    s
                }
            };
            let v = match snip {
                Some(s) => serde_json::to_value(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: hover::render(&s, &lang, &label, more),
                    }),
                    range: Some(range),
                })
                .unwrap_or(Value::Null),
                None => Value::Null,
            };
            let _ = tx.send(Message::Response(Response::new_ok(rid, v)));
        }));
        if !ok {
            self.respond(id, Value::Null);
        }
    }

    fn prepare_call_hierarchy(
        &mut self,
        uri: &str,
        pos: lsp_types::Position,
    ) -> Vec<lsp_types::CallHierarchyItem> {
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
        let outcome = resolve::analyze(
            &ix,
            doc,
            &an,
            pos,
            Mode::Definition,
            &mut self.parsers,
            &self.shared.opts,
        );
        let resolve::Outcome::Cands {
            resolver,
            name,
            cands,
            ..
        } = outcome
        else {
            return Vec::new();
        };
        let callable = |c: &resolve::Cand| {
            c.kind == SymKind::Function || (c.kind == SymKind::MacroDecl && c.def)
        };
        let mut picked: Vec<resolve::Cand> = cands.into_iter().filter(callable).collect();
        if picked.is_empty() {
            // Something else ranked first (a macro, a variable): look for
            // functions with that name.
            let all: Vec<resolve::Cand> = resolver
                .lookup(&name)
                .into_iter()
                .filter(callable)
                .collect();
            picked = resolve::rank(all, resolve::Ctx::Ident, Mode::Definition);
        }
        picked
            .iter()
            .filter_map(|c| {
                let l = resolver.location(c)?;
                let detail = match c.file {
                    Some(f) => Path::new(&f.path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    None => doc
                        .path
                        .as_deref()
                        .and_then(Path::file_name)
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                };
                Some(calls::item(&name, l.uri, c.line, c.col, detail))
            })
            .take(calls::MAX_ITEMS)
            .collect()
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
        // As written, not neutralized: macros can be searched as well.
        let raw = doc.text.as_bytes();
        let word = crate::text::word_at(raw, offset)?;
        let name = raw[word.clone()].to_vec();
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
                let chunk = &an.buf[base..];
                let exact = n.byte_range() == (word.start - base..word.end - base);
                let local = if an.buf[word.clone()] != name[..] {
                    resolve::find_local_at(n, word.start - base, chunk, &name)
                } else if n.kind() == "identifier" && exact {
                    resolve::find_local(n, chunk, &name)
                } else {
                    None
                };
                if let Some(l) = local {
                    local_range = Some(base + l.scope.start_byte()..base + l.scope.end_byte());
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
