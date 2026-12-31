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
use crate::docs::{Analysis, Docs, LiveDoc};
use crate::extract::Parsers;
use crate::features::{self, FallbackJob, RefJob};
use crate::hover;
use crate::indexer::{Cmd, Indexer, Shared};
use crate::resolve::{self, Member, Mode};
use crate::scan::{self, Root};
use crate::symbols::SymKind;
use crate::uri::{path_key, uri_to_path};

type BoxErr = Box<dyn std::error::Error + Send + Sync>;

type Job = Box<dyn FnOnce(&AtomicBool) -> Value + Send>;

/// Cancellation state shared by the main loop and a worker.
#[derive(Default)]
struct Cancel {
    /// Requests to skip, reported by `$/cancelRequest`.
    ids: Vec<RequestId>,
    /// The request being worked on and its flag.
    running: Option<(RequestId, Arc<AtomicBool>)>,
    stopping: bool,
}

/// Requests that search the index or read files run on a thread of their own
/// so the main loop stays responsive. Every request gets exactly one answer,
/// also when it is cancelled or fails.
struct Worker {
    tx: Option<Sender<(RequestId, Job)>>,
    handle: Option<JoinHandle<()>>,
    cancel: Arc<Mutex<Cancel>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Worker {
    fn new(name: &str, out: Sender<Message>) -> Worker {
        let (tx, rx) = crossbeam_channel::unbounded::<(RequestId, Job)>();
        let cancel = Arc::new(Mutex::new(Cancel::default()));
        let shared = cancel.clone();
        let handle = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                for (id, job) in rx {
                    let flag = {
                        let mut c = lock(&shared);
                        let skip = c.stopping || c.ids.contains(&id);
                        let flag = Arc::new(AtomicBool::new(skip));
                        c.running = Some((id.clone(), flag.clone()));
                        flag
                    };
                    let result = if flag.load(Ordering::Relaxed) {
                        Ok(Value::Null)
                    } else {
                        catch_unwind(AssertUnwindSafe(|| job(&flag)))
                    };
                    {
                        let mut c = lock(&shared);
                        c.running = None;
                        c.ids.retain(|x| *x != id);
                    }
                    let answer = match result {
                        _ if flag.load(Ordering::Relaxed) => {
                            let code = ErrorCode::RequestCanceled as i32;
                            Response::new_err(id, code, "cancelled".into())
                        }
                        Ok(v) => Response::new_ok(id, v),
                        Err(_) => {
                            crate::log_error!("request worker: internal error (recovered)");
                            let code = ErrorCode::InternalError as i32;
                            Response::new_err(id, code, "internal error".into())
                        }
                    };
                    let _ = out.send(Message::Response(answer));
                }
            })
            .ok();
        Worker {
            tx: handle.is_some().then_some(tx),
            handle,
            cancel,
        }
    }

    /// Queue a job; without a worker thread it runs right here.
    fn run(&self, out: &Sender<Message>, id: RequestId, job: Job) {
        if let Some(tx) = &self.tx {
            let _ = tx.send((id, job));
        } else {
            let v = job(&AtomicBool::new(false));
            let _ = out.send(Message::Response(Response::new_ok(id, v)));
        }
    }

    fn cancel(&self, id: &RequestId) {
        let mut c = lock(&self.cancel);
        match &c.running {
            Some((r, flag)) if r == id => flag.store(true, Ordering::Relaxed),
            _ => {
                // Most of these were answered long ago.
                if c.ids.len() >= 256 {
                    c.ids.drain(..128);
                }
                c.ids.push(id.clone());
            }
        }
    }

    fn stop(&mut self) {
        {
            let mut c = lock(&self.cancel);
            c.stopping = true;
            if let Some((_, flag)) = &c.running {
                flag.store(true, Ordering::Relaxed);
            }
        }
        self.tx.take();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn to_value(v: impl serde::Serialize) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

pub struct Server {
    conn_tx: Sender<Message>,
    shared: Arc<Shared>,
    /// The workspace folders as of now (the indexer may still be busy with
    /// an older set).
    roots: Vec<Root>,
    docs: Docs,
    parsers: Parsers,
    indexer_tx: Sender<Cmd>,
    indexer: Option<JoinHandle<()>>,
    /// Slow searches: references, workspace symbols.
    search: Worker,
    /// Short ones that read files: hover, definition fallback.
    quick: Worker,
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

    let shared = Arc::new(Shared::new(cfg, roots.clone()));
    let (itx, irx) = crossbeam_channel::unbounded();
    let indexer = Indexer::new(shared.clone(), irx, conn.sender.clone()).spawn()?;
    let _ = itx.send(Cmd::Start);
    let mut server = Server {
        conn_tx: conn.sender.clone(),
        shared,
        roots,
        docs: Docs::default(),
        parsers: Parsers::new(),
        indexer_tx: itx,
        indexer: Some(indexer),
        search: Worker::new("search", conn.sender.clone()),
        quick: Worker::new("quick", conn.sender.clone()),
        hover_cache: Arc::new(Mutex::new(hover::Cache::default())),
    };
    let r = server.main_loop(&conn);
    server.stop();
    r
}

impl Server {
    fn stop(&mut self) {
        self.shared.request_stop();
        let _ = self.indexer_tx.send(Cmd::Shutdown);
        self.quick.stop();
        self.search.stop();
        if let Some(h) = self.indexer.take() {
            let _ = h.join();
        }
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
                let (res, member) = self.goto(&uri, pos, mode);
                crate::log_debug!("{method}: {} result(s) in {:?}", res.len(), t.elapsed());
                if (res.is_empty() || matches!(member, Member::Missing(_)))
                    && mode == Mode::Definition
                    && self.shared.cfg.definition_fallback
                {
                    if let Some(mut job) = self.fallback_job(&uri, pos) {
                        if let Member::Missing(types) = member {
                            job.member = Some(types);
                        }
                        job.others = res;
                        return self.run_fallback(id, job);
                    }
                }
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
                let live = self.live_docs(None, &[b""], false);
                self.search.run(
                    &self.conn_tx,
                    id,
                    Box::new(move |flag| {
                        let max = shared.cfg.workspace_symbol.max_results;
                        let ix = shared.read();
                        let r = features::workspace_symbols(&ix, &live, &p.query, max, flag);
                        drop(ix);
                        to_value(WorkspaceSymbolResponse::Nested(r))
                    }),
                );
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
                self.search.run(
                    &self.conn_tx,
                    id,
                    Box::new(move |flag| {
                        to_value(features::references(
                            job,
                            &shared.index,
                            &shared.opts.keywords,
                            shared.cfg.max_file_size(),
                            flag,
                        ))
                    }),
                );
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
                let live = self.live_docs(None, &[name.as_bytes()], true);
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
                let uri = p.item.uri.as_str();
                let key = uri_to_path(uri).map(|p| path_key(&p));
                // The document of the item itself, when open.
                let doc = self
                    .docs
                    .analysis(uri, &mut self.parsers, &self.shared.opts)
                    .filter(|a| a.symbols.is_some())
                    .map(|analysis| LiveDoc {
                        key: key.clone().unwrap_or_default(),
                        uri: uri.to_string(),
                        analysis,
                    });
                let ix = self.shared.read();
                let callees = calls::callees(&ix, doc.as_ref(), key.as_deref(), &name);
                drop(ix);
                let words: Vec<&[u8]> = callees.iter().map(|c| &c.0[..]).collect();
                let mut live = self.live_docs(Some(uri), &words, true);
                live.extend(doc);
                let ix = self.shared.read();
                let r = calls::outgoing(&ix, &live, key.as_deref(), callees);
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
    ) -> (Vec<lsp_types::Location>, Member) {
        let none = (Vec::new(), Member::Unknown);
        let Some((an, others)) = self.analysis_at(uri, pos) else {
            return none;
        };
        let Some(doc) = self.docs.get(uri) else {
            return none;
        };
        let ix = self.shared.read();
        let q = resolve::Query {
            ix: &ix,
            doc,
            an: &an,
            others: &others,
            pos,
            mode,
        };
        resolve::goto(&q, &mut self.parsers, &self.shared.opts)
    }

    /// Open documents whose symbols must be taken from their live text.
    fn live_docs(&mut self, except: Option<&str>, words: &[&[u8]], outside: bool) -> Vec<LiveDoc> {
        let ix = self.shared.read();
        self.docs.live(
            &ix,
            except,
            words,
            outside,
            &mut self.parsers,
            &self.shared.opts,
        )
    }

    /// Analysis of the document, and of the other live documents that
    /// contain the word at `pos`.
    fn analysis_at(
        &mut self,
        uri: &str,
        pos: lsp_types::Position,
    ) -> Option<(Arc<Analysis>, Vec<LiveDoc>)> {
        let an = self
            .docs
            .analysis(uri, &mut self.parsers, &self.shared.opts)?;
        let doc = self.docs.get(uri)?;
        let text = doc.text.clone();
        let word = crate::text::word_at(text.as_bytes(), doc.offset(pos));
        let others = match word {
            Some(w) => self.live_docs(Some(uri), &[&text.as_bytes()[w]], false),
            None => Vec::new(),
        };
        Some((an, others))
    }

    /// `dir/file.c:12`, relative to the workspace folder holding the file.
    fn location_label(&self, path: &Path, line: u32) -> String {
        let rel = self
            .roots
            .iter()
            .filter_map(|r| r.relative(path))
            .min_by_key(|p| p.as_os_str().len())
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
            roots: self.roots.clone(),
            def_macros: self.shared.opts.def_macros.clone(),
            member: None,
            others: Vec::new(),
        })
    }

    fn run_fallback(&self, id: RequestId, job: FallbackJob) {
        let shared = self.shared.clone();
        self.quick.run(
            &self.conn_tx,
            id,
            Box::new(move |flag| {
                let r = features::fallback_definitions(
                    job,
                    &shared.index,
                    &shared.opts.keywords,
                    shared.cfg.max_file_size(),
                    flag,
                );
                if r.is_empty() {
                    Value::Null
                } else {
                    to_value(GotoDefinitionResponse::Array(r))
                }
            }),
        );
    }

    fn hover(&mut self, id: RequestId, uri: &str, pos: lsp_types::Position) {
        let Some((an, others)) = self.analysis_at(uri, pos) else {
            return self.respond(id, Value::Null);
        };
        let Some(doc) = self.docs.get(uri) else {
            return self.respond(id, Value::Null);
        };
        let lang = if an.lang == crate::extract::Lang::Cpp {
            "cpp"
        } else {
            "c"
        };
        let ix = self.shared.read();
        let q = resolve::Query {
            ix: &ix,
            doc,
            an: &an,
            others: &others,
            pos,
            mode: Mode::Definition,
        };
        let outcome = resolve::analyze(&q, &mut self.parsers, &self.shared.opts);
        let lsp_range = |a: usize, b: usize| {
            let raw = doc.text.as_bytes();
            let (sl, sc) = an.li.position(raw, a);
            let (el, ec) = an.li.position(raw, b);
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
                let (line, _) = an.li.position(bytes, name);
                let label = match &doc.path {
                    Some(p) => self.location_label(p, line),
                    None => format!("line {}", line + 1),
                };
                let w = crate::text::word_at(bytes, name).unwrap_or(name..name);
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
                        doc.stamp,
                        doc.path.clone(),
                    ),
                    Some(f) => match self.docs.by_key(&f.key) {
                        Some(d) => (
                            HoverSource::Text(d.text.clone()),
                            d.uri.clone(),
                            d.stamp,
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
        let roots = self.roots.clone();
        let max = self.shared.cfg.max_file_size();
        let cache = self.hover_cache.clone();
        let lang = lang.to_string();
        let job = move |_: &AtomicBool| {
            let known = lock(&cache).get(&cache_key, stamp);
            let snip = known.or_else(|| {
                let w = match &source {
                    HoverSource::Text(t) => hover::window_from_bytes(t.as_bytes(), target.line),
                    HoverSource::File(p) if scan::readable(p, &roots, max) => {
                        hover::window_from_file(p, max, target.line).ok()?
                    }
                    HoverSource::File(_) => return None,
                };
                let s = Arc::new(hover::snippet(&w, &target)?);
                lock(&cache).put(cache_key, stamp, s.clone());
                Some(s)
            });
            snip.map_or(Value::Null, |s| {
                to_value(Hover {
                    contents: HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: hover::render(&s, &lang, &label, more),
                    }),
                    range: Some(range),
                })
            })
        };
        self.quick.run(&self.conn_tx, id, Box::new(job));
    }

    fn prepare_call_hierarchy(
        &mut self,
        uri: &str,
        pos: lsp_types::Position,
    ) -> Vec<lsp_types::CallHierarchyItem> {
        let Some((an, others)) = self.analysis_at(uri, pos) else {
            return Vec::new();
        };
        let Some(doc) = self.docs.get(uri) else {
            return Vec::new();
        };
        let ix = self.shared.read();
        let q = resolve::Query {
            ix: &ix,
            doc,
            an: &an,
            others: &others,
            pos,
            mode: Mode::Definition,
        };
        let outcome = resolve::analyze(&q, &mut self.parsers, &self.shared.opts);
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
            picked = resolve::rank(all, resolve::Ctx::Ident, Mode::Definition, false);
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
        let mut local_range = resolve::macro_param(raw, word.start, &name).map(|p| p.1);
        let tree = match local_range {
            Some(_) => None,
            None => an.tree_at(offset, &mut self.parsers, &self.shared.opts),
        };
        if let Some((tref, base)) = tree {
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
                let local = local.filter(|l| !l.external);
                if let Some(l) = local {
                    local_range = Some(base + l.scope.start_byte()..base + l.scope.end_byte());
                }
            }
        }
        let current_dir = doc.path.as_deref().and_then(Path::parent).map(path_key);
        let current = Some((doc.uri.clone(), doc.text.clone()));
        let current_key = doc.key.clone();
        let open = self
            .docs
            .docs
            .values()
            .filter(|d| d.uri != uri)
            .filter_map(|d| d.key.clone().map(|k| (k, d.uri.clone(), d.text.clone())))
            .collect();
        let live = if include_declaration || local_range.is_some() {
            Vec::new()
        } else {
            self.live_docs(None, &[&name], false)
        };
        let live_decls = live
            .iter()
            .flat_map(|d| {
                let fs = d.analysis.symbols.as_ref();
                let id = fs.and_then(|fs| fs.strings.get(&name));
                fs.into_iter()
                    .flat_map(|fs| fs.syms.iter())
                    .filter(move |s| Some(s.name) == id && s.kind != SymKind::Call)
                    .map(|s| (d.key.clone(), s.line, s.col))
            })
            .collect();
        Some(RefJob {
            name,
            include_declaration,
            max: self.shared.cfg.references.max_results,
            current,
            local_range,
            current_key,
            current_dir,
            open,
            live_decls,
            live_keys: live.into_iter().map(|d| d.key).collect(),
            roots: self.roots.clone(),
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
                    self.docs.saved(p.text_document.uri.as_str());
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
                    let roots = &mut self.roots;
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
                    let _ = self.indexer_tx.send(Cmd::SetRoots(self.roots.clone()));
                }
            }
            "$/cancelRequest" => {
                if let Ok(p) = serde_json::from_value::<lsp_types::CancelParams>(params) {
                    let id: RequestId = match p.id {
                        lsp_types::NumberOrString::Number(n) => n.into(),
                        lsp_types::NumberOrString::String(s) => s.into(),
                    };
                    self.search.cancel(&id);
                    self.quick.cancel(&id);
                }
            }
            _ => {}
        }
    }

    fn file_changed(&self, mut paths: Vec<PathBuf>) {
        // Build outputs, `.git`, ...: not worth waking up the indexer.
        let filter = self.shared.filter();
        paths.retain(|p| filter.may_matter(p));
        drop(filter);
        if !paths.is_empty() {
            let _ = self.indexer_tx.send(Cmd::Changed(paths));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn answer(rx: &crossbeam_channel::Receiver<Message>) -> (RequestId, Result<Value, i32>) {
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Message::Response(r)) => (r.id, r.result.ok_or(r.error.map_or(0, |e| e.code))),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn every_request_gets_exactly_one_answer() {
        let (out, rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new("test", out.clone());
        let (started_tx, started) = crossbeam_channel::bounded(1);
        // Runs until it is cancelled.
        w.run(
            &out,
            1.into(),
            Box::new(move |flag| {
                let _ = started_tx.send(());
                while !flag.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Value::Null
            }),
        );
        w.run(&out, 2.into(), Box::new(|_| unreachable!("cancelled")));
        w.run(&out, 3.into(), Box::new(|_| panic!("a bug (expected)")));
        w.run(&out, 4.into(), Box::new(|_| serde_json::json!("done")));
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        w.cancel(&2.into());
        w.cancel(&1.into());
        let cancelled = ErrorCode::RequestCanceled as i32;
        assert_eq!(answer(&rx), (1.into(), Err(cancelled)));
        assert_eq!(answer(&rx), (2.into(), Err(cancelled)));
        assert_eq!(
            answer(&rx),
            (3.into(), Err(ErrorCode::InternalError as i32))
        );
        assert_eq!(answer(&rx), (4.into(), Ok("done".into())));
        w.stop();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn stopping_does_not_wait_for_long_searches() {
        let (out, rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new("test", out.clone());
        for i in 0..3 {
            w.run(
                &out,
                i.into(),
                Box::new(|flag| {
                    while !flag.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Value::Null
                }),
            );
        }
        w.stop();
        assert_eq!(rx.try_iter().count(), 3);
    }

    #[test]
    fn works_without_a_thread() {
        let (out, rx) = crossbeam_channel::unbounded();
        let w = Worker {
            tx: None,
            handle: None,
            cancel: Arc::default(),
        };
        w.run(&out, 7.into(), Box::new(|_| serde_json::json!(1)));
        assert_eq!(answer(&rx), (7.into(), Ok(1.into())));
    }
}
