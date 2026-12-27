//! `jarrah repl` driven through the binary, with the lines on stdin.

use std::io::Write as _;
use std::process::{Command, Stdio};

/// Run the lines in one session: what it printed on stdout and on stderr.
fn repl(lines: &str) -> (String, String) {
    let history = std::env::temp_dir().join(format!("jarrah-repl-{}", std::process::id()));
    let mut child = Command::new(env!("CARGO_BIN_EXE_jarrah"))
        .arg("repl")
        .env("JARRAH_HISTORY", &history)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(lines.as_bytes()).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let _ = std::fs::remove_file(&history);
    (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

/// Each line is a unit of its own, and a new `fn` moves the numbers of the
/// functions after it.
#[test]
fn a_function_field_works_after_a_new_declaration() {
    let (out, err) = repl(
        "struct H { f: fn(int) -> int }\n\
         let h = H { f: |x: int| x + 1 }\n\
         fn other(x: int) -> int { x * 1000 }\n\
         (h.f)(5)\n",
    );
    assert_eq!(err, "", "{out}");
    assert!(out.lines().any(|l| l.ends_with("6")), "{out}");
}

#[test]
fn a_dyn_field_works_after_a_new_declaration() {
    let (out, err) = repl(
        "trait Speak { fn speak(self) -> string }\n\
         struct Dog { name: string }\n\
         impl Speak for Dog { fn speak(self) -> string { self.name } }\n\
         struct Zoo { d: dyn Speak }\n\
         let z = Zoo { d: Dog { name: \"rex\" } }\n\
         struct Cat { name: string }\n\
         impl Speak for Cat { fn speak(self) -> string { \"cat\" } }\n\
         fn first(x: int) -> int { x }\n\
         z.d.speak()\n",
    );
    assert_eq!(err, "", "{out}");
    assert!(out.lines().any(|l| l.ends_with("rex")), "{out}");
}

/// `show` runs in the unit of the `let` line, which was compiled before
/// `Dog` existed.
#[test]
fn an_earlier_function_shows_a_type_declared_later() {
    let session = |display: &str| {
        repl(&format!(
            "trait Speak {{ fn speak(self) -> string }}\n\
             struct H {{ f: fn(dyn Speak) -> string }}\n\
             fn show(s: dyn Speak) -> string {{ str(s) }}\n\
             let h = H {{ f: show }}\n\
             struct Dog {{ name: string }}\n\
             impl Speak for Dog {{ fn speak(self) -> string {{ self.name }} }}\n\
             {display}\
             (h.f)(Dog {{ name: \"rex\" }})\n"
        ))
    };
    let (out, err) = session("");
    assert_eq!(err, "", "{out}");
    assert!(out.contains("Dog { name: \"rex\" }"), "{out}");

    let (out, err) =
        session("impl Display for Dog { fn fmt(self) -> string { \"dog \" + self.name } }\n");
    assert_eq!(err, "", "{out}");
    assert!(out.lines().any(|l| l.ends_with("dog rex")), "{out}");
}

/// The program was called `wscript` before, with its history in
/// `wscript/history`. The first session reads it and saves to the new place,
/// later sessions read only the new file, and the old file stays as it was.
#[test]
fn the_old_history_is_read_when_there_is_no_new_one() {
    let state = std::env::temp_dir().join(format!("jarrah-state-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&state);
    let old = state.join("wscript/history");
    let new = state.join("jarrah/history");
    let chosen = state.join("chosen");
    let session = |line: &str, history: Option<&std::path::Path>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_jarrah"));
        command
            .arg("repl")
            .env("XDG_STATE_HOME", &state)
            .env_remove("JARRAH_HISTORY")
            .env_remove("WSCRIPT_HISTORY")
            .stdin(Stdio::piped())
            .stdout(Stdio::null());
        if let Some(path) = history {
            command.env("JARRAH_HISTORY", path);
        }
        let mut child = command.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(line.as_bytes()).unwrap();
        drop(stdin);
        assert!(child.wait().unwrap().success());
    };
    let read = |path: &std::path::Path| std::fs::read_to_string(path).unwrap();

    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::write(&old, "#V2\n1 + 1\n").unwrap();
    session("2 + 2\n", None);
    assert_eq!(read(&old), "#V2\n1 + 1\n");
    assert_eq!(read(&new), "#V2\n1 + 1\n2 + 2\n");

    std::fs::write(&old, "#V2\n9 + 9\n").unwrap();
    session("3 + 3\n", None);
    assert_eq!(read(&new), "#V2\n1 + 1\n2 + 2\n3 + 3\n");

    session("4 + 4\n", Some(&chosen));
    assert_eq!(read(&chosen), "#V2\n4 + 4\n");

    std::fs::remove_dir_all(&state).unwrap();
}
