//! The file names of wscript, the old name of the language, still load. The
//! host gets one warning for each file with an old name: `W0003`, with the
//! other warnings of the compiler.

use std::path::{Path, PathBuf};

use jarrah::{Compiled, RunOutcome, Session, VmConfig};

/// `<tmp>/<name>/` with these files in it.
fn tree(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("old-names-{name}"));
    let _ = std::fs::remove_dir_all(&base);
    for (path, text) in files {
        let path = base.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    base
}

fn compile(session: &Session, entry: &Path) -> Compiled {
    let source = std::fs::read_to_string(entry).unwrap();
    session
        .compile(&entry.to_string_lossy(), &source)
        .unwrap_or_else(|f| panic!("{}: {:?}", entry.display(), f.diags))
}

/// Compile and run an entry file of the tree: what `main` returned, and the
/// warnings, with the paths relative to the tree.
fn run(base: &Path, entry: &str) -> (u8, Vec<String>) {
    let session = Session::builder()
        .src_roots(vec![base.join("roots")])
        .build();
    let compiled = compile(&session, &base.join(entry));
    let warnings = compiled.warnings.iter().map(|d| {
        assert_eq!(d.code, "W0003");
        d.message.replace(&format!("{}/", base.display()), "")
    });
    let warnings = warnings.collect();
    match session.run(&compiled, VmConfig::default()) {
        RunOutcome::Exited(code) => (code, warnings),
        other => panic!("{other:?}"),
    }
}

/// The warning for a script with the old ending.
fn old(stem: &str) -> String {
    format!(
        "`{stem}.wscript` has a file name of wscript, the old name of jarrah; \
         rename it to `{stem}.jrh`"
    )
}

const ONE: &str = "fn n() -> int { 1 }";
const TWO: &str = "fn n() -> int { 2 }";

#[test]
fn each_form_of_import_loads_both_names() {
    for ext in ["jrh", "wscript"] {
        let main = format!(
            "use near\nuse rooted\nuse \"./sub/far.{ext}\"\n\
             fn main() -> int {{ near::n() + rooted::n() + far::n() }}"
        );
        let base = tree(
            &format!("forms-{ext}"),
            &[
                (&format!("main.{ext}"), &main),
                (&format!("near.{ext}"), ONE),
                (&format!("roots/rooted.{ext}"), TWO),
                (&format!("sub/far.{ext}"), "fn n() -> int { 4 }"),
            ],
        );
        let (code, warnings) = run(&base, &format!("main.{ext}"));
        assert_eq!(code, 7);
        match ext {
            "jrh" => assert_eq!(warnings, [] as [&str; 0]),
            _ => assert_eq!(
                warnings,
                [
                    old("main"),
                    old("near"),
                    old("roots/rooted"),
                    old("./sub/far")
                ]
            ),
        }
    }
}

/// `use x` takes the new name and warns about the two files.
#[test]
fn a_bare_name_takes_the_new_file_of_two() {
    let main = "use x\nfn main() -> int { x::n() }";
    let base = tree(
        "both-bare",
        &[("main.jrh", main), ("x.jrh", ONE), ("x.wscript", TWO)],
    );
    let (code, warnings) = run(&base, "main.jrh");
    assert_eq!(code, 1);
    assert_eq!(
        warnings,
        ["`x.jrh` is used, and `x.wscript` beside it is ignored; \
          delete the file with the old name"]
    );
}

/// `use "./x.wscript"` means that file, also with `x.jrh` beside it.
#[test]
fn an_explicit_path_is_exactly_that_file() {
    let importing = |ext| format!("use \"./x.{ext}\"\nfn main() -> int {{ x::n() }}");
    let base = tree(
        "both-explicit",
        &[
            ("new.jrh", &importing("jrh")),
            ("old.jrh", &importing("wscript")),
            ("x.jrh", ONE),
            ("x.wscript", TWO),
        ],
    );
    assert_eq!(run(&base, "new.jrh"), (1, vec![]));
    assert_eq!(run(&base, "old.jrh"), (2, vec![old("./x")]));
}

/// The directory counts before the ending: the file beside the importing one
/// wins, as it did before there were two endings.
#[test]
fn a_near_old_file_wins_over_a_new_one_in_a_source_root() {
    let main = "use x\nfn main() -> int { x::n() }";
    let base = tree(
        "near",
        &[
            ("main.jrh", main),
            ("x.wscript", TWO),
            ("roots/x.jrh", ONE),
        ],
    );
    assert_eq!(run(&base, "main.jrh"), (2, vec![old("x")]));
}

/// Old and new files import each other, and a file that is imported two times
/// or is the entry file too has one warning.
#[test]
fn a_file_has_one_warning() {
    let base = tree(
        "once",
        &[
            (
                "main.wscript",
                "use a\nuse b\nfn main() -> int { a::n() + b::n() }\nfn one() -> int { 1 }",
            ),
            (
                "a.jrh",
                "use b\nuse \"./main.wscript\"\nfn n() -> int { b::n() + main::one() }",
            ),
            ("b.wscript", "use c\nfn n() -> int { c::n() }"),
            ("c.jrh", TWO),
        ],
    );
    assert_eq!(run(&base, "main.wscript"), (5, vec![old("main"), old("b")]));
}

/// A link that keeps the old name alive is not a second file.
#[cfg(unix)]
#[test]
fn a_link_from_the_old_name_to_the_new_one_is_one_file() {
    let main = "use x\nfn main() -> int { x::n() }";
    let base = tree("link", &[("main.jrh", main), ("x.jrh", ONE)]);
    std::os::unix::fs::symlink("x.jrh", base.join("x.wscript")).unwrap();
    assert_eq!(run(&base, "main.jrh"), (1, vec![]));
}

/// An import does not tell what is outside of the directories it may read.
#[cfg(unix)]
#[test]
fn an_old_file_that_may_not_be_read_is_not_named() {
    let main = "use x\nfn main() -> int { x::n() }";
    let base = tree(
        "outside",
        &[
            ("project/main.jrh", main),
            ("project/x.jrh", ONE),
            ("secret.wscript", TWO),
        ],
    );
    std::os::unix::fs::symlink("../secret.wscript", base.join("project/x.wscript")).unwrap();
    assert_eq!(run(&base, "project/main.jrh"), (1, vec![]));
}

/// The warning for an import points at the `use` line, that of the entry file
/// at its start. A program that does not compile has them too.
#[test]
fn the_warning_has_a_place() {
    let main = "// first line\nuse x\nfn main() -> int { nope }";
    let base = tree("place", &[("main.wscript", main), ("x.wscript", ONE)]);
    let session = Session::builder().build();
    let entry = base.join("main.wscript").to_string_lossy().into_owned();
    let Err(failure) = session.compile(&entry, main) else {
        panic!("`nope` is not defined");
    };
    let analysis = session.analyze(&entry, main);
    for diags in [&failure.diags, &analysis.check.diags] {
        let old: Vec<_> = diags.iter().filter(|d| d.code == "W0003").collect();
        let mut starts: Vec<u32> = old.iter().map(|d| d.span.lo).collect();
        starts.sort();
        assert_eq!(starts, [0, 14], "{diags:?}");
        assert!(old.iter().all(|d| d.severity == jarrah::Severity::Warning));
    }
}

/// `.ws` is an ending of our other projects. It is not an old name.
#[test]
fn a_program_with_the_ending_of_a_host_has_no_warning() {
    let main = "use \"./x.ws\"\nfn main() -> int { x::n() }";
    let base = tree("ws", &[("main.ws", main), ("x.ws", ONE)]);
    assert_eq!(run(&base, "main.ws"), (1, vec![]));
}
