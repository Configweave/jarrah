//! The program with the file names of today and with those of wscript, the old
//! name of the language. Both work alike, and an old name gives one warning
//! for each file on stderr.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use jarrah_cli::manifest::{Mode, project_for};

struct Names {
    script: &'static str,
    interface: &'static str,
    manifest: &'static str,
}

const NEW: Names = Names {
    script: "jrh",
    interface: "jrhi",
    manifest: "jarrah.toml",
};
const OLD: Names = Names {
    script: "wscript",
    interface: "wscripti",
    manifest: "wscript.toml",
};

fn write(base: &Path, path: &str, text: &str) {
    let path = base.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn empty_dir(name: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("old-names-{name}"));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    base
}

/// A project that uses each kind of file: `main` for `run`, and `checked`,
/// which calls the interface, for `check`.
fn project(name: &str, names: &Names) -> PathBuf {
    let base = empty_dir(name);
    let ext = names.script;
    let uses = format!("use near\nuse rooted\nuse \"./lib/far.{ext}\"\n");
    let sum = "near::n() + rooted::n() + far::n()";
    write(
        &base,
        &format!("main.{ext}"),
        &format!("{uses}fn main() -> int {{ println(\"out\")\n{sum} }}"),
    );
    write(
        &base,
        &format!("checked.{ext}"),
        &format!("{uses}use host\nfn main() -> int {{ host::twice({sum}) }}"),
    );
    write(&base, &format!("near.{ext}"), "fn n() -> int { 1 }");
    write(&base, &format!("lib/far.{ext}"), "fn n() -> int { 2 }");
    write(&base, &format!("roots/rooted.{ext}"), "fn n() -> int { 4 }");
    write(
        &base,
        &format!("api.{}", names.interface),
        "mod host {\n    fn twice(a0: int) -> int\n}\n",
    );
    write(
        &base,
        names.manifest,
        &format!(
            "interfaces = [\"api.{}\"]\nsrc_roots = [\"roots\"]\n",
            names.interface
        ),
    );
    base
}

struct Output {
    code: i32,
    out: String,
    err: String,
}

fn jarrah(dir: &Path, args: &[&str], input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jarrah"))
        .args(args)
        .current_dir(dir)
        .env("JARRAH_HISTORY", dir.join("history"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let _ = stdin.write_all(input.as_bytes());
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    Output {
        code: output.status.code().unwrap(),
        out: String::from_utf8(output.stdout).unwrap(),
        err: String::from_utf8(output.stderr).unwrap(),
    }
}

/// Exactly one warning for each of these files, with the new name in it.
#[track_caller]
fn assert_warnings(err: &str, files: &[(&str, &str)]) {
    let headers: Vec<&str> = err
        .lines()
        .filter(|l| l.contains("[W0003]") || l.starts_with("warning: "))
        .collect();
    assert_eq!(headers.len(), files.len(), "{err}");
    for (old, new) in files {
        let about = headers
            .iter()
            .filter(|l| l.contains(&format!("{old}`")) && l.contains(&format!("{new}`")));
        assert_eq!(about.count(), 1, "{old}: {err}");
    }
}

const IMPORTS: [(&str, &str); 3] = [
    ("near.wscript", "near.jrh"),
    ("rooted.wscript", "rooted.jrh"),
    ("far.wscript", "far.jrh"),
];
const MANIFEST: (&str, &str) = ("wscript.toml", "jarrah.toml");

#[test]
fn run_takes_both_names() {
    let new = jarrah(&project("run-new", &NEW), &["run", "main.jrh"], "");
    assert_eq!((new.code, &*new.out, &*new.err), (7, "out\n", ""));

    let old = jarrah(&project("run-old", &OLD), &["run", "main.wscript"], "");
    assert_eq!((old.code, &*old.out), (7, "out\n"), "{}", old.err);
    let mut files = vec![MANIFEST, ("main.wscript", "main.jrh")];
    files.extend(IMPORTS);
    assert_warnings(&old.err, &files);
}

/// `check` reads the interface file too.
#[test]
fn check_takes_both_names() {
    let new = jarrah(&project("check-new", &NEW), &["check", "checked.jrh"], "");
    assert_eq!((new.code, &*new.out, &*new.err), (0, "", ""));

    let old = jarrah(
        &project("check-old", &OLD),
        &["check", "checked.wscript"],
        "",
    );
    assert_eq!((old.code, &*old.out), (0, ""), "{}", old.err);
    let mut files = vec![
        MANIFEST,
        ("api.wscripti", "api.jrhi"),
        ("checked.wscript", "checked.jrh"),
    ];
    files.extend(IMPORTS);
    assert_warnings(&old.err, &files);
}

/// The repl compiles its `use` lines again with each line, and warns once.
#[test]
fn the_repl_takes_both_names() {
    let session = |names: &Names, dir: &str| {
        let lines = format!(
            "use near\nuse rooted\nuse \"./lib/far.{}\"\n\
             fn sum() -> int {{ near::n() + rooted::n() + far::n() }}\n\
             nope\nsum()\nsum() * 100\n",
            names.script
        );
        let output = jarrah(&project(dir, names), &["repl"], &lines);
        assert_eq!(output.code, 0);
        assert!(
            output.out.lines().any(|l| l.ends_with("700")),
            "{}",
            output.out
        );
        output.err
    };
    // The line `nope` is an error in both, and it shows no warning again.
    assert_warnings(&session(&NEW, "repl-new"), &[]);
    let mut files = vec![MANIFEST];
    files.extend(IMPORTS);
    assert_warnings(&session(&OLD, "repl-old"), &files);
}

#[test]
fn the_new_name_wins_when_both_files_are_there() {
    let base = empty_dir("both");
    write(&base, "jarrah.toml", "src_roots = [\"new\"]");
    write(&base, "wscript.toml", "src_roots = [\"old\"]");
    write(&base, "new/x.jrh", "fn n() -> int { 1 }");
    write(&base, "new/x.wscript", "fn n() -> int { 2 }");
    write(&base, "old/x.jrh", "fn n() -> int { 3 }");
    write(&base, "main.jrh", "use x\nfn main() -> int { x::n() }");
    let output = jarrah(&base, &["run", "main.jrh"], "");
    assert_eq!(output.code, 1, "{}", output.err);
    assert_warnings(&output.err, &[MANIFEST, ("new/x.wscript", "new/x.jrh")]);
}

/// Our other projects use `.ws` and give the path themselves.
#[test]
fn an_explicit_path_with_ws_works() {
    let base = empty_dir("ws");
    write(
        &base,
        "main.ws",
        "use \"./x.ws\"\nfn main() -> int { x::n() }",
    );
    write(&base, "x.ws", "fn n() -> int { 3 }");
    for (command, code) in [("run", 3), ("check", 0)] {
        let output = jarrah(&base, &[command, "main.ws"], "");
        assert_eq!((output.code, &*output.err), (code, ""));
    }
}

/// The nearest manifest counts, whatever its name. An interface that the
/// manifest lists two times has one warning.
#[test]
fn old_names_of_a_project_are_listed_once() {
    let old = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/old-names");
    let names = |entry: &Path, mode| -> Vec<String> {
        let project = project_for(entry, mode);
        let name = |o: &jarrah_cli::manifest::OldName| {
            o.path.file_name().unwrap().to_string_lossy().into_owned()
        };
        project.old_names.iter().map(name).collect()
    };
    let run = || Mode::Run {
        script_args: vec![],
    };
    let entry = old.join("main.wscript");
    assert_eq!(names(&entry, Mode::Check), ["wscript.toml", "api.wscripti"]);
    assert_eq!(names(&entry, run()), ["wscript.toml"]);

    let base = empty_dir("nearest");
    write(&base, "jarrah.toml", "");
    write(
        &base,
        "inner/wscript.toml",
        "interfaces = [\"api.wscripti\", \"api.wscripti\"]",
    );
    write(&base, "inner/api.wscripti", "");
    let entry = base.join("inner/main.jrh");
    assert_eq!(names(&entry, Mode::Check), ["wscript.toml", "api.wscripti"]);
    assert_eq!(names(&base.join("main.jrh"), Mode::Check), [] as [&str; 0]);
}
