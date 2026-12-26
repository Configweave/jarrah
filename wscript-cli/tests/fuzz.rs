//! Random source text for the lexer, the parser, the checker and the emitter.
//!
//! Each case is a script of the repository with a few random changes, or text
//! made from random tokens. A script may be wrong in every way, so the only
//! claims are that the compiler
//!
//! - does not panic, overflow its stack or run without an end,
//! - puts each diagnostic on text that exists,
//! - reports no internal error (`E9999`), and
//! - emits bytecode that [`wscript_core::verify`] accepts.
//!
//! Nothing is executed: the scripts remove files and start processes.
//!
//! The seed is fixed, so `just ci::check` tries the same cases each time, up
//! to [`GATE_TIME`]. `just fuzz-run <seconds> <seed>` runs longer. A case
//! depends only on the seed and its number.
//!
//! A failure is shortened, printed and written to `target/tmp`. A stack
//! overflow ends the process before that: run the same seed again with
//! `WSCRIPT_FUZZ_TRACE=1`, which writes each input there before its case, so
//! that the last one stays. This is not the default because the wait for a
//! busy disk can take most of the time of the run.

use std::collections::{BTreeMap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wscript::{
    Diagnostic, ImportSpec, Registry, ResolvedSource, Session, Severity, SourceMap, SourceResolver,
};
use wscript_compiler::{lexer, wscripti};
use wscript_core::verify::verify_report;

const GATE_SEED: u64 = 1;
/// The end of the run in `just ci::check`, whichever comes first.
const GATE_CASES: u64 = 10_000;
const GATE_TIME: Duration = Duration::from_secs(12);
/// A case takes milliseconds. One that takes this long does not end, and it
/// can fill the memory of the machine while the test waits.
const STUCK: Duration = Duration::from_secs(10);
/// Inputs are cut here, so that a slow case is slow for its shape.
const MAX_INPUT: usize = 32 * 1024;
/// How many tries [`shorten`] has for one failure.
const SHORTEN_TRIES: usize = 2_000;

// ------------------------------------------------------------------ input

/// SplitMix64: small, and the same on each platform.
struct Rng(u64);

impl Rng {
    fn for_case(seed: u64, case: u64) -> Rng {
        let mut rng = Rng(seed);
        Rng(rng.next() ^ case.wrapping_mul(0xA24B_AED4_963E_E407))
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number below `n`, which is not 0.
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<'a, T: ?Sized>(&mut self, items: &[&'a T]) -> &'a T {
        items[self.below(items.len())]
    }
}

#[rustfmt::skip]
const TOKENS: &[&str] = &[
    "fn", "let", "if", "else", "while", "for", "in", "loop", "match", "return", "break",
    "continue", "struct", "enum", "impl", "trait", "dyn", "use", "as", "const", "unit", "weak",
    "true", "false", "self", "Self", "_", "main", "x", "T",
    "int", "float", "bool", "string", "char", "List", "Map", "Option", "Result", "Value",
    "Some", "None", "Ok", "Err", "List[int]", "Option[T]", "Result[int, string]", "fn(int) -> int",
    "(", ")", "[", "]", "{", "}", "#{", "#[derive(Eq, Ord, Hash, Clone)]", "#[", "()", "[]", "{}",
    "+", "-", "*", "/", "%", "=", "==", "!=", "<", "<=", ">", ">=", "&&", "||", "!", "?", "|",
    "+=", "-=", "*=", "/=", "%=", ".", "..", "..=", ",", ";", ":", "::", "->", "=>", "&", "@", "$",
    "0", "1", "-1", "65536", "9223372036854775807", "9223372036854775808", "-9223372036854775808",
    "99999999999999999999", "0x", "0xffffffffffffffff", "0b2", "1_", "1.", "1.5", "1e", "1e999",
    "5e-324", "1.0ms", "10kg", "\"", "'", "\"\"", "''", "'a'", "'\\u{110000}'", "'\\u{41}'",
    "\"{\"", "\"}\"", "\"{x}\"", "\"{x:>8.3}\"", "\"{{}}\"", "\"a{\"b{x}\"}c\"", "\"\\", "\\",
    "/*", "*/", "//", "///", "\n", " ",
];

const OPERATORS: &[&str] = &[
    "+", "-", "*", "/", "%", "==", "!=", "<", "<=", ">", ">=", "&&", "||", "=", "+=", "-=", "..",
    "..=", "|", "?", ".", "::",
];

const CHARS: &[&str] = &[
    "\0", "\t", "\r", "\r\n", "\u{b}", "\u{7f}", "é", "ß", "日", "😀", "e\u{301}", "\u{200b}",
    "\u{202e}", "\u{feff}", "\u{2028}", "\"", "'", "\\", "\\é", "\\x", "\\u{", "{", "}", "`", "~",
    "^",
];

/// Text before and after an expression, a type, a pattern or a block.
const NESTS: &[(&str, &str)] = &[
    ("(", ")"),
    ("[", "]"),
    ("{", "}"),
    ("#{1: ", "}"),
    ("\"{", "}\""),
    ("-", ""),
    ("!", ""),
    ("Some(", ")"),
    ("List[", "]"),
    ("Option[", "]"),
    ("fn(", ") -> int"),
    ("|x| ", ""),
    ("if true { ", " } else { 0 }"),
    ("match 0 { _ => ", " }"),
    ("while true { ", " }"),
    ("", ".clone()"),
    ("", "[0]"),
    ("", "?"),
    ("1 + ", ""),
    ("", " + 1"),
    ("/*", "*/"),
];

/// Words, runs of white space, and single other characters.
fn split(src: &str) -> Vec<&str> {
    fn class(c: char) -> u8 {
        match c {
            _ if c.is_alphanumeric() || c == '_' => 0,
            _ if c.is_whitespace() => 1,
            _ => 2,
        }
    }
    let mut out = Vec::new();
    let mut start = 0;
    let mut last = 2;
    for (at, c) in src.char_indices() {
        if at > start && (class(c) != last || last == 2) {
            out.push(&src[start..at]);
            start = at;
        }
        last = class(c);
    }
    if start < src.len() {
        out.push(&src[start..]);
    }
    out
}

fn is_word(piece: &str) -> bool {
    piece.starts_with(|c: char| c.is_alphanumeric() || c == '_')
}

fn some_range(rng: &mut Rng, len: usize, most: usize) -> std::ops::Range<usize> {
    let lo = rng.below(len);
    let hi = (lo + 1 + rng.below(most)).min(len);
    lo..hi
}

fn random_tokens(rng: &mut Rng) -> String {
    let mut out = String::new();
    if rng.below(2) == 0 {
        out.push_str("fn main() { ");
    }
    for _ in 0..1 + rng.below(60) {
        out.push_str(match rng.below(12) {
            0 => rng.pick(CHARS),
            _ => rng.pick(TOKENS),
        });
        if rng.below(3) != 0 {
            out.push(' ');
        }
    }
    out
}

/// Change `src` in one place, or in up to six. `other` gives lines to insert.
fn mutate(rng: &mut Rng, src: &str, other: &str) -> String {
    let mut pieces: Vec<String> = split(src).into_iter().map(String::from).collect();
    // One change often leaves a script that compiles, for the emitter.
    let most = [1, 1, 6][rng.below(3)];
    for _ in 0..1 + rng.below(most) {
        if pieces.is_empty() {
            break;
        }
        let at = rng.below(pieces.len());
        match rng.below(16) {
            // A word for a word of the same script, and an operator for an
            // operator: many of these scripts still compile.
            0..=4 => {
                let words: Vec<usize> =
                    (0..pieces.len()).filter(|&i| is_word(&pieces[i])).collect();
                if !words.is_empty() {
                    let (to, from) = (rng.below(words.len()), rng.below(words.len()));
                    pieces[words[to]] = pieces[words[from]].clone();
                }
            }
            5 => {
                let found: Vec<usize> = (0..pieces.len())
                    .filter(|&i| OPERATORS.contains(&pieces[i].as_str()))
                    .collect();
                if !found.is_empty() {
                    pieces[found[rng.below(found.len())]] = rng.pick(OPERATORS).to_string();
                }
            }
            6 => {
                let range = some_range(rng, pieces.len(), 8);
                pieces.drain(range);
            }
            7 => {
                let range = some_range(rng, pieces.len(), 40);
                let copy = pieces[range].to_vec();
                pieces.splice(at..at, copy);
            }
            8 => {
                let with = rng.below(pieces.len());
                pieces.swap(at, with);
            }
            9 => pieces[at] = rng.pick(TOKENS).to_string(),
            10 => pieces.insert(at, rng.pick(TOKENS).to_string()),
            11 => pieces.insert(at, rng.pick(CHARS).to_string()),
            12 | 13 => {
                let lines: Vec<&str> = other.split_inclusive('\n').collect();
                if !lines.is_empty() {
                    let range = some_range(rng, lines.len(), 12);
                    pieces.insert(at, lines[range].concat());
                }
            }
            14 => {
                let range = some_range(rng, pieces.len(), 6);
                let (open, close) = NESTS[rng.below(NESTS.len())];
                let most = [3, 30, 600, 3_000][rng.below(4)];
                let levels = 1 + rng.below(most);
                pieces.insert(range.end, close.repeat(levels));
                pieces.insert(range.start, open.repeat(levels));
            }
            _ => pieces.truncate(at),
        }
    }
    pieces.concat()
}

/// The scripts that the cases start from.
struct Corpus {
    scripts: Vec<String>,
    interfaces: Vec<String>,
}

#[derive(Clone)]
enum Input {
    Script(String),
    Interface(String),
}

impl Input {
    fn text(&self) -> &str {
        match self {
            Input::Script(text) | Input::Interface(text) => text,
        }
    }

    fn with_text(&self, text: String) -> Input {
        match self {
            Input::Script(_) => Input::Script(text),
            Input::Interface(_) => Input::Interface(text),
        }
    }
}

impl Corpus {
    fn input(&self, seed: u64, case: u64) -> Input {
        let rng = &mut Rng::for_case(seed, case);
        let interface = rng.below(16) == 0;
        let from = if interface {
            &self.interfaces
        } else {
            &self.scripts
        };
        let mut text = if rng.below(10) == 0 {
            random_tokens(rng)
        } else {
            let src = &from[rng.below(from.len())];
            let other = &from[rng.below(from.len())];
            mutate(rng, src, other)
        };
        let mut end = text.len().min(MAX_INPUT);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        if interface {
            Input::Interface(text)
        } else {
            Input::Script(text)
        }
    }
}

// ------------------------------------------------------------------ check

/// `use` finds the scripts of the repository by file name, without the disk.
struct Scripts(HashMap<String, String>);

impl SourceResolver for Scripts {
    fn resolve(&self, _from: &str, spec: ImportSpec) -> Result<ResolvedSource, String> {
        let name = match spec {
            ImportSpec::Name(name) => name,
            ImportSpec::Path(path) => {
                let file = path.rsplit('/').next().unwrap_or(path);
                file.strip_suffix(".wscript").unwrap_or(file)
            }
        };
        let src = self.0.get(name).ok_or("no such script")?;
        Ok(ResolvedSource {
            key: name.to_string(),
            path: format!("{name}.wscript"),
            src: src.clone(),
        })
    }
}

/// `kind` is the same for two inputs that fail for one reason.
struct Failure {
    kind: String,
    detail: String,
}

fn failure(kind: &str, detail: impl Into<String>) -> Failure {
    Failure {
        kind: kind.to_string(),
        detail: detail.into(),
    }
}

/// The place of the last panic, from the panic hook. The payload does not
/// have it, and the compiler panics on a thread of its own.
static PANIC_PLACE: Mutex<String> = Mutex::new(String::new());

fn span_is_on_text(src: &str, lo: u32, hi: u32) -> bool {
    lo <= hi && src.is_char_boundary(lo as usize) && src.is_char_boundary(hi as usize)
}

fn check_diags(
    diags: &[Diagnostic],
    map: &SourceMap,
    sources: &[(String, String)],
) -> Result<(), Failure> {
    for d in diags {
        if d.code == "E9999" {
            return Err(failure(&d.message, format!("{d:?}")));
        }
        for span in std::iter::once(&d.span).chain(d.labels.iter().map(|(span, _)| span)) {
            let on_text = map.files.iter().zip(sources).any(|(file, (_, src))| {
                span.lo >= file.base
                    && span_is_on_text(src, span.lo - file.base, span.hi.max(file.base) - file.base)
            });
            if !on_text {
                return Err(failure(
                    &format!("{} has a span that is not on text", d.code),
                    format!("{d:?}"),
                ));
            }
        }
    }
    Ok(())
}

/// Compile one script as the tools do. `true` when it compiles.
fn check_script(session: &Session, src: &str) -> Result<bool, Failure> {
    for token in lexer::lex(src).tokens {
        if !span_is_on_text(src, token.span.lo, token.span.hi) {
            return Err(failure("a token is not on text", format!("{token:?}")));
        }
    }
    // The way of the language server, then the way of `wscript run`. The
    // second one repeats the first up to the emitter, so a script with an
    // error does not need it.
    let analysis = session.analyze("fuzz.wscript", src);
    check_diags(
        &analysis.parse.diags,
        &analysis.source_map,
        &analysis.sources,
    )?;
    check_diags(
        &analysis.check.diags,
        &analysis.source_map,
        &analysis.sources,
    )?;
    // What an editor asks while the user types.
    let mut caret = src.len() / 2;
    while !src.is_char_boundary(caret) {
        caret -= 1;
    }
    let editor = analysis.editor(session.registry());
    editor.symbol_at(caret as u32);
    editor.completions_at(caret as u32);

    let is_error = |d: &Diagnostic| d.severity == Severity::Error;
    if analysis.parse.diags.iter().any(is_error) || analysis.check.diags.iter().any(is_error) {
        return Ok(false);
    }
    match session.compile("fuzz.wscript", src) {
        Ok(compiled) => {
            verify_report(&compiled.unit)
                .map_err(|report| failure("the bytecode does not verify", report))?;
            Ok(true)
        }
        Err(failed) => {
            check_diags(&failed.diags, &failed.source_map, &failed.sources)?;
            Ok(false)
        }
    }
}

fn check_interface(src: &str) -> Result<bool, Failure> {
    let (diags, _) = wscripti::load(src, &mut Registry::new());
    for d in &diags {
        if !span_is_on_text(src, d.span.lo, d.span.hi) {
            return Err(failure(
                &format!("{} has a span that is not on text", d.code),
                format!("{d:?}"),
            ));
        }
    }
    Ok(diags.is_empty())
}

fn check(session: &Session, input: &Input) -> Result<bool, Failure> {
    let checked = catch_unwind(AssertUnwindSafe(|| match input {
        Input::Script(src) => check_script(session, src),
        Input::Interface(src) => check_interface(src),
    }));
    checked.unwrap_or_else(|payload| {
        let message = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        let place = PANIC_PLACE.lock().unwrap().clone();
        Err(failure(&format!("panic at {place}"), message))
    })
}

// -------------------------------------------------------------------- run

struct Run {
    session: Session,
    /// The text of the current case, for one without an end.
    current: Arc<Mutex<String>>,
    /// Where to write that text before each case, if at all.
    trace: Option<PathBuf>,
    /// One message for each input: silence means that a case does not end.
    alive: Sender<()>,
}

struct Report {
    cases: u64,
    compiled: u64,
    slowest: (Duration, Input),
    /// For each kind of failure the case, the shortest input and the detail.
    failures: BTreeMap<String, (u64, Input, String)>,
}

impl Run {
    fn try_input(&self, input: &Input) -> Result<bool, Failure> {
        if let Some(path) = &self.trace {
            std::fs::write(path, input.text()).expect("target/tmp is writable");
        }
        *self.current.lock().unwrap() = input.text().to_string();
        let result = check(&self.session, input);
        let _ = self.alive.send(());
        result
    }

    fn cases(&self, corpus: &Corpus, seed: u64, cases: u64, time: Duration) -> Report {
        let mut report = Report {
            cases: 0,
            compiled: 0,
            slowest: (Duration::ZERO, Input::Script(String::new())),
            failures: BTreeMap::new(),
        };
        let start = Instant::now();
        while report.cases < cases && start.elapsed() < time {
            let case = report.cases;
            report.cases += 1;
            let input = corpus.input(seed, case);
            let begin = Instant::now();
            let result = self.try_input(&input);
            if begin.elapsed() > report.slowest.0 {
                report.slowest = (begin.elapsed(), input.clone());
            }
            match result {
                Ok(compiled) => report.compiled += u64::from(compiled),
                Err(f) => {
                    let shorter = |(_, known, _): &(u64, Input, String)| {
                        known.text().len() <= input.text().len()
                    };
                    if !report.failures.get(&f.kind).is_some_and(shorter) {
                        report.failures.insert(f.kind, (case, input, f.detail));
                    }
                }
            }
        }
        for (kind, (_, input, _)) in &mut report.failures {
            *input = self.shorten(input, kind);
        }
        report
    }

    /// Remove parts of the input for as long as it fails in the same way.
    fn shorten(&self, input: &Input, kind: &str) -> Input {
        let mut best = input.clone();
        let mut pieces: Vec<String> = split(input.text()).into_iter().map(String::from).collect();
        let mut size = pieces.len().div_ceil(2);
        let mut tries = 0;
        while size > 0 {
            let mut at = 0;
            let mut removed = false;
            while at < pieces.len() && tries < SHORTEN_TRIES {
                tries += 1;
                let mut fewer = pieces.clone();
                fewer.drain(at..(at + size).min(pieces.len()));
                let candidate = input.with_text(fewer.concat());
                if self.try_input(&candidate).is_err_and(|f| f.kind == kind) {
                    pieces = fewer;
                    best = candidate;
                    removed = true;
                } else {
                    at += size;
                }
            }
            if size > 1 || !removed {
                size /= 2;
            }
        }
        best
    }
}

fn sources_in(dir: &str, ext: &str, out: &mut Vec<PathBuf>) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut dirs = vec![root.join(dir)];
    while let Some(dir) = dirs.pop() {
        let entries = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
        for path in entries.map(|e| e.unwrap().path()) {
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|x| x == ext) {
                out.push(path);
            }
        }
    }
}

fn read(paths: &[PathBuf]) -> Vec<String> {
    let read = |p| std::fs::read_to_string(p).expect("a readable source file");
    paths.iter().map(read).collect()
}

fn env_number(name: &str) -> Option<u64> {
    let text = std::env::var(name).ok()?;
    let number = text.parse();
    Some(number.unwrap_or_else(|_| panic!("{name} must be a number, not `{text}`")))
}

#[test]
fn random_source_text_does_not_break_the_compiler() {
    let seed = env_number("WSCRIPT_FUZZ_SEED").unwrap_or(GATE_SEED);
    let (cases, time) = match env_number("WSCRIPT_FUZZ_SECONDS") {
        Some(seconds) => (u64::MAX, Duration::from_secs(seconds)),
        None => (GATE_CASES, GATE_TIME),
    };

    let (mut scripts, mut interfaces) = (Vec::new(), Vec::new());
    sources_in("tests/scripts", "wscript", &mut scripts);
    sources_in("examples", "wscript", &mut scripts);
    let by_name = |p: &PathBuf| {
        let name = p.file_stem().unwrap().to_string_lossy().into_owned();
        (name, std::fs::read_to_string(p).unwrap())
    };
    let resolver = Scripts(scripts.iter().map(by_name).collect());
    sources_in("wscript-compiler/tests/fixtures", "wscript", &mut scripts);
    sources_in("wscript-std/wscripti", "wscripti", &mut interfaces);
    sources_in("wscript-cli/tests/fixtures", "wscripti", &mut interfaces);
    // The order of a directory differs between file systems.
    scripts.sort();
    interfaces.sort();
    let corpus = Corpus {
        scripts: read(&scripts),
        interfaces: read(&interfaces),
    };

    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let last = tmp.join(format!("fuzz-{seed}-last.wscript"));
    let current = Arc::new(Mutex::new(String::new()));
    let (alive, beats) = channel();
    let run = Run {
        session: Session::builder()
            .modules(wscript_std::all_modules(Vec::new()))
            .resolver(resolver)
            .build(),
        current: Arc::clone(&current),
        trace: std::env::var_os("WSCRIPT_FUZZ_TRACE").map(|_| last.clone()),
        alive,
    };

    // Each panic is caught and reported once, at the end.
    std::panic::set_hook(Box::new(|info| {
        let place = info.location().map(|l| l.to_string()).unwrap_or_default();
        *PANIC_PLACE.lock().unwrap() = place;
    }));
    let worker = std::thread::spawn(move || run.cases(&corpus, seed, cases, time));
    let ended = loop {
        match beats.recv_timeout(STUCK) {
            Ok(()) => {}
            Err(RecvTimeoutError::Timeout) => break false,
            Err(RecvTimeoutError::Disconnected) => break true,
        }
    };
    let _ = std::panic::take_hook();
    if !ended {
        std::fs::write(&last, &*current.lock().unwrap()).expect("target/tmp is writable");
        panic!(
            "seed {seed}: the compiler did not end in {STUCK:?} on {}",
            last.display()
        );
    }
    let report = worker.join().expect("the fuzz loop itself does not panic");

    println!(
        "seed {seed}: {} cases, {} compiled, slowest {:?}",
        report.cases, report.compiled, report.slowest.0
    );
    // To look at when a case takes much longer than the others.
    let slowest = tmp.join(format!("fuzz-{seed}-slowest.wscript"));
    std::fs::write(slowest, report.slowest.1.text()).expect("target/tmp is writable");
    let mut text = String::new();
    for (n, (kind, (case, input, detail))) in report.failures.iter().enumerate() {
        let path = tmp.join(format!("fuzz-{seed}-failure-{n}.wscript"));
        std::fs::write(&path, input.text()).expect("target/tmp is writable");
        text += &format!(
            "\n--- {kind}\ncase {case}, {}\n{detail}\n{}\n",
            path.display(),
            input.text()
        );
    }
    assert!(
        text.is_empty(),
        "seed {seed}: {} kind(s) of failure\n{text}",
        report.failures.len()
    );
    // Without scripts that compile, the emitter was not tested.
    assert!(
        report.compiled * 50 >= report.cases,
        "only {} of {} cases compiled",
        report.compiled,
        report.cases
    );
}
