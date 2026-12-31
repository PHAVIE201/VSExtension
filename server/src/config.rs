//! Server configuration, received from the client in `initializationOptions`.

use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::hash::Checksum;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RefConfig {
    pub enable: bool,
    pub max_results: usize,
}

impl Default for RefConfig {
    fn default() -> Self {
        RefConfig {
            enable: true,
            max_results: 500,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WsConfig {
    pub max_results: usize,
}

impl Default for WsConfig {
    fn default() -> Self {
        WsConfig { max_results: 200 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Toggle {
    pub enable: bool,
}

impl Default for Toggle {
    fn default() -> Self {
        Toggle { enable: true }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    /// Extension workspace storage directory (the only place we write to).
    pub storage_path: Option<String>,
    pub exclude: Vec<String>,
    pub file_extensions: Vec<String>,
    #[serde(rename = "maxFileSizeMB")]
    pub max_file_size_mb: f64,
    pub threads: usize,
    pub references: RefConfig,
    pub workspace_symbol: WsConfig,
    pub deprioritize_folders: Vec<String>,
    /// Globs: matching files come first in all results.
    pub prefer_paths: Vec<String>,
    pub log_level: String,
    pub cpp_parser: bool,
    pub extra_keywords: Vec<String>,
    /// Macros whose top-level invocations declare their identifier
    /// arguments (`TEST(Group, Name)`).
    pub definition_macros: Vec<String>,
    /// Also treat any top-level `IDENT(a, b) { ... }` that way.
    pub macro_heuristic: bool,
    /// When nothing is found, offer top-level occurrences of the name.
    pub definition_fallback: bool,
    pub hover: Toggle,
    pub call_hierarchy: Toggle,
}

pub const DEFAULT_EXTENSIONS: &[&str] = &["c", "h", "cpp", "hpp", "cc", "hh", "inc"];
pub const DEFAULT_DEPRIORITIZE: &[&str] =
    &["test", "tests", "sample", "samples", "example", "examples"];
pub const DEFINITION_MAX_RESULTS: usize = 50;
pub const DEFAULT_DEFINITION_MACROS: &[&str] = &[
    "TEST",
    "IGNORE_TEST",
    "TEST_GROUP",
    "TEST_SETUP",
    "TEST_TEAR_DOWN",
    "TEST_GROUP_RUNNER",
    "TEST_F",
    "TEST_P",
];

impl Default for Config {
    fn default() -> Self {
        Config {
            storage_path: None,
            exclude: Vec::new(),
            file_extensions: DEFAULT_EXTENSIONS.iter().map(|s| s.to_string()).collect(),
            max_file_size_mb: 64.0,
            threads: 2,
            references: RefConfig::default(),
            workspace_symbol: WsConfig::default(),
            deprioritize_folders: DEFAULT_DEPRIORITIZE.iter().map(|s| s.to_string()).collect(),
            prefer_paths: Vec::new(),
            log_level: "error".into(),
            cpp_parser: true,
            extra_keywords: Vec::new(),
            definition_macros: DEFAULT_DEFINITION_MACROS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            macro_heuristic: true,
            definition_fallback: true,
            hover: Toggle::default(),
            call_hierarchy: Toggle::default(),
        }
    }
}

/// `v` if the configuration made by `wrap` can be read; of a list, the
/// entries that are strings.
fn valid(v: &Value, wrap: &dyn Fn(&Value) -> Value) -> Option<Value> {
    let read = |v: &Value| serde_json::from_value::<Config>(wrap(v));
    let e = match read(v) {
        Ok(_) => return Some(v.clone()),
        Err(e) => e,
    };
    crate::log_error!("invalid setting ignored: {}: {e}", wrap(&Value::Null));
    let strings: Vec<&Value> = v.as_array()?.iter().filter(|x| x.is_string()).collect();
    let strings = json!(strings);
    read(&strings).ok().map(|_| strings)
}

impl Config {
    /// Parse from JSON. Unknown settings are ignored; an invalid value falls
    /// back to its default and leaves the other settings alone.
    pub fn from_json(v: Option<serde_json::Value>) -> Config {
        let mut c = match v {
            Some(Value::Object(all)) => {
                let mut good = Map::new();
                for (k, v) in all {
                    match v {
                        Value::Object(group) => {
                            let group = group
                                .into_iter()
                                .filter_map(|(k2, v)| {
                                    let v =
                                        valid(&v, &|v| json!({ k.as_str(): { k2.as_str(): v } }))?;
                                    Some((k2, v))
                                })
                                .collect();
                            good.insert(k, Value::Object(group));
                        }
                        v => {
                            if let Some(v) = valid(&v, &|v| json!({ k.as_str(): v })) {
                                good.insert(k, v);
                            }
                        }
                    }
                }
                serde_json::from_value(Value::Object(good)).unwrap_or_default()
            }
            _ => Config::default(),
        };
        c.sanitize();
        c
    }

    pub fn sanitize(&mut self) {
        let mut exts: Vec<String> = self
            .file_extensions
            .iter()
            .map(|e| {
                e.trim()
                    .trim_start_matches('*')
                    .trim_start_matches('.')
                    .to_ascii_lowercase()
            })
            .filter(|e| !e.is_empty())
            .collect();
        exts.sort();
        exts.dedup();
        if exts.is_empty() {
            exts = DEFAULT_EXTENSIONS.iter().map(|s| s.to_string()).collect();
        }
        self.file_extensions = exts;
        if !self.max_file_size_mb.is_finite() || self.max_file_size_mb <= 0.0 {
            self.max_file_size_mb = 64.0;
        }
        self.max_file_size_mb = self.max_file_size_mb.min(2048.0);
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        self.threads = self.threads.clamp(1, cores.max(1));
        self.references.max_results = self.references.max_results.clamp(1, 100_000);
        self.workspace_symbol.max_results = self.workspace_symbol.max_results.clamp(1, 10_000);
        self.deprioritize_folders = self
            .deprioritize_folders
            .iter()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        self.exclude.retain(|g| !g.trim().is_empty());
        self.prefer_paths.retain(|g| !g.trim().is_empty());
        self.extra_keywords.retain(|k| !k.trim().is_empty());
        let mut macros: Vec<String> = self
            .definition_macros
            .iter()
            .map(|m| m.trim().to_string())
            .filter(|m| {
                let b = m.as_bytes();
                !b.is_empty()
                    && crate::text::is_ident_start(b[0])
                    && b.iter().all(|&c| crate::text::is_ident_char(c))
            })
            .collect();
        macros.sort();
        macros.dedup();
        self.definition_macros = macros;
    }

    pub fn max_file_size(&self) -> u64 {
        (self.max_file_size_mb * 1024.0 * 1024.0) as u64
    }

    /// Everything that influences the index content; a different value
    /// invalidates the cache. (`preferPaths` only influences the order.)
    pub fn fingerprint(&self) -> u64 {
        let mut c = Checksum::default();
        let mut put = |s: &str| {
            c.update(s.as_bytes());
            c.update(&[0]);
        };
        put(&crate::cache::FORMAT_VERSION.to_string());
        for e in &self.file_extensions {
            put(e);
        }
        put("|");
        for e in &self.exclude {
            put(e);
        }
        put("|");
        for e in &self.deprioritize_folders {
            put(e);
        }
        put("|");
        for e in &self.extra_keywords {
            put(e);
        }
        put("|");
        for e in &self.definition_macros {
            put(e);
        }
        put(&format!(
            "|{}|{}|{}|{}",
            self.macro_heuristic,
            self.max_file_size(),
            self.cpp_parser,
            cfg!(feature = "cpp")
        ));
        c.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_invalid_value_does_not_reset_the_others() {
        let c = Config::from_json(Some(json!({
            "exclude": ["**/gen/**", 5],
            "threads": "many",
            "maxFileSizeMB": 8,
            "references": { "enable": false, "maxResults": -1 },
            "hover": true,
            "extraKeywords": ["X_API"],
            "logLevel": null,
            "unknown": { "a": 1 },
        })));
        let d = Config::from_json(None);
        assert_eq!(c.exclude, ["**/gen/**"]);
        assert_eq!(c.threads, d.threads);
        assert_eq!(c.max_file_size_mb, 8.0);
        assert!(!c.references.enable);
        assert_eq!(c.references.max_results, d.references.max_results);
        assert!(c.hover.enable);
        assert_eq!(c.extra_keywords, ["X_API"]);
        assert_eq!(c.log_level, d.log_level);
    }

    #[test]
    fn parses_client_options() {
        let c = Config::from_json(Some(serde_json::json!({
            "storagePath": "/tmp/s",
            "fileExtensions": [".C", "h", "", "*.inc"],
            "maxFileSizeMB": 8,
            "threads": 0,
            "references": { "enable": false, "maxResults": 10 },
            "workspaceSymbol": { "maxResults": 5 },
            "deprioritizeFolders": ["Test"],
            "logLevel": "debug",
            "unknownKey": 1
        })));
        assert_eq!(c.storage_path.as_deref(), Some("/tmp/s"));
        assert_eq!(c.file_extensions, vec!["c", "h", "inc"]);
        assert_eq!(c.max_file_size(), 8 * 1024 * 1024);
        assert_eq!(c.threads, 1);
        assert!(!c.references.enable);
        assert_eq!(c.references.max_results, 10);
        assert_eq!(c.workspace_symbol.max_results, 5);
        assert_eq!(c.deprioritize_folders, vec!["test"]);
        assert_eq!(c.definition_macros.len(), DEFAULT_DEFINITION_MACROS.len());
        assert!(c.hover.enable && c.call_hierarchy.enable && c.definition_fallback);
        let c = Config::from_json(Some(serde_json::json!({
            "definitionMacros": ["MY_TEST", " ", "bad name", "MY_TEST"],
            "macroHeuristic": false,
            "definitionFallback": false,
            "hover": { "enable": false },
            "callHierarchy": { "enable": false }
        })));
        assert_eq!(c.definition_macros, vec!["MY_TEST"]);
        assert!(!c.macro_heuristic && !c.definition_fallback);
        assert!(!c.hover.enable && !c.call_hierarchy.enable);
    }

    #[test]
    fn defaults_and_fingerprint() {
        let a = Config::from_json(None);
        assert_eq!(
            a.threads,
            2.min(
                std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(1)
            )
        );
        assert!(a.references.enable);
        let mut b = a.clone();
        assert_eq!(a.fingerprint(), b.fingerprint());
        b.exclude.push("**/gen/**".into());
        assert_ne!(a.fingerprint(), b.fingerprint());
        let mut d = a.clone();
        d.macro_heuristic = false;
        assert_ne!(a.fingerprint(), d.fingerprint());
        let mut e = a.clone();
        e.definition_macros.pop();
        assert_ne!(a.fingerprint(), e.fingerprint());
        let mut h = a.clone();
        h.hover.enable = false;
        assert_eq!(a.fingerprint(), h.fingerprint());
        // Bad JSON falls back to defaults.
        let c = Config::from_json(Some(serde_json::json!({"threads": "many"})));
        assert_eq!(c.file_extensions.len(), DEFAULT_EXTENSIONS.len());
    }
}
