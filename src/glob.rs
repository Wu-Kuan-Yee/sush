//! Shell pattern matching and pathname expansion.
//!
//! Patterns use a small, explicit encoding: `*`, `?`, and `[...]` are active
//! wildcards unless prefixed by a backslash. A literal backslash is written as
//! `\\`. This lets the expansion stage preserve the difference between quoted
//! and unquoted wildcard characters without needing a separate character-type
//! vector here.

use std::fs;
use std::path::{Path, PathBuf};

/// Tokenized pattern element.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PatToken {
    Literal(char),
    AnyChar,
    Star,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

/// Append a character to a pattern, escaping it when it would otherwise be a
/// wildcard. The path separator is never escaped because it divides pathname
/// components.
pub fn push_escaped(out: &mut String, ch: char) {
    if matches!(ch, '*' | '?' | '[' | ']' | '\\') {
        out.push('\\');
    }
    out.push(ch);
}

/// Return true when an encoded pattern contains at least one active wildcard.
pub fn has_wildcard(pattern: &str) -> bool {
    tokenize(pattern)
        .iter()
        .any(|token| !matches!(token, PatToken::Literal(_)))
}

/// Match a complete text string against an encoded pattern.
///
/// Matching uses dynamic programming, so patterns with many `*` characters do
/// not cause exponential backtracking.
pub fn wildcard_match(pattern: &str, text: &str, case_insensitive: bool) -> bool {
    let tokens = tokenize(pattern);
    let chars: Vec<char> = text.chars().collect();
    let rows = tokens.len();
    let columns = chars.len();
    let mut table = vec![vec![false; columns + 1]; rows + 1];
    table[rows][columns] = true;
    for i in (0..rows).rev() {
        for j in (0..=columns).rev() {
            table[i][j] = match &tokens[i] {
                PatToken::Star => table[i + 1][j] || (j < columns && table[i][j + 1]),
                PatToken::AnyChar => j < columns && table[i + 1][j + 1],
                PatToken::Literal(expected) => {
                    j < columns
                        && char_eq(*expected, chars[j], case_insensitive)
                        && table[i + 1][j + 1]
                }
                PatToken::Class { negated, ranges } => {
                    if j >= columns {
                        false
                    } else {
                        let matched = class_matches(ranges, chars[j], case_insensitive);
                        (matched != *negated) && table[i + 1][j + 1]
                    }
                }
            };
        }
    }
    table[0][0]
}

fn class_matches(ranges: &[(char, char)], ch: char, case_insensitive: bool) -> bool {
    ranges.iter().any(|&(low, high)| {
        if case_insensitive {
            let folded = ch.to_ascii_lowercase();
            let low = low.to_ascii_lowercase();
            let high = high.to_ascii_lowercase();
            low <= folded && folded <= high
        } else {
            low <= ch && ch <= high
        }
    })
}

fn char_eq(left: char, right: char, case_insensitive: bool) -> bool {
    left == right || (case_insensitive && left.to_lowercase().eq(right.to_lowercase()))
}

fn tokenize(pattern: &str) -> Vec<PatToken> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        index += 1;
        match ch {
            '\\' => {
                if index < chars.len() {
                    tokens.push(PatToken::Literal(chars[index]));
                    index += 1;
                } else {
                    tokens.push(PatToken::Literal('\\'));
                }
            }
            '*' => tokens.push(PatToken::Star),
            '?' => tokens.push(PatToken::AnyChar),
            '[' => match parse_class(&chars, &mut index) {
                Some(token) => tokens.push(token),
                None => tokens.push(PatToken::Literal('[')),
            },
            other => tokens.push(PatToken::Literal(other)),
        }
    }
    tokens
}

fn parse_class(chars: &[char], index: &mut usize) -> Option<PatToken> {
    let mut position = *index;
    let mut negated = false;
    if position < chars.len() && (chars[position] == '!' || chars[position] == '^') {
        negated = true;
        position += 1;
    }
    let mut items: Vec<char> = Vec::new();
    let mut first = true;
    loop {
        let ch = *chars.get(position)?;
        if ch == ']' && !first {
            position += 1;
            *index = position;
            break;
        }
        first = false;
        position += 1;
        if ch == '\\' {
            if let Some(&escaped) = chars.get(position) {
                items.push(escaped);
                position += 1;
            } else {
                items.push('\\');
            }
        } else {
            items.push(ch);
        }
    }
    let mut ranges = Vec::new();
    let mut cursor = 0;
    while cursor < items.len() {
        if cursor + 2 < items.len() && items[cursor + 1] == '-' {
            ranges.push((items[cursor], items[cursor + 2]));
            cursor += 3;
        } else if cursor + 1 < items.len() && items[cursor + 1] == '-' {
            // A trailing dash is a literal member of the class.
            ranges.push((items[cursor], items[cursor]));
            ranges.push(('-', '-'));
            cursor += 2;
        } else {
            ranges.push((items[cursor], items[cursor]));
            cursor += 1;
        }
    }
    Some(PatToken::Class { negated, ranges })
}

/// Expand a pattern against the filesystem.
///
/// The pattern must use `/` as its component separator and the escaping rules
/// described by [`push_escaped`]. Relative patterns are resolved against the
/// current directory. The returned paths use the platform's native separator.
/// An empty result means either that the pattern has no active wildcard or
/// that no filesystem entry matched; callers should keep the original word in
/// the latter case.
pub fn glob_paths(pattern: &str, case_insensitive: bool) -> Vec<String> {
    if !has_wildcard(pattern) {
        return Vec::new();
    }
    let trailing_slash = pattern.ends_with('/');
    let (root, rest) = split_root(pattern);
    let components: Vec<&str> = rest
        .split('/')
        .filter(|component| !component.is_empty())
        .collect();
    let mut current = vec![root];
    for (index, component) in components.iter().enumerate() {
        let last = index + 1 == components.len();
        let active = has_wildcard(component);
        let mut next = Vec::new();
        for base in &current {
            if active {
                let directory = if base.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    base.as_path()
                };
                let entries = match fs::read_dir(directory) {
                    Ok(entries) => entries,
                    Err(_) => continue,
                };
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if hidden_by_pattern(component, &name) {
                        continue;
                    }
                    if !wildcard_match(component, &name, case_insensitive) {
                        continue;
                    }
                    let candidate = join_candidate(base, &name);
                    if trailing_slash && last && !candidate.is_dir() {
                        continue;
                    }
                    next.push(candidate);
                }
            } else {
                let literal = unescape(component);
                next.push(join_candidate(base, &literal));
            }
        }
        current = next;
        if current.is_empty() {
            break;
        }
    }
    let mut results: Vec<String> = current
        .into_iter()
        .filter(|path| {
            let exists = fs::symlink_metadata(path).is_ok();
            if !exists {
                return false;
            }
            if trailing_slash {
                path.is_dir()
            } else {
                true
            }
        })
        .map(|path| {
            let mut rendered = path.to_string_lossy().into_owned();
            if trailing_slash {
                rendered.push('/');
            }
            rendered
        })
        .collect();
    results.sort();
    results
}

fn join_candidate(base: &Path, name: &str) -> PathBuf {
    if base.as_os_str().is_empty() {
        PathBuf::from(name)
    } else {
        base.join(name)
    }
}

fn hidden_by_pattern(component: &str, name: &str) -> bool {
    name.starts_with('.') && first_unescaped(component) != Some('.')
}

fn first_unescaped(component: &str) -> Option<char> {
    let mut chars = component.chars();
    match chars.next()? {
        '\\' => chars.next(),
        ch => Some(ch),
    }
}

fn unescape(component: &str) -> String {
    let mut output = String::new();
    let mut chars = component.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                output.push(next);
            } else {
                output.push('\\');
            }
        } else {
            output.push(ch);
        }
    }
    output
}

fn split_root(pattern: &str) -> (PathBuf, &str) {
    if cfg!(windows) {
        let bytes = pattern.as_bytes();
        if bytes.len() >= 2 && bytes[0] == b'/' && bytes[1] == b'/' {
            // Preserve UNC roots when the server and share names are literal.
            let rest = &pattern[2..];
            let mut parts = rest.splitn(3, '/');
            let server = parts.next().unwrap_or_default();
            let share = parts.next().unwrap_or_default();
            let remainder = parts.next();
            if !server.is_empty()
                && !share.is_empty()
                && !has_wildcard(server)
                && !has_wildcard(share)
            {
                if let Some(remainder) = remainder {
                    let root = PathBuf::from(format!("//{server}/{share}/"));
                    return (root, remainder);
                }
            }
        }
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let root = PathBuf::from(format!("{}/", &pattern[..2]));
            let rest = if bytes.get(2) == Some(&b'/') {
                &pattern[3..]
            } else {
                &pattern[2..]
            };
            return (root, rest);
        }
    }
    if pattern.starts_with('/') {
        let rest = pattern.trim_start_matches('/');
        (PathBuf::from("/"), rest)
    } else {
        (PathBuf::new(), pattern)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "sush-glob-test-{}-{id}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_nanos())
                    .unwrap_or(0)
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn touch(&self, name: &str) {
            let target = self.path.join(name);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(target, b"x").unwrap();
        }

        fn mkdir(&self, name: &str) {
            fs::create_dir_all(self.path.join(name)).unwrap();
        }

        fn pattern(&self, suffix: &str) -> String {
            let base = self.path.to_string_lossy().replace('\\', "/");
            format!("{base}/{suffix}")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn matches_stars_and_question_marks() {
        assert!(wildcard_match("*.rs", "main.rs", false));
        assert!(!wildcard_match("*.rs", "main.txt", false));
        assert!(wildcard_match("a?c", "abc", false));
        assert!(!wildcard_match("a?c", "ac", false));
        assert!(wildcard_match("*", "", false));
        assert!(wildcard_match("a*b*c", "axxbyyc", false));
        assert!(!wildcard_match("a*b*c", "axxbyy", false));
    }

    #[test]
    fn supports_character_classes_and_escapes() {
        assert!(wildcard_match("[a-c]x", "bx", false));
        assert!(!wildcard_match("[a-c]x", "dx", false));
        assert!(wildcard_match("[!0-9]", "x", false));
        assert!(!wildcard_match("[!0-9]", "5", false));
        assert!(wildcard_match("\\*", "*", false));
        assert!(!wildcard_match("\\*", "abc", false));
        assert!(wildcard_match("a[", "a[", false));
        assert!(wildcard_match("a[]]b", "a]b", false));
    }

    #[test]
    fn supports_case_insensitive_matching() {
        assert!(wildcard_match("*.TXT", "notes.txt", true));
        assert!(!wildcard_match("*.TXT", "notes.txt", false));
        assert!(wildcard_match("[A-Z]", "q", true));
    }

    #[test]
    fn expands_files_and_directories() {
        let temp = TempDir::new();
        temp.touch("alpha.txt");
        temp.touch("beta.txt");
        temp.touch("gamma.rs");
        temp.touch(".hidden.txt");
        temp.touch("sub/delta.txt");
        temp.mkdir("dir.txt");

        let matches = glob_paths(&temp.pattern("*.txt"), false);
        let mut expected = vec![
            temp.path.join("alpha.txt").to_string_lossy().into_owned(),
            temp.path.join("beta.txt").to_string_lossy().into_owned(),
            temp.path.join("dir.txt").to_string_lossy().into_owned(),
        ];
        expected.sort();
        assert_eq!(matches, expected);

        let matches = glob_paths(&temp.pattern(".*.txt"), false);
        assert_eq!(
            matches,
            vec![temp.path.join(".hidden.txt").to_string_lossy().into_owned()]
        );
    }

    #[test]
    fn expands_nested_patterns() {
        let temp = TempDir::new();
        temp.touch("sub/delta.txt");
        temp.touch("sub/epsilon.rs");
        let matches = glob_paths(&temp.pattern("sub/*.txt"), false);
        assert_eq!(
            matches,
            vec![temp
                .path
                .join("sub")
                .join("delta.txt")
                .to_string_lossy()
                .into_owned()]
        );
    }

    #[test]
    fn literal_wildcards_can_be_escaped() {
        let temp = TempDir::new();
        temp.touch("file[1].txt");
        temp.touch("file1.txt");
        let matches = glob_paths(&temp.pattern("file\\[1\\].*"), false);
        assert_eq!(
            matches,
            vec![temp.path.join("file[1].txt").to_string_lossy().into_owned()]
        );
    }

    #[test]
    fn trailing_slash_keeps_only_directories() {
        let temp = TempDir::new();
        temp.mkdir("one");
        temp.touch("two");
        let matches = glob_paths(&temp.pattern("*/"), false);
        let mut expected = vec![format!("{}/", temp.path.join("one").to_string_lossy())];
        expected.sort();
        assert_eq!(matches, expected);
    }

    #[test]
    fn returns_nothing_for_no_matches_or_no_wildcards() {
        let temp = TempDir::new();
        temp.touch("alpha.txt");
        assert!(glob_paths(&temp.pattern("*.none"), false).is_empty());
        assert!(glob_paths(&temp.pattern("alpha.txt"), false).is_empty());
    }

    #[test]
    fn case_sensitivity_is_controllable() {
        let temp = TempDir::new();
        temp.touch("Notes.TXT");
        assert!(glob_paths(&temp.pattern("*.txt"), false).is_empty());
        assert_eq!(glob_paths(&temp.pattern("*.txt"), true).len(), 1);
    }

    #[test]
    fn detects_active_wildcards() {
        assert!(has_wildcard("*.rs"));
        assert!(has_wildcard("a?b"));
        assert!(has_wildcard("[a-z]"));
        assert!(!has_wildcard("literal"));
        assert!(!has_wildcard("\\*"));
        assert!(!has_wildcard("file\\[1\\].txt"));
    }
}
