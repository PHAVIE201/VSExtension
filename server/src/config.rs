//! Server configuration, received from the client in `initializationOptions`.

use serde::Deserialize;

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
    pub log_level: String,
    pub cpp_parser: bool,
    pub extra_keywords: Vec<String>,
}

pub const DEFAULT_EXTENSIONS: &[&str] = &["c", "h", "cpp", "hpp", "cc", "hh", "inc"];
pub const DEFAULT_DEPRIORITIZE: &[&str] =
    &["test", "tests", "sample", "samples", "example", "examples"];
pub const DEFINITION_MAX_RESULTS: usize = 50;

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
            log_level: "error".into(),
            cpp_parser: true,
            extra_keywords: Vec::new(),
        }
    }
}

impl Config {
    /// Parse from JSON (unknown/invalid values fall back to defaults).
    pub fn from_json(v: Option<serde_json::Value>) -> Config {
        let mut c = match v {
            Some(v) if !v.is_null() => serde_json::from_value::<Config>(v).unwrap_or_else(|e| {
                crate::log_error!("invalid initializationOptions ({e}); using defaults");
                Config::default()
            }),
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
        self.extra_keywords.retain(|k| !k.trim().is_empty());
    }

    pub fn max_file_size(&self) -> u64 {
        (self.max_file_size_mb * 1024.0 * 1024.0) as u64
    }

    /// Everything that influences the index content; a different value
    /// invalidates the cache.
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
        put(&format!(
            "|{}|{}|{}",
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
        // Bad JSON falls back to defaults.
        let c = Config::from_json(Some(serde_json::json!({"threads": "many"})));
        assert_eq!(c.file_extensions.len(), DEFAULT_EXTENSIONS.len());
    }
}
