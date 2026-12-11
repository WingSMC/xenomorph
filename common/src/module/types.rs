use std::fmt;
use std::path::PathBuf;

use crate::semantic::TypeDeclarationInfo;

/// Error severity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ErrorPhase {
    Lexer,
    Parser,
    Analyzer,
    Module,
}

/// Errors that can occur during module loading.
#[derive(Debug, Clone)]
pub struct ModuleDiagnostic {
    pub module_path: ModulePath,
    pub message: String,
    pub location: Option<(u32, u32, u32)>, // line, column, length
    pub phase: ErrorPhase,
    pub severity: crate::XenoDiagSeverity,
    pub tags: Vec<crate::XenoDiagnosticTag>,
}

impl fmt::Display for ModuleDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.module_path, self.message)
    }
}

/// A relative path from the workspace root, using '/' separators (e.g. "a/b").
/// This is the canonical key into the ModuleMap.
pub type ModulePath = String;

/// A cache entry for a declaration found during analysis.
/// Records which module the declaration lives in.
#[derive(Debug, Clone)]
pub struct DeclarationInfo {
    pub public: bool,
    /// The name of the declared type.
    pub name: String,
    /// Which module (ModulePath) this declaration comes from.
    pub module_path: ModulePath,
    /// The absolute filesystem path of the module.
    pub abs_path: PathBuf,
    /// Documentation string, if any.
    pub docs: Option<String>,
    /// Line number (0-indexed) of the declaration name in its file.
    pub line: u32,
    /// Column number (0-indexed) of the declaration name in its file.
    pub column: u32,
    /// Length of the declaration name.
    pub name_len: u32,
    /// Semantic metadata collected before validation starts.
    pub semantic: std::sync::Arc<TypeDeclarationInfo>,
    pub annotations: std::sync::Arc<[crate::semantic::DeclarationAnnotation]>,
}
