//! Which files of a repo to keep: exact paths or shell-style patterns.

/// Is a repo file part of the selection? `None` means the whole repo.
pub fn selected(path: &str, include: Option<&[String]>) -> bool {
    // The exact comparison comes first: a real file name may contain "[" or "*".
    include.is_none_or(|patterns| patterns.iter().any(|p| p == path || glob(p, path)))
}

/// The model card and license. They're always saved: without them you can't tell later what a model
/// is and what you may do with it.
pub fn always_saved(path: &str) -> bool {
    let name = path.to_ascii_lowercase();
    let (stem, extension) = name.split_once('.').unwrap_or((&name, ""));
    !path.contains('/')
        && ["readme", "license", "licence", "copying", "notice", "use_policy"].iter().any(|word| stem.starts_with(word))
        && matches!(extension, "" | "md" | "txt" | "rst" | "html" | "pdf")
}

/// Downloading more files into a model keeps the old ones tracked, so updates refresh them all.
pub fn merge(old: Option<&[String]>, new: Option<&[String]>) -> Option<Vec<String>> {
    let mut merged = [old?, new?].concat();
    merged.sort();
    merged.dedup();
    Some(merged)
}

/// Python's `fnmatch`, which existing `.hoard.json` files were written for: `*` (also matches "/"),
/// `?`, `[abc]`, `[a-z]` and `[!abc]`. A trailing "/" selects the whole folder.
pub fn glob(pattern: &str, text: &str) -> bool {
    let mut pattern: Vec<char> = pattern.chars().collect();
    if pattern.last() == Some(&'/') {
        pattern.push('*');
    }
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None; // after the last "*", and the text it was tried at

    while t < text.len() {
        if pattern.get(p) == Some(&'*') {
            p += 1;
            star = Some((p, t));
        } else if let Some(next) = match_one(&pattern, p, text[t]) {
            p = next;
            t += 1;
        } else if let Some((after_star, tried)) = star {
            // Let the last "*" swallow one more character and try again.
            p = after_star;
            t = tried + 1;
            star = Some((after_star, t));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// Match one non-"*" pattern element. Returns the position after it.
fn match_one(pattern: &[char], p: usize, c: char) -> Option<usize> {
    match *pattern.get(p)? {
        '?' => Some(p + 1),
        '[' => {
            let negated = pattern.get(p + 1) == Some(&'!');
            let start = p + 1 + usize::from(negated);
            // A "]" right at the start is a literal member of the set.
            let Some(end) = (start + 1..pattern.len()).find(|&i| pattern[i] == ']') else {
                return (c == '[').then_some(p + 1); // never closed: a plain "["
            };
            (in_set(&pattern[start..end], c) != negated).then_some(end + 1)
        }
        literal => (literal == c).then_some(p + 1),
    }
}

fn in_set(set: &[char], c: char) -> bool {
    let mut i = 0;
    while i < set.len() {
        if set.get(i + 1) == Some(&'-') && i + 2 < set.len() {
            if (set[i]..=set[i + 2]).contains(&c) {
                return true;
            }
            i += 3;
        } else {
            if set[i] == c {
                return true;
            }
            i += 1;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn cards_and_licenses_are_always_saved() {
        for path in ["README.md", "LICENSE", "license.txt", "LICENSE-MODEL.md", "Notice", "USE_POLICY.md"] {
            assert!(always_saved(path), "{path}");
        }
        for path in ["config.json", "docs/README.md", "license_plates.safetensors", "readme.png"] {
            assert!(!always_saved(path), "{path}");
        }
    }

    #[test]
    fn globs_match_like_fnmatch() {
        for (pattern, text, expected) in [
            ("*.gguf", "model.gguf", true),
            ("*.gguf", "sub/dir/model.gguf", true),
            ("*.gguf", "model.gguf.txt", false),
            ("*Q4_K_M*", "Llama-Q4_K_M-00001-of-2.gguf", true),
            ("a*b*c", "aXbXbXc", true),
            ("a*b*c", "aXbXbX", false),
            ("model-?.bin", "model-1.bin", true),
            ("model-?.bin", "model-12.bin", false),
            ("m[0-3].bin", "m2.bin", true),
            ("m[!0-3].bin", "m2.bin", false),
            ("m[]x].bin", "m].bin", true),
            ("m[1.bin", "m[1.bin", true),
            ("onnx/", "onnx/model.onnx", true),
            ("*", "", true),
            ("", "a", false),
            ("Model.bin", "model.bin", false),
        ] {
            assert_eq!(glob(pattern, text), expected, "{pattern} vs {text}");
        }
    }

    #[test]
    fn exact_names_with_brackets_are_selected() {
        assert!(selected("weights[v1].bin", Some(&list(&["weights[v1].bin"]))));
        assert!(selected("anything", None));
        assert!(!selected("anything", Some(&[])));
    }

    #[test]
    fn merging_keeps_both_and_whole_repo_wins() {
        let (a, b) = (list(&["b", "a"]), list(&["b", "c"]));
        assert_eq!(merge(Some(&a), Some(&b)), Some(list(&["a", "b", "c"])));
        assert_eq!(merge(None, Some(&b)), None);
        assert_eq!(merge(Some(&a), None), None);
    }
}
