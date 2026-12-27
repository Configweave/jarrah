//! `jarrah.toml` (`wscript.toml` before) — the small project manifest (PRD §9.1). It lists `.jrhi`
//! interface files (paths relative to the manifest); `jarrah check` and the
//! LSP honor it so scripts typecheck against host APIs.
//!
//! ```toml
//! # jarrah.toml
//! interfaces = ["api.jrhi"]
//! src_roots = ["scripts"]        # `use name` script-import search dirs
//! ```

use std::path::{Path, PathBuf};

use jarrah::Session;
use jarrah::core::file_names::{MANIFEST, OLD_MANIFEST, both_names_warning, old_name_warning};
use jarrah_compiler::jrhi::JrhiIndex;

use crate::diag_render::line_col;

#[derive(Clone)]
pub struct Manifest {
    pub interfaces: Vec<PathBuf>,
    /// Directories searched (after the importing file's own directory)
    /// when resolving `use name` script imports.
    pub src_roots: Vec<PathBuf>,
    /// The warning for a manifest with the old name.
    pub old_name: Option<OldName>,
}

/// A warning about the old name of a file that is not a script. The compiler
/// gives the ones about scripts, as diagnostic `W0003`.
#[derive(Clone, Debug)]
pub struct OldName {
    pub path: PathBuf,
    pub message: String,
}

impl OldName {
    fn of(path: &Path) -> Option<OldName> {
        Some(OldName {
            path: path.to_path_buf(),
            message: old_name_warning(&path.to_string_lossy())?,
        })
    }
}

/// Walk up from `start` looking for `jarrah.toml`, and in each directory for
/// `wscript.toml` after it.
pub fn find(start: &Path) -> Option<Manifest> {
    let mut dir = if start.is_dir() {
        start.to_path_buf()
    } else {
        start.parent()?.to_path_buf()
    };
    if dir.as_os_str().is_empty() {
        dir = PathBuf::from(".");
    }
    let mut dir = dir.canonicalize().ok()?;
    loop {
        let (new, old) = (dir.join(MANIFEST), dir.join(OLD_MANIFEST));
        if new.is_file() {
            let old_name = old.is_file().then(|| OldName {
                message: both_names_warning(&new.to_string_lossy(), &old.to_string_lossy()),
                path: old,
            });
            return Some(Manifest {
                old_name,
                ..parse(&new)?
            });
        }
        if old.is_file() {
            return Some(Manifest {
                old_name: OldName::of(&old),
                ..parse(&old)?
            });
        }
        if !dir.pop() {
            return None;
        }
    }
}

fn parse(path: &Path) -> Option<Manifest> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: toml::Value = match toml::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("warning: {} is not valid TOML: {e}", path.display());
            return None;
        }
    };
    let dir = path.parent()?.to_path_buf();
    let interfaces = value
        .get("interfaces")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str())
                .map(|s| dir.join(s))
                .collect()
        })
        .unwrap_or_default();
    let src_roots = value
        .get("src_roots")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str())
                .map(|s| dir.join(s))
                .collect()
        })
        .unwrap_or_default();
    Some(Manifest {
        interfaces,
        src_roots,
        old_name: None,
    })
}

/// What a [`Session`] is being built *for*.
///
/// The two modes differ in exactly one deliberate way: which host the
/// script is checked against. Running means the CLI's own stdlib is the
/// host, so that is the registry. Checking means the *declared* host is,
/// so a manifest's `.jrhi` interfaces replace the stdlib rather than
/// layering over it — otherwise a same-named CLI module would shadow the
/// embedder's and mis-check real scripts (ADR-0002).
///
/// Both modes take `src_roots` from the manifest. That is not a
/// difference, and making it a mode-independent part of building the
/// session is what stops the language server from silently dropping it.
pub enum Mode {
    /// `jarrah run` / `jarrah repl`: the stdlib is the host, and the
    /// script sees these arguments through `process::args`.
    Run { script_args: Vec<String> },
    /// `jarrah check` / `jarrah lsp`: compile only, against the
    /// manifest's declared interfaces where there is one.
    Check,
}

/// A jarrah project as the CLI sees it: a [`Session`] to compile with,
/// plus the `.jrhi` indexes that let the language server jump to a
/// host declaration.
///
/// Cheap to clone — the session is two `Arc`s and the indexes are a
/// handful of span tables.
#[derive(Clone)]
pub struct Project {
    pub session: Session,
    pub interfaces: Vec<(PathBuf, JrhiIndex)>,
    /// The manifest and the interface files with an old name, each once.
    pub old_names: Vec<OldName>,
}

/// Build the project containing `entry`, in `mode`.
///
/// This is the one place that turns "a path on disk" into "a configured
/// compiler". Every command goes through it, which is what keeps the
/// editor and the CLI resolving the same imports: finding the manifest,
/// choosing the registry and wiring `src_roots` happen together or not
/// at all.
///
/// With no `jarrah.toml` above `entry`, both modes fall back to the
/// stdlib and filesystem-relative imports — the behaviour of a bare
/// `jarrah run foo.jrh`.
pub fn project_for(entry: &Path, mode: Mode) -> Project {
    let manifest = find(entry);
    let src_roots = manifest
        .as_ref()
        .map(|m| m.src_roots.clone())
        .unwrap_or_default();
    let mut old_names: Vec<OldName> = manifest
        .as_ref()
        .and_then(|m| m.old_name.clone())
        .into_iter()
        .collect();
    let builder = Session::builder().src_roots(src_roots);
    match (mode, manifest) {
        (Mode::Check, Some(m)) => {
            let mut registry = jarrah::Registry::new();
            let interfaces = load_interfaces(&m, &mut registry);
            for (path, _) in &interfaces {
                if !old_names.iter().any(|o| o.path == *path) {
                    old_names.extend(OldName::of(path));
                }
            }
            Project {
                session: builder.registry(registry).build(),
                interfaces,
                old_names,
            }
        }
        (mode, _) => {
            let script_args = match mode {
                Mode::Run { script_args } => script_args,
                Mode::Check => Vec::new(),
            };
            Project {
                session: builder
                    .modules(jarrah_std::all_modules(script_args))
                    .build(),
                interfaces: Vec::new(),
                old_names,
            }
        }
    }
}

/// Load every interface listed by the manifest into the registry (live
/// registrations win on name clashes). Returns the combined definition
/// index (file path per entry for goto-definition).
pub fn load_interfaces(
    manifest: &Manifest,
    reg: &mut jarrah::Registry,
) -> Vec<(PathBuf, JrhiIndex)> {
    let mut indexes = Vec::new();
    for path in &manifest.interfaces {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let (diags, index) = jarrah_compiler::jrhi::load(&text, reg);
                for d in diags {
                    let (line, col) = line_col(&text, d.span.lo as usize);
                    eprintln!(
                        "warning: {}:{line}:{col}: [{}] {}",
                        path.display(),
                        d.code,
                        d.message
                    );
                }
                indexes.push((path.clone(), index));
            }
            Err(e) => {
                eprintln!("warning: cannot read interface {}: {e}", path.display());
            }
        }
    }
    indexes
}
