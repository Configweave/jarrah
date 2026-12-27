//! The names of jarrah files, and the names they had while the language was
//! called wscript. The old names still work, with a warning (`W0003`).

use std::path::Path;

/// The ending of a script file.
pub const SCRIPT_EXT: &str = "jrh";
/// The old ending of a script file.
pub const OLD_SCRIPT_EXT: &str = "wscript";
/// The ending of an interface file.
pub const INTERFACE_EXT: &str = "jrhi";
/// The old ending of an interface file.
pub const OLD_INTERFACE_EXT: &str = "wscripti";
/// The name of the project manifest.
pub const MANIFEST: &str = "jarrah.toml";
/// The old name of the project manifest.
pub const OLD_MANIFEST: &str = "wscript.toml";

/// `path` with the new name of the file, or `None` when it has no old name.
pub fn new_name(path: &str) -> Option<String> {
    let path = Path::new(path);
    let renamed = if path.file_name()? == OLD_MANIFEST {
        path.with_file_name(MANIFEST)
    } else {
        let ext = path.extension()?;
        if ext == OLD_SCRIPT_EXT {
            path.with_extension(SCRIPT_EXT)
        } else if ext == OLD_INTERFACE_EXT {
            path.with_extension(INTERFACE_EXT)
        } else {
            return None;
        }
    };
    Some(renamed.to_string_lossy().into_owned())
}

/// The text of the warning for the use of `path`, or `None` when it has no
/// old name.
pub fn old_name_warning(path: &str) -> Option<String> {
    let new = new_name(path)?;
    Some(format!(
        "`{path}` has a file name of wscript, the old name of jarrah; rename it to `{new}`"
    ))
}

/// The text of the warning when `used` was taken and `old`, the same file
/// under its old name, is beside it.
pub fn both_names_warning(used: &str, old: &str) -> String {
    format!("`{used}` is used, and `{old}` beside it is ignored; delete the file with the old name")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_old_name_has_a_new_one() {
        for (old, new) in [
            ("a/main.wscript", "a/main.jrh"),
            ("std.wscripti", "std.jrhi"),
            ("a.wscript/wscript.toml", "a.wscript/jarrah.toml"),
        ] {
            assert_eq!(new_name(old).as_deref(), Some(new));
            assert_eq!(new_name(new), None);
        }
        for other in ["main.ws", "script", "<repl>", "a.wscript/main", "x.toml"] {
            assert_eq!(new_name(other), None, "{other}");
        }
    }
}
