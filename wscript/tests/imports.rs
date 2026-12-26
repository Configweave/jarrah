//! Which files `use` loads through the default, filesystem resolver: script
//! files below the directory of the entry file or below a source root, and
//! nothing else.

use std::path::{Path, PathBuf};

use wscript::{CompileFailure, Compiled, Session};

const SECRET: &str = "root:x:0:0:hidden";
const HELPER: &str = "fn n() -> int { 7 }";

/// `<tmp>/<name>/` with an empty `project/` in it. The files that a script in
/// `project/` must not reach go beside it.
fn tree(name: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("imports-{name}"));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("project")).unwrap();
    base
}

fn write(path: PathBuf, text: &str) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    path
}

fn compile_as(
    entry: &Path,
    roots: Vec<PathBuf>,
    import: &str,
) -> Result<Compiled, CompileFailure> {
    Session::builder().src_roots(roots).build().compile(
        &entry.to_string_lossy(),
        &format!("use {import}\nfn main() -> int {{ x::n() }}"),
    )
}

fn compile(base: &Path, roots: Vec<PathBuf>, import: &str) -> Result<Compiled, CompileFailure> {
    compile_as(&base.join("project/main.wscript"), roots, import)
}

/// The import is an error, and no text but the entry's reaches the host.
#[track_caller]
fn assert_refused(result: Result<Compiled, CompileFailure>) -> String {
    let Err(failure) = result else {
        panic!("the import must be refused");
    };
    assert_eq!(
        failure.sources.len(),
        1,
        "only the entry file may be loaded: {:?}",
        failure.sources
    );
    let first = failure.diags.first().expect("a diagnostic");
    assert_eq!(first.code, "E0200", "{:?}", failure.diags);
    first.message.clone()
}

#[track_caller]
fn assert_loaded(result: Result<Compiled, CompileFailure>) {
    match result {
        Ok(c) => assert_eq!(c.sources.len(), 2, "the entry and the import"),
        Err(f) => panic!("the import must load: {:?}", f.diags),
    }
}

#[test]
fn a_parent_path_does_not_leave_the_entry_directory() {
    let base = tree("parent");
    write(base.join("outside.wscript"), HELPER);
    assert_refused(compile(&base, vec![], "\"../outside.wscript\" as x"));
    assert_refused(compile(
        &base,
        vec![],
        "\"./../project/../outside.wscript\" as x",
    ));
}

/// The comparison is by path component, not by string prefix.
#[test]
fn a_sibling_directory_with_the_same_prefix_is_outside() {
    let base = tree("prefix");
    write(base.join("project-old/x.wscript"), HELPER);
    assert_refused(compile(&base, vec![], "\"../project-old/x.wscript\" as x"));
}

#[test]
fn an_absolute_path_does_not_leave_the_entry_directory() {
    let base = tree("absolute");
    let outside = write(base.join("outside.wscript"), HELPER);
    let import = format!("{:?} as x", outside.to_string_lossy());
    assert_refused(compile(&base, vec![], &import));
}

#[test]
fn a_file_with_another_ending_is_not_loaded() {
    let base = tree("ending");
    write(base.join("project/passwd"), SECRET);
    write(base.join("project/notes.txt"), SECRET);
    for import in ["\"./passwd\" as x", "\"./notes.txt\" as x"] {
        let message = assert_refused(compile(&base, vec![], import));
        assert!(message.contains("`.wscript`"), "{message}");
    }
}

/// The review's own case: a system file, by its absolute path.
#[cfg(unix)]
#[test]
fn a_system_file_is_not_loaded() {
    let base = tree("system");
    assert_refused(compile(&base, vec![], "\"/etc/passwd\" as x"));
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_does_not_leave_the_entry_directory() {
    use std::os::unix::fs::symlink;
    let base = tree("symlink");
    let outside = write(base.join("outside.wscript"), HELPER);
    write(base.join("elsewhere/lib.wscript"), HELPER);
    symlink(&outside, base.join("project/x.wscript")).unwrap();
    symlink(base.join("elsewhere"), base.join("project/linked")).unwrap();

    assert_refused(compile(&base, vec![], "\"./x.wscript\""));
    assert_refused(compile(&base, vec![], "x"));
    assert_refused(compile(&base, vec![], "\"./linked/lib.wscript\" as x"));
}

/// The ending that counts is the one of the file that is read.
#[cfg(unix)]
#[test]
fn a_symbolic_link_does_not_hide_another_ending() {
    let base = tree("symlink-ending");
    let secret = write(base.join("project/secret.env"), SECRET);
    std::os::unix::fs::symlink(secret, base.join("project/x.wscript")).unwrap();
    assert_refused(compile(&base, vec![], "\"./x.wscript\""));
}

/// The answer for a file outside is the one for a file that is not there, so
/// an import does not tell a script which files exist.
#[test]
fn a_refused_file_looks_like_a_missing_one() {
    let base = tree("oracle");
    write(base.join("there.wscript"), HELPER);
    let there = assert_refused(compile(&base, vec![], "\"../there.wscript\" as x"));
    let gone = assert_refused(compile(&base, vec![], "\"../gone.wscript\" as x"));
    assert_eq!(there.replace("there", "gone"), gone);
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_inside_the_entry_directory_loads() {
    let base = tree("symlink-inside");
    let real = write(base.join("project/v2/real.wscript"), HELPER);
    std::os::unix::fs::symlink(real, base.join("project/x.wscript")).unwrap();
    assert_loaded(compile(&base, vec![], "x"));
}

#[test]
fn files_below_the_entry_directory_load() {
    let base = tree("below");
    let x = write(base.join("project/x.wscript"), HELPER);
    write(base.join("project/sub/x.wscript"), HELPER);
    assert_loaded(compile(&base, vec![], "x"));
    assert_loaded(compile(&base, vec![], "\"./x.wscript\""));
    assert_loaded(compile(&base, vec![], "\"./sub/x.wscript\""));
    assert_loaded(compile(&base, vec![], "\"../project/x.wscript\""));
    let absolute = format!("{:?}", x.to_string_lossy());
    assert_loaded(compile(&base, vec![], &absolute));
}

/// An imported file can reach back up to the entry's directory: the limit is
/// the directory of the entry file, not that of the importing file.
#[test]
fn an_imported_file_reaches_the_entry_directory() {
    let base = tree("nested");
    write(
        base.join("project/sub/x.wscript"),
        "use \"../y.wscript\"\nfn n() -> int { y::m() }",
    );
    write(base.join("project/y.wscript"), "fn m() -> int { 7 }");
    match compile(&base, vec![], "\"./sub/x.wscript\"") {
        Ok(c) => assert_eq!(c.sources.len(), 3),
        Err(f) => panic!("{:?}", f.diags),
    }
}

/// A source root opens its directory to both forms of `use`.
#[test]
fn files_below_a_source_root_load() {
    let base = tree("root");
    write(base.join("lib/x.wscript"), HELPER);
    let roots = vec![base.join("lib")];
    assert_loaded(compile(&base, roots.clone(), "x"));
    assert_loaded(compile(&base, roots, "\"../lib/x.wscript\""));
    assert_refused(compile(&base, vec![], "\"../lib/x.wscript\""));
}

/// A host with an ending of its own keeps it: the ending of the entry file is
/// good for the imports too, and for nothing else.
#[test]
fn an_import_can_have_the_ending_of_the_entry_file() {
    let base = tree("own-ending");
    write(base.join("project/x.ws"), HELPER);
    write(base.join("project/x.txt"), SECRET);
    let entry = base.join("project/main.ws");
    assert_loaded(compile_as(&entry, vec![], "\"./x.ws\""));
    assert_refused(compile_as(&entry, vec![], "\"./x.txt\""));
    assert_refused(compile(&base, vec![], "\"./x.ws\""));
}
