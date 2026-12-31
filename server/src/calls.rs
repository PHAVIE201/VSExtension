//! Call hierarchy, by name: call sites (`Call` symbols: callee name +
//! calling function) are recorded by the extractor for plain identifier
//! calls `f(...)`; calls through pointers or struct fields are not recorded.

use std::path::Path;

use lsp_types::{
    CallHierarchyIncomingCall, CallHierarchyItem, CallHierarchyOutgoingCall, Position, Range,
    SymbolKind, Uri,
};

use crate::docs::LiveDoc;
use crate::index::{FileRec, Index};
use crate::resolve::make_uri;
use crate::symbols::SymKind;
use crate::text::{lossy, utf16_len};
use crate::uri::path_to_uri;

/// Most items returned per level.
pub const MAX_ITEMS: usize = 200;
/// Most call ranges listed per item.
const MAX_RANGES: usize = 64;

fn range(line: u32, col: u32, len: u32) -> Range {
    Range::new(Position::new(line, col), Position::new(line, col + len))
}

pub fn item(name: &[u8], uri: Uri, line: u32, col: u32, detail: String) -> CallHierarchyItem {
    let r = range(line, col, utf16_len(name) as u32);
    CallHierarchyItem {
        name: lossy(name),
        kind: SymbolKind::FUNCTION,
        tags: None,
        detail: Some(detail),
        uri,
        range: r,
        selection_range: r,
        data: Some(serde_json::json!({ "name": lossy(name) })),
    }
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn file_uri(f: &FileRec) -> Option<Uri> {
    make_uri(&path_to_uri(Path::new(&f.path)))
}

fn is_callable(k: SymKind, def: bool) -> bool {
    k == SymKind::Function || (k == SymKind::MacroDecl && def)
}

/// Name of the function an item stands for.
pub fn item_name(it: &CallHierarchyItem) -> String {
    it.data
        .as_ref()
        .and_then(|d| d.get("name"))
        .and_then(|n| n.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| it.name.clone())
}

/// Definition of `caller` in a file of the index, nearest above `line`.
fn caller_in_index(ix: &Index, file: &FileRec, caller: u32, line: u32) -> Option<(u32, u32)> {
    let mut best: Option<(u32, u32)> = None;
    for i in ix.lookup_id(caller) {
        let Some(s) = ix.syms.get(i) else { continue };
        if !is_callable(s.kind(), s.def()) || !s.def() {
            continue;
        }
        if ix.file_of(i).map(|f| f.key.as_str()) != Some(file.key.as_str()) {
            continue;
        }
        let cand = (s.line(), s.col());
        best = match best {
            None => Some(cand),
            Some(b) if (cand.0 <= line && (b.0 > line || cand.0 > b.0)) => Some(cand),
            b => b,
        };
    }
    best
}

struct Group {
    sort: (String, u32),
    caller: Vec<u8>,
    uri: Option<Uri>,
    detail: String,
    at: Option<(u32, u32)>,
    ranges: Vec<Range>,
}

/// Functions that call `name`.
pub fn incoming(ix: &Index, live: &[LiveDoc], name: &str) -> Vec<CallHierarchyIncomingCall> {
    let nb = name.as_bytes();
    let len = utf16_len(nb) as u32;
    let mut groups: Vec<Group> = Vec::new();
    let find = |groups: &mut Vec<Group>, key: &str, caller: &[u8]| -> usize {
        match groups
            .iter()
            .position(|g| g.sort.0 == key && g.caller == caller)
        {
            Some(i) => i,
            None => {
                groups.push(Group {
                    sort: (key.to_string(), u32::MAX),
                    caller: caller.to_vec(),
                    uri: None,
                    detail: String::new(),
                    at: None,
                    ranges: Vec::new(),
                });
                groups.len() - 1
            }
        }
    };
    for i in ix.lookup(nb) {
        let Some(s) = ix.syms.get(i) else { continue };
        if s.kind() != SymKind::Call {
            continue;
        }
        let Some(f) = ix.file_of(i) else { continue };
        if live.iter().any(|d| d.is(f)) {
            continue;
        }
        if groups.len() >= MAX_ITEMS * 4 {
            break;
        }
        let caller = ix.name_str(s.container());
        let g = find(&mut groups, &f.key, caller);
        let gr = &mut groups[g];
        if gr.uri.is_none() {
            gr.uri = file_uri(f);
            gr.detail = file_name(&f.path);
            gr.at = caller_in_index(ix, f, s.container(), s.line());
        }
        gr.sort.1 = gr.sort.1.min(s.line());
        if gr.ranges.len() < MAX_RANGES {
            gr.ranges.push(range(s.line(), s.col(), len));
        }
    }
    for d in live {
        let Some(fs) = &d.analysis.symbols else {
            continue;
        };
        let Some(id) = fs.strings.get(nb) else {
            continue;
        };
        for s in fs
            .syms
            .iter()
            .filter(|s| s.kind == SymKind::Call && s.name == id)
        {
            let caller = fs.strings.resolve(s.container);
            let g = find(&mut groups, &d.key, caller);
            let gr = &mut groups[g];
            if gr.uri.is_none() {
                gr.uri = make_uri(&d.uri);
                gr.detail = crate::uri::uri_to_path(&d.uri)
                    .map(|p| file_name(&p.to_string_lossy()))
                    .unwrap_or_default();
                gr.at = fs
                    .syms
                    .iter()
                    .filter(|c| c.name == s.container && is_callable(c.kind, c.def) && c.def)
                    .filter(|c| c.line <= s.line)
                    .max_by_key(|c| c.line)
                    .map(|c| (c.line, c.col));
            }
            gr.sort.1 = gr.sort.1.min(s.line);
            if gr.ranges.len() < MAX_RANGES {
                gr.ranges.push(range(s.line, s.col, len));
            }
        }
    }
    groups.sort_by(|a, b| a.sort.cmp(&b.sort));
    groups
        .into_iter()
        .filter_map(|g| {
            let uri = g.uri?;
            let first = g.ranges.first()?;
            let (line, col) = g.at.unwrap_or((first.start.line, first.start.character));
            Some(CallHierarchyIncomingCall {
                from: item(&g.caller, uri, line, col, g.detail),
                from_ranges: g.ranges,
            })
        })
        .take(MAX_ITEMS)
        .collect()
}

/// Sort key of a call target: (declaration only, other file, other
/// directory, test folder); lower is better.
type Rank = (bool, bool, bool, bool);

/// A called function and where it is called.
pub type Callee = (Vec<u8>, Vec<Range>);

/// Functions called by `name`, defined in the open document `doc` or the
/// indexed file `key`, in order of the first call.
pub fn callees(ix: &Index, doc: Option<&LiveDoc>, key: Option<&str>, name: &str) -> Vec<Callee> {
    let nb = name.as_bytes();
    let mut calls: Vec<Callee> = Vec::new();
    let mut add = |callee: &[u8], line: u32, col: u32| {
        let r = range(line, col, utf16_len(callee) as u32);
        match calls.iter_mut().find(|c| c.0 == callee) {
            Some(c) => {
                if c.1.len() < MAX_RANGES {
                    c.1.push(r)
                }
            }
            None => calls.push((callee.to_vec(), vec![r])),
        };
    };
    if let Some(fs) = doc.and_then(|d| d.analysis.symbols.as_ref()) {
        if let Some(id) = fs.strings.get(nb) {
            for s in fs.syms.iter() {
                if s.kind == SymKind::Call && s.container == id {
                    add(fs.name(s), s.line, s.col);
                }
            }
        }
    } else if let (Some(f), Some(id)) =
        (key.and_then(|k| ix.file(ix.file_id(k)?)), ix.names.get(nb))
    {
        for s in ix.syms.range(f.sym_start, f.sym_len) {
            if s.kind() == SymKind::Call && s.container() == id {
                add(ix.name_str(s.name()), s.line(), s.col());
            }
        }
    }
    calls
}

/// The best function for every callee: definition, same file (`key`), same
/// directory, not in a test folder. Calls of function pointers, macros or
/// code outside the workspace have none and are left out.
pub fn outgoing(
    ix: &Index,
    live: &[LiveDoc],
    key: Option<&str>,
    callees: Vec<Callee>,
) -> Vec<CallHierarchyOutgoingCall> {
    let dir = key.and_then(|k| ix.file(ix.file_id(k)?)).map(|f| f.dir);
    let mut out = Vec::new();
    for (callee, ranges) in callees {
        // (rank, path, line), column, uri
        type Best = ((Rank, String, u32), u32, Option<Uri>);
        let mut best: Option<Best> = None;
        let mut consider = |f: Option<&FileRec>, d: Option<&LiveDoc>, def: bool, l: u32, c: u32| {
            let (path, fkey) = match (f, d) {
                (Some(f), _) => (f.path.as_str(), f.key.as_str()),
                (None, Some(d)) => (d.uri.as_str(), d.key.as_str()),
                (None, None) => return,
            };
            let rank = (
                !def,
                key != Some(fkey),
                f.map(|f| f.dir) != dir || dir.is_none(),
                f.is_some_and(|f| f.deprioritized),
            );
            let order = (rank, path.to_string(), l);
            if best.as_ref().is_some_and(|b| b.0 <= order) {
                return;
            }
            let uri = match (d, f) {
                (Some(d), _) => make_uri(&d.uri),
                (None, Some(f)) => file_uri(f),
                (None, None) => None,
            };
            best = Some((order, c, uri));
        };
        for i in ix.lookup(&callee) {
            let Some(s) = ix.syms.get(i) else { continue };
            let Some(f) = ix.file_of(i) else { continue };
            if s.kind() == SymKind::Function && !live.iter().any(|d| d.is(f)) {
                consider(Some(f), None, s.def(), s.line(), s.col());
            }
        }
        for d in live {
            let Some(fs) = &d.analysis.symbols else {
                continue;
            };
            let Some(id) = fs.strings.get(&callee) else {
                continue;
            };
            let f = ix.file_id(&d.key).and_then(|i| ix.file(i));
            for s in fs.syms.iter() {
                if s.kind == SymKind::Function && s.name == id {
                    consider(f, Some(d), s.def, s.line, s.col);
                }
            }
        }
        let Some(((_, path, line), col, Some(uri))) = best else {
            continue;
        };
        out.push(CallHierarchyOutgoingCall {
            to: item(&callee, uri, line, col, file_name(&path)),
            from_ranges: ranges,
        });
        if out.len() >= MAX_ITEMS {
            break;
        }
    }
    out
}
