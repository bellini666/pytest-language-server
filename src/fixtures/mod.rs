//! Fixture database and analysis module.
//!
//! This module provides the core functionality for managing pytest fixtures:
//! - Scanning workspaces for fixture definitions
//! - Analyzing Python files for fixtures and their usages
//! - Resolving fixture definitions based on pytest's priority rules
//! - Providing completion context for fixture suggestions

mod analyzer;
pub(crate) mod cli;
pub mod decorators; // Public for testing
mod docstring;
mod dynamic_requests;
pub mod import_analysis;
mod imports;
mod resolver;
mod scanner;
pub(crate) mod string_utils; // pub(crate) for inlay_hint provider access
pub mod types;
mod undeclared;

#[allow(unused_imports)] // ParamInsertionInfo re-exported for public API via lib.rs
pub use types::{
    CompletionContext, FixtureCycle, FixtureDefinition, FixtureScope, FixtureUsage,
    ParamInsertionInfo, ScopeMismatch, TypeImportSpec, UndeclaredFixture,
};

use dashmap::DashMap;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::debug;

/// An editable install discovered via `direct_url.json` + `.pth` files in site-packages.
#[derive(Debug, Clone)]
#[allow(dead_code)] // Fields read in tests and used for debug logging
pub struct EditableInstall {
    pub package_name: String,
    pub raw_package_name: String,
    pub source_root: PathBuf,
    pub site_packages: PathBuf,
}

/// Cache entry for the identity-keyed line index: (content Arc identity, line_index).
/// A hit requires upgrading the Weak and comparing Arc pointers, which makes
/// it ABA-safe (a freed-and-reused allocation can't produce a false hit).
type LineIndexIdentityCacheEntry = (std::sync::Weak<String>, Arc<Vec<usize>>);

/// Cache entry for line indices: (content_hash, line_index).
/// The content hash is used to invalidate the cache when file content changes.
type LineIndexCacheEntry = (u64, Arc<Vec<usize>>);

/// Cache entry for parsed AST: (content_hash, ast).
/// The content hash is used to invalidate the cache when file content changes.
type AstCacheEntry = (u64, Arc<rustpython_parser::ast::Mod>);

/// Cache entry for available fixtures: (definitions_version, fixtures).
/// The version is incremented when definitions change to invalidate the cache.
type AvailableFixturesCacheEntry = (u64, Arc<Vec<FixtureDefinition>>);

/// Cache entry for imported fixtures: (content_hash, definitions_version,
/// imported fixture name → file the import resolves to).
/// Invalidated when either the file content or fixture definitions change.
type ImportedFixturesCacheEntry = (u64, u64, Arc<HashMap<String, PathBuf>>);

/// Cache entry for the name→TypeImportSpec map: (content_hash, Arc<map>).
/// Invalidated when the file content changes (same strategy as ast_cache).
///
/// The map is wrapped in `Arc` so a cache hit is an O(1) refcount bump rather
/// than a full `HashMap` clone.
///
/// **Size bound**: this cache is only populated by `get_name_to_import_map`, which
/// is called from code-action and inlay-hint providers — i.e. only for files that
/// are already in `file_cache`.  Entries are evicted alongside `file_cache` entries
/// in both `cleanup_file_cache` (per-file, on close/delete) and
/// `evict_cache_if_needed` (bulk, when `file_cache` exceeds `MAX_FILE_CACHE_SIZE`).
/// No independent size constant is needed.
type NameImportMapCacheEntry = (
    u64,
    Arc<HashMap<String, crate::fixtures::types::TypeImportSpec>>,
);

/// Cache entry for a file's summary: (content_hash, summary).
/// Evicted alongside `file_cache` entries, like [`NameImportMapCacheEntry`].
type FileSummaryCacheEntry = (u64, Arc<imports::FileSummary>);

/// Maximum number of files to keep in the file content cache.
/// When exceeded, a batch of entries (in arbitrary map order — not LRU) is
/// evicted to prevent unbounded memory growth.
const MAX_FILE_CACHE_SIZE: usize = 2000;

/// The central database for fixture definitions and usages.
///
/// Uses `DashMap` for lock-free concurrent access during workspace scanning.
#[derive(Debug)]
pub struct FixtureDatabase {
    /// Map from fixture name to all its definitions (can be in multiple conftest.py files).
    pub definitions: Arc<DashMap<String, Vec<FixtureDefinition>>>,
    /// Reverse index: file path -> fixture names defined in that file.
    /// Used for efficient cleanup when a file is re-analyzed.
    pub file_definitions: Arc<DashMap<PathBuf, HashSet<String>>>,
    /// Map from file path to fixtures used in that file.
    pub usages: Arc<DashMap<PathBuf, Vec<FixtureUsage>>>,
    /// Reverse index: fixture name -> (file_path, usage) pairs.
    /// Used for efficient O(1) lookup in find_references_for_definition.
    pub usage_by_fixture: Arc<DashMap<String, Vec<(PathBuf, FixtureUsage)>>>,
    /// Cache of file contents for analyzed files (uses Arc for efficient sharing).
    pub file_cache: Arc<DashMap<PathBuf, Arc<String>>>,
    /// Map from file path to identifier-like strings that file may pass to
    /// `request.getfixturevalue`. Only unused-fixture detection reads it.
    pub dynamic_fixture_requests: Arc<DashMap<PathBuf, Vec<String>>>,
    /// Map from file path to undeclared fixtures used in function bodies.
    pub undeclared_fixtures: Arc<DashMap<PathBuf, Vec<UndeclaredFixture>>>,
    /// Map from file path to imported names in that file.
    pub imports: Arc<DashMap<PathBuf, HashSet<String>>>,
    /// Cache of canonical paths to avoid repeated filesystem calls.
    pub canonical_path_cache: Arc<DashMap<PathBuf, PathBuf>>,
    /// Cache of line indices (byte offsets) for files to avoid recomputation.
    /// Stores (content_hash, line_index) to invalidate when content changes.
    pub line_index_cache: Arc<DashMap<PathBuf, LineIndexCacheEntry>>,
    /// Identity-keyed line-index cache so repeated per-column position
    /// conversions skip re-hashing the whole file.
    pub line_index_by_identity: Arc<DashMap<PathBuf, LineIndexIdentityCacheEntry>>,
    /// Cache of parsed AST for open files to avoid re-parsing.
    /// Stores (content_hash, ast) to invalidate when content changes.
    pub ast_cache: Arc<DashMap<PathBuf, AstCacheEntry>>,
    /// Canonical paths of files open in the editor.
    pub open_files: Arc<DashMap<PathBuf, ()>>,
    /// Version counter for definitions, incremented on each change.
    /// Used to invalidate the available and imported fixtures caches.
    pub definitions_version: Arc<std::sync::atomic::AtomicU64>,
    /// Cache of available fixtures per file.
    /// Stores (definitions_version, fixtures) to invalidate when definitions change.
    pub available_fixtures_cache: Arc<DashMap<PathBuf, AvailableFixturesCacheEntry>>,
    /// Cache of imported fixtures per file.
    /// Stores (content_hash, definitions_version, fixture_names) for invalidation.
    pub imported_fixtures_cache: Arc<DashMap<PathBuf, ImportedFixturesCacheEntry>>,
    /// Discovered site-packages paths from venv scanning.
    /// Used for resolving absolute imports in venv plugin modules.
    pub site_packages_paths: Arc<std::sync::Mutex<Vec<PathBuf>>>,
    /// Discovered editable installs from venv scanning.
    pub editable_install_roots: Arc<std::sync::Mutex<Vec<EditableInstall>>>,
    /// Workspace root path, set during scan. Used to distinguish in-workspace editables.
    pub workspace_root: Arc<std::sync::Mutex<Option<PathBuf>>>,
    /// Files discovered via pytest11 entry point plugins.
    /// Used to mark fixtures from these files as `is_plugin` so the resolver
    /// can find them even when they are not in conftest.py or site-packages.
    pub plugin_fixture_files: Arc<DashMap<PathBuf, ()>>,
    /// Cache of the name→TypeImportSpec map per file.
    /// Stores (content_hash, map) so the result of `build_name_to_import_map`
    /// is reused across code-action and inlay-hint requests without re-parsing.
    ///
    /// Bounded implicitly: see [`NameImportMapCacheEntry`] for the eviction strategy.
    pub name_import_map_cache: Arc<DashMap<PathBuf, NameImportMapCacheEntry>>,
    /// Cache of each file's [`imports::FileSummary`]: (content_hash, summary).
    pub(crate) file_summary_cache: Arc<DashMap<PathBuf, FileSummaryCacheEntry>>,
}

impl Default for FixtureDatabase {
    fn default() -> Self {
        Self::new()
    }
}

impl FixtureDatabase {
    /// Create a new empty fixture database.
    pub fn new() -> Self {
        Self {
            definitions: Arc::new(DashMap::new()),
            file_definitions: Arc::new(DashMap::new()),
            usages: Arc::new(DashMap::new()),
            usage_by_fixture: Arc::new(DashMap::new()),
            file_cache: Arc::new(DashMap::new()),
            dynamic_fixture_requests: Arc::new(DashMap::new()),
            undeclared_fixtures: Arc::new(DashMap::new()),
            imports: Arc::new(DashMap::new()),
            canonical_path_cache: Arc::new(DashMap::new()),
            line_index_cache: Arc::new(DashMap::new()),
            line_index_by_identity: Arc::new(DashMap::new()),
            ast_cache: Arc::new(DashMap::new()),
            open_files: Arc::new(DashMap::new()),
            definitions_version: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            available_fixtures_cache: Arc::new(DashMap::new()),
            imported_fixtures_cache: Arc::new(DashMap::new()),
            site_packages_paths: Arc::new(std::sync::Mutex::new(Vec::new())),
            editable_install_roots: Arc::new(std::sync::Mutex::new(Vec::new())),
            workspace_root: Arc::new(std::sync::Mutex::new(None)),
            plugin_fixture_files: Arc::new(DashMap::new()),
            name_import_map_cache: Arc::new(DashMap::new()),
            file_summary_cache: Arc::new(DashMap::new()),
        }
    }

    pub(crate) fn bump_definitions_version(&self) {
        self.definitions_version
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Get canonical path with caching to avoid repeated filesystem calls.
    /// Falls back to original path if canonicalization fails.
    pub(crate) fn get_canonical_path(&self, path: PathBuf) -> PathBuf {
        // Check cache first
        if let Some(cached) = self.canonical_path_cache.get(&path) {
            return cached.value().clone();
        }

        // Attempt canonicalization
        let canonical = path.canonicalize().unwrap_or_else(|_| {
            debug!("Could not canonicalize path {:?}, using as-is", path);
            path.clone()
        });

        // Store in cache for future lookups
        self.canonical_path_cache.insert(path, canonical.clone());
        canonical
    }

    /// Get file content from cache or read from filesystem.
    /// Disk reads are cached so repeated requests for scanned (non-open)
    /// files don't hit the filesystem every time.
    /// Returns None if file cannot be read.
    pub(crate) fn get_file_content(&self, file_path: &Path) -> Option<Arc<String>> {
        if let Some(cached) = self.file_cache.get(file_path) {
            return Some(Arc::clone(cached.value()));
        }

        // or_insert (not insert): if an analyze_file with fresher editor-buffer
        // content raced in between the miss above and here, keep that buffer
        // instead of clobbering it with our possibly-stale disk read.
        let content = Arc::new(std::fs::read_to_string(file_path).ok()?);
        let entry = self
            .file_cache
            .entry(file_path.to_path_buf())
            .or_insert(content);
        Some(Arc::clone(entry.value()))
    }

    /// Get or compute line index for a file, with content-hash-based caching.
    /// Returns Arc to avoid cloning the potentially large Vec.
    /// The cache is invalidated when the content hash changes.
    pub(crate) fn get_line_index(&self, file_path: &Path, content: &str) -> Arc<Vec<usize>> {
        let content_hash = Self::hash_content(content);

        // Check cache first - only use if content hash matches
        if let Some(cached) = self.line_index_cache.get(file_path) {
            let (cached_hash, cached_index) = cached.value();
            if *cached_hash == content_hash {
                return Arc::clone(cached_index);
            }
        }

        // Build line index
        let line_index = Self::build_line_index(content);
        let arc_index = Arc::new(line_index);

        // Store in cache with content hash
        self.line_index_cache.insert(
            file_path.to_path_buf(),
            (content_hash, Arc::clone(&arc_index)),
        );

        arc_index
    }

    /// Get the line index for a content `Arc`, skipping the O(file) content
    /// hash when the same `Arc` was seen last. Used by per-column position
    /// conversions, which can run hundreds of times per request.
    pub(crate) fn get_line_index_for(
        &self,
        file_path: &Path,
        content: &Arc<String>,
    ) -> Arc<Vec<usize>> {
        if let Some(entry) = self.line_index_by_identity.get(file_path) {
            let (weak, index) = entry.value();
            if weak
                .upgrade()
                .is_some_and(|cached| Arc::ptr_eq(&cached, content))
            {
                return Arc::clone(index);
            }
        }

        let index = self.get_line_index(file_path, content);
        self.line_index_by_identity.insert(
            file_path.to_path_buf(),
            (Arc::downgrade(content), Arc::clone(&index)),
        );
        index
    }

    /// Get or parse AST for a file, with content-hash-based caching.
    /// Returns Arc to avoid cloning the potentially large AST.
    /// The cache is invalidated when the content hash changes.
    pub(crate) fn get_parsed_ast(
        &self,
        file_path: &Path,
        content: &str,
    ) -> Option<Arc<rustpython_parser::ast::Mod>> {
        let content_hash = Self::hash_content(content);

        // Check cache first - only use if content hash matches
        if let Some(cached) = self.ast_cache.get(file_path) {
            let (cached_hash, cached_ast) = cached.value();
            if *cached_hash == content_hash {
                return Some(Arc::clone(cached_ast));
            }
        }

        // Parse the content
        let parsed = rustpython_parser::parse(content, rustpython_parser::Mode::Module, "").ok()?;
        let arc_ast = Arc::new(parsed);

        if self.open_files.contains_key(file_path) {
            self.ast_cache.insert(
                file_path.to_path_buf(),
                (content_hash, Arc::clone(&arc_ast)),
            );
        }

        Some(arc_ast)
    }

    /// Get or compute the name→[`TypeImportSpec`] map for a file, with
    /// content-hash-based caching.
    ///
    /// This is the preferred way for providers to obtain a consumer-file's
    /// import map without re-parsing on every request.  The result is
    /// recomputed only when the file content changes.
    pub fn get_name_to_import_map(
        &self,
        file_path: &Path,
        content: &str,
    ) -> Arc<HashMap<String, crate::fixtures::types::TypeImportSpec>> {
        let hash = Self::hash_content(content);

        // Return cached value when content hasn't changed.
        // Arc::clone is an O(1) refcount bump — no HashMap data is copied.
        if let Some(entry) = self.name_import_map_cache.get(file_path) {
            let (cached_hash, arc_map) = entry.value();
            if *cached_hash == hash {
                return Arc::clone(arc_map);
            }
        }

        // Compute from AST (reuses ast_cache internally).
        let map = match self.get_parsed_ast(file_path, content) {
            Some(ast) => {
                if let rustpython_parser::ast::Mod::Module(module) = ast.as_ref() {
                    self.build_name_to_import_map(&module.body, file_path)
                } else {
                    HashMap::new()
                }
            }
            None => HashMap::new(),
        };

        let arc_map = Arc::new(map);
        self.name_import_map_cache
            .insert(file_path.to_path_buf(), (hash, Arc::clone(&arc_map)));
        arc_map
    }

    /// Compute a hash of the content for cache invalidation.
    fn hash_content(content: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        content.hash(&mut hasher);
        hasher.finish()
    }

    /// Check if a file path is inside an editable install that is NOT within the workspace.
    /// Returns true if the file is from an external editable install (third-party).
    pub(crate) fn is_editable_install_third_party(&self, file_path: &Path) -> bool {
        let installs = self.editable_install_roots.lock().unwrap();
        let workspace = self.workspace_root.lock().unwrap();

        for install in installs.iter() {
            if file_path.starts_with(&install.source_root) {
                if let Some(ref ws) = *workspace {
                    // Not third-party if editable source is inside workspace
                    if install.source_root.starts_with(ws) {
                        return false;
                    }
                    // Not third-party if workspace is inside editable source
                    // (project installed editable in its own venv)
                    if ws.starts_with(&install.source_root) {
                        return false;
                    }
                }
                return true;
            }
        }
        false
    }

    /// Remove all cached data for a file.
    /// Called when a file is closed or deleted to prevent unbounded memory growth.
    pub fn cleanup_file_cache(&self, file_path: &Path) {
        // Use canonical path for consistent cleanup
        let canonical = file_path
            .canonicalize()
            .unwrap_or_else(|_| file_path.to_path_buf());

        debug!("Cleaning up cache for file: {:?}", canonical);

        // Remove from line_index_cache
        self.line_index_cache.remove(&canonical);
        self.line_index_by_identity.remove(&canonical);

        // Remove from ast_cache
        self.ast_cache.remove(&canonical);

        // Remove from name_import_map_cache
        self.name_import_map_cache.remove(&canonical);
        self.file_summary_cache.remove(&canonical);

        // Remove from file_cache
        self.file_cache.remove(&canonical);

        // Remove from available_fixtures_cache (this file's cached available fixtures)
        self.available_fixtures_cache.remove(&canonical);

        // Remove from imported_fixtures_cache
        self.imported_fixtures_cache.remove(&canonical);

        // Note: We don't remove from canonical_path_cache because:
        // 1. It's keyed by original path, not canonical path
        // 2. Path->canonical mappings are stable and small
        // 3. They may be needed again if file is reopened

        // Note: We don't remove definitions/usages here because:
        // 1. They might be needed for cross-file references
        // 2. They're cleaned up on next analyze_file call anyway
    }

    /// Evict entries from caches if they exceed the maximum size.
    /// Called periodically to prevent unbounded memory growth in very large workspaces.
    /// Most LSPs rely on did_close cleanup for open files; this is a safety net for
    /// workspace scan files that accumulate over time.
    ///
    /// Only derived, recomputable caches are evicted; `definitions`/`usages` are
    /// the index itself and are never evicted here.
    ///
    /// `keep` is the file currently being analyzed — it is never evicted, since
    /// its caches were just populated and are about to be used.
    // ponytail: eviction picks arbitrary entries (DashMap iteration order), not
    // LRU — add access-time tracking if churn ever shows up in profiles.
    pub(crate) fn evict_cache_if_needed(&self, keep: &Path) {
        // Only evict if significantly over limit to avoid frequent eviction
        if self.file_cache.len() > MAX_FILE_CACHE_SIZE {
            debug!(
                "File cache size ({}) exceeds limit ({}), evicting entries",
                self.file_cache.len(),
                MAX_FILE_CACHE_SIZE
            );

            // Remove ~25% of entries to avoid frequent re-eviction
            let to_remove_count = self.file_cache.len() / 4;
            let to_remove: Vec<PathBuf> = self
                .file_cache
                .iter()
                .filter(|entry| entry.key() != keep)
                .take(to_remove_count)
                .map(|entry| entry.key().clone())
                .collect();

            for path in to_remove {
                self.file_cache.remove(&path);
                // Also clean related caches for consistency
                self.line_index_cache.remove(&path);
                self.line_index_by_identity.remove(&path);
                self.ast_cache.remove(&path);
                self.available_fixtures_cache.remove(&path);
                self.imported_fixtures_cache.remove(&path);
                self.name_import_map_cache.remove(&path);
                self.file_summary_cache.remove(&path);
            }

            debug!(
                "Cache eviction complete, new size: {}",
                self.file_cache.len()
            );
        }
    }
}
