//! `wscript repl` driven through the binary, with the lines on stdin.

use std::io::Write as _;
use std::process::{Command, Stdio};

/// Run the lines in one session: what it printed on stdout and on stderr.
fn repl(lines: &str) -> (String, String) {
    let history = std::env::temp_dir().join(format!("wscript-repl-{}", std::process::id()));
    let mut child = Command::new(env!("CARGO_BIN_EXE_wscript"))
        .arg("repl")
        .env("WSCRIPT_HISTORY", &history)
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
