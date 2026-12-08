use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathError {
    Escapes,
    Reserved(String),
    InvalidChar(char),
    Empty,
}

fn is_reserved(component: &str) -> bool {
    // Windows treats the part before the first '.' as the device name,
    // ignoring trailing spaces ("COM1 .txt" is still COM1).
    let stem = component.split('.').next().unwrap_or("").trim_end_matches(' ');
    let up = stem.to_ascii_uppercase();
    match up.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        _ => {
            let mut it = up.chars();
            match (it.next(), it.next(), it.next(), it.next(), it.next()) {
                (Some('C'), Some('O'), Some('M'), Some(d), None)
                | (Some('L'), Some('P'), Some('T'), Some(d), None) => {
                    matches!(d, '1'..='9' | '\u{00B9}' | '\u{00B2}' | '\u{00B3}')
                }
                _ => false,
            }
        }
    }
}

/// Maps a zip entry name to a path under `root`, rejecting anything that could
/// escape `root` or is not a valid Windows file name. `\` is treated as `/`.
/// Any `..` component is rejected (stricter than normalizing it).
pub fn dest_path(root: &Path, entry_name: &str) -> Result<PathBuf, PathError> {
    if entry_name.is_empty() {
        return Err(PathError::Empty);
    }
    let normalized = entry_name.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(PathError::Escapes);
    }
    let mut out = root.to_path_buf();
    let mut any = false;
    for (i, comp) in normalized.split('/').enumerate() {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp == ".." {
            return Err(PathError::Escapes);
        }
        let b = comp.as_bytes();
        if i == 0 && b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return Err(PathError::Escapes);
        }
        if let Some(c) = comp
            .chars()
            .find(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || (*c as u32) < 0x20)
        {
            return Err(PathError::InvalidChar(c));
        }
        if let Some(c) = comp.chars().last().filter(|c| *c == '.' || *c == ' ') {
            return Err(PathError::InvalidChar(c));
        }
        if is_reserved(comp) {
            return Err(PathError::Reserved(comp.to_string()));
        }
        out.push(comp);
        any = true;
    }
    if !any {
        return Err(PathError::Empty);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r() -> PathBuf {
        PathBuf::from("root")
    }

    #[test]
    fn normal_paths() {
        assert_eq!(dest_path(&r(), "a/b.txt"), Ok(r().join("a").join("b.txt")));
        assert_eq!(dest_path(&r(), "a\\b.txt"), Ok(r().join("a").join("b.txt")));
        assert_eq!(dest_path(&r(), "dir/"), Ok(r().join("dir")));
        assert_eq!(dest_path(&r(), "a//./b"), Ok(r().join("a").join("b")));
    }

    #[test]
    fn escapes() {
        for n in ["../x", "/x", "\\x", "C:/x", "c:\\x", "a/../../x", "a/..", ".."] {
            assert_eq!(dest_path(&r(), n), Err(PathError::Escapes), "{n}");
        }
    }

    #[test]
    fn reserved() {
        for n in ["CON", "a/nul.txt", "COM1", "lpt9.x.y", "Aux", "prn", "COM1 .txt", "dir/CON/f"] {
            assert!(matches!(dest_path(&r(), n), Err(PathError::Reserved(_))), "{n}");
        }
        assert!(dest_path(&r(), "COM0").is_ok());
        assert!(dest_path(&r(), "console.txt").is_ok());
    }

    #[test]
    fn invalid_chars() {
        assert_eq!(dest_path(&r(), "a:b"), Err(PathError::InvalidChar(':')));
        assert_eq!(dest_path(&r(), "a<b"), Err(PathError::InvalidChar('<')));
        assert_eq!(dest_path(&r(), "a|b"), Err(PathError::InvalidChar('|')));
        assert_eq!(dest_path(&r(), "a\"b"), Err(PathError::InvalidChar('"')));
        assert_eq!(dest_path(&r(), "a?b"), Err(PathError::InvalidChar('?')));
        assert_eq!(dest_path(&r(), "a*b"), Err(PathError::InvalidChar('*')));
        assert_eq!(dest_path(&r(), "a>b"), Err(PathError::InvalidChar('>')));
        assert_eq!(dest_path(&r(), "a\u{1}b"), Err(PathError::InvalidChar('\u{1}')));
        assert_eq!(dest_path(&r(), "a\0b"), Err(PathError::InvalidChar('\0')));
    }

    #[test]
    fn trailing_dot_or_space() {
        assert!(dest_path(&r(), "a./b").is_err());
        assert!(dest_path(&r(), "a /b").is_err());
        assert!(dest_path(&r(), "b/x.").is_err());
    }

    #[test]
    fn empty() {
        assert_eq!(dest_path(&r(), ""), Err(PathError::Empty));
        assert_eq!(dest_path(&r(), "./"), Err(PathError::Empty));
    }
}
