//! Raycast script commands found under the configured roots: their titles, descriptions and
//! arguments, so the router can run them by name.

use crate::config::expand;
use crate::folders::ResolveError;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Files larger than this are programs, not scripts.
const MAX_SCRIPT: u64 = 512 * 1024;
/// How deep below a root scripts are looked for.
const MAX_DEPTH: usize = 3;

/// One Raycast script command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Script {
    pub title: String,
    pub path: PathBuf,
    pub description: String,
    /// Placeholders of the script's declared arguments, in order (at most three).
    pub arguments: Vec<String>,
}

/// The Raycast script commands the router may run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Index {
    pub scripts: Vec<Script>,
}

impl Index {
    /// Scans `roots` (up to three levels deep) for executable files whose header declares a
    /// Raycast script command. Hidden folders, worktrees and build folders are skipped.
    pub fn scan(roots: &[PathBuf]) -> Index {
        let mut scripts = Vec::new();
        for root in roots {
            let Ok(meta) = std::fs::symlink_metadata(root) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            collect(root, MAX_DEPTH, &mut scripts);
        }
        scripts.sort_by(|a, b| {
            a.title
                .to_lowercase()
                .cmp(&b.title.to_lowercase())
                .then_with(|| a.path.cmp(&b.path))
        });
        scripts.dedup_by(|a, b| a.path == b.path);
        Index { scripts }
    }

    /// The one script `query` names by title, file name or path, ignoring ASCII case. A hyphen
    /// in a name also matches a space. Two scripts with the same name are ambiguous.
    pub fn resolve(&self, query: &str) -> Result<&Script, ResolveError> {
        let query = query.trim();
        if query.is_empty() {
            return Err(ResolveError::NotFound);
        }
        let lower = query.to_lowercase();
        let spaced = lower.split_whitespace().collect::<Vec<_>>().join(" ");
        let query_path = query.starts_with('/') || query.starts_with('~');
        let expanded = query_path.then(|| canonical(expand(query)));
        let mut title_hits: Vec<usize> = Vec::new();
        let mut file_hits: Vec<usize> = Vec::new();
        for (i, script) in self.scripts.iter().enumerate() {
            let title = script.title.to_lowercase();
            let stem = script
                .path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default()
                .to_lowercase();
            let file = script
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_lowercase();
            if title == lower || title.replace('-', " ") == spaced {
                title_hits.push(i);
            }
            if stem == lower
                || stem.replace('-', " ") == spaced
                || file == lower
                || expanded.as_ref().is_some_and(|path| *path == script.path)
            {
                file_hits.push(i);
            }
        }
        // A title is the spoken name; it wins over another script's file name.
        let hits = if title_hits.is_empty() {
            file_hits
        } else {
            title_hits
        };
        match hits.as_slice() {
            [only] => Ok(&self.scripts[*only]),
            [] => Err(ResolveError::NotFound),
            _ => Err(ResolveError::Ambiguous),
        }
    }

    /// The index as the lines given to the router model.
    pub fn prompt(&self) -> String {
        if self.scripts.is_empty() {
            return "(no Raycast script commands were found)".into();
        }
        self.scripts
            .iter()
            .map(|script| {
                let mut line = format!("- {} | {}", script.title, script.path.display());
                if !script.description.is_empty() {
                    line.push_str(" | ");
                    line.push_str(&script.description);
                }
                if !script.arguments.is_empty() {
                    line.push_str(" | arguments: ");
                    line.push_str(&script.arguments.join(", "));
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn collect(dir: &Path, depth: usize, out: &mut Vec<Script>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with('.') || name.ends_with("-wt") {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let skipped = matches!(
                name.as_str(),
                "node_modules" | "target" | "vendor" | "dist" | "build"
            );
            if depth > 0 && !skipped {
                collect(&path, depth - 1, out);
            }
            continue;
        }
        if is_script(&path)
            && let Some(script) = read_script(&path)
        {
            out.push(script);
        }
    }
}

fn is_script(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| {
            meta.is_file() && meta.len() <= MAX_SCRIPT && meta.permissions().mode() & 0o111 != 0
        })
        .unwrap_or(false)
}

fn read_script(path: &Path) -> Option<Script> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_SCRIPT).read_to_end(&mut bytes).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    metadata(&header(&text), path)
}

/// The leading comment block of a script, where its Raycast metadata lives.
fn header(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
            || trimmed.starts_with("--")
        {
            out.push_str(line);
            out.push('\n');
        } else {
            break;
        }
    }
    out
}

/// Reads the `@raycast.*` comment lines at the top of a script. A script without a schema
/// version and a title is not a Raycast command. Nothing else in the script is kept.
fn metadata(text: &str, path: &Path) -> Option<Script> {
    let mut version = false;
    let mut title = String::new();
    let mut description = String::new();
    let mut params: Vec<(usize, String)> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches(['#', '/', '*', '-', ' ']);
        let Some(rest) = line.strip_prefix("@raycast.") else {
            continue;
        };
        let (key, value) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let value = value.trim();
        match key {
            "schemaVersion" => version = true,
            "title" => title = value.to_owned(),
            "description" => description = value.to_owned(),
            _ if key.starts_with("argument") => {
                if let Ok(number) = key["argument".len()..].parse::<usize>()
                    && (1..=3).contains(&number)
                {
                    params.push((number, argument_label(value)));
                }
            }
            _ => {}
        }
    }
    if !version || title.is_empty() {
        return None;
    }
    params.sort_by_key(|(number, _)| *number);
    Some(Script {
        title,
        path: canonical(path.to_path_buf()),
        description,
        arguments: params.into_iter().map(|(_, label)| label).collect(),
    })
}

/// A short label for one declared argument: its placeholder, else its type.
fn argument_label(meta: &str) -> String {
    match serde_json::from_str::<Value>(meta) {
        Ok(value) => value
            .get("placeholder")
            .and_then(Value::as_str)
            .or_else(|| value.get("type").and_then(Value::as_str))
            .map(|label| label.trim().to_owned())
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| "text".into()),
        Err(_) => "text".into(),
    }
}

fn canonical(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Temp {
            let path = std::env::temp_dir().join(format!(
                "earshot-raycast-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Temp(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, text: &str, executable: bool) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        let mode = if executable { 0o755 } else { 0o644 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    const WORD_COUNT: &str = "#!/bin/bash\n# Required parameters:\n# @raycast.schemaVersion 1\n# @raycast.title Word Count\n# @raycast.mode compact\n\n# @raycast.description Count the characters selected.\n";
    const SORT_INBOX: &str = "#!/bin/bash\n# @raycast.schemaVersion 1\n# @raycast.title Sort Inbox\n# @raycast.description Sort loose files.\n# @raycast.argument1 { \"type\": \"dropdown\", \"placeholder\": \"mode\", \"optional\": true }\n# @raycast.argument2 { \"type\": \"text\", \"placeholder\": \"note\" }\n";

    fn fixture() -> Temp {
        let temp = Temp::new();
        let root = &temp.0;
        write(
            &root.join("scripts/raycast/word-count.sh"),
            WORD_COUNT,
            true,
        );
        write(
            &root.join("scripts/raycast/sort-inbox.sh"),
            SORT_INBOX,
            true,
        );
        // Not executable, not Raycast, hidden, a worktree, or binary: all skipped.
        write(
            &root.join("scripts/raycast/not-executable.sh"),
            "# @raycast.schemaVersion 1\n# @raycast.title Skipped\n",
            false,
        );
        write(&root.join("scripts/plain.sh"), "#!/bin/sh\necho hi\n", true);
        write(
            &root.join("scripts/.hidden/secret.sh"),
            "# @raycast.schemaVersion 1\n# @raycast.title Secret\n",
            true,
        );
        write(
            &root.join("work-wt/raycast/old.sh"),
            "# @raycast.schemaVersion 1\n# @raycast.title Old\n",
            true,
        );
        write(
            &root.join("scripts/binary"),
            "\0\0\0@raycast.title Nope",
            true,
        );
        temp
    }

    #[test]
    fn scans_raycast_scripts_and_their_arguments() {
        let temp = fixture();
        let index = Index::scan(std::slice::from_ref(&temp.0));
        let titles: Vec<_> = index.scripts.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Sort Inbox", "Word Count"], "{:?}", index.scripts);
        let sort = index.resolve("Sort Inbox").unwrap();
        assert_eq!(sort.description, "Sort loose files.");
        assert_eq!(sort.arguments, ["mode", "note"]);
        let count = index.resolve("word count").unwrap();
        assert!(count.arguments.is_empty());
        assert_eq!(count.description, "Count the characters selected.");
    }

    #[test]
    fn resolves_titles_file_names_and_paths() {
        let temp = fixture();
        let index = Index::scan(std::slice::from_ref(&temp.0));
        assert_eq!(index.resolve("WORD COUNT").unwrap().title, "Word Count");
        assert_eq!(index.resolve("word-count").unwrap().title, "Word Count");
        assert_eq!(index.resolve("word-count.sh").unwrap().title, "Word Count");
        assert_eq!(
            index.resolve("sort_inbox").unwrap_err(),
            ResolveError::NotFound
        );
        assert_eq!(index.resolve("sort-inbox").unwrap().title, "Sort Inbox");
        let path = temp
            .0
            .canonicalize()
            .unwrap()
            .join("scripts/raycast/word-count.sh");
        assert_eq!(
            index.resolve(&path.display().to_string()).unwrap().title,
            "Word Count"
        );
        assert_eq!(index.resolve(""), Err(ResolveError::NotFound));
        assert_eq!(index.resolve("nothing"), Err(ResolveError::NotFound));
    }

    #[test]
    fn a_title_wins_over_another_scripts_file_name() {
        let temp = fixture();
        write(
            &temp.0.join("other/raycast/word count.sh"),
            "#!/bin/bash\n# @raycast.schemaVersion 1\n# @raycast.title Email Triage\n",
            true,
        );
        let index = Index::scan(std::slice::from_ref(&temp.0));
        assert_eq!(index.scripts.len(), 3, "{:?}", index.scripts);
        assert_eq!(index.resolve("Word Count").unwrap().title, "Word Count");
        assert_eq!(
            index.resolve("word count.sh").unwrap().title,
            "Email Triage"
        );
    }

    #[test]
    fn symlinks_are_not_indexed() {
        let temp = fixture();
        let outside = Temp::new();
        let target = outside.0.join("outside.sh");
        write(&target, WORD_COUNT, true);
        std::os::unix::fs::symlink(&target, temp.0.join("scripts/raycast/linked.sh")).unwrap();
        let index = Index::scan(std::slice::from_ref(&temp.0));
        assert_eq!(index.scripts.len(), 2, "{:?}", index.scripts);
        assert!(
            !index
                .scripts
                .iter()
                .any(|script| script.path.ends_with("linked.sh"))
        );
        let linked_root = outside.0.join("linked-root");
        std::fs::create_dir_all(&linked_root).unwrap();
        write(&linked_root.join("inside.sh"), WORD_COUNT, true);
        let link = temp.0.join("root-link");
        std::os::unix::fs::symlink(&linked_root, &link).unwrap();
        let from_link = Index::scan(std::slice::from_ref(&link));
        assert!(from_link.scripts.is_empty(), "{:?}", from_link.scripts);
    }

    #[test]
    fn a_long_header_still_finds_its_metadata() {
        let temp = fixture();
        let mut text = String::from("#!/bin/bash\n# @raycast.schemaVersion 1\n");
        for i in 0..200 {
            text.push_str(&format!(
                "# filler line {i} to push the title past four kilobytes\n"
            ));
        }
        text.push_str("# @raycast.title Long Header\n# @raycast.description Found past 4 KiB.\n");
        write(&temp.0.join("scripts/raycast/long-header.sh"), &text, true);
        let index = Index::scan(std::slice::from_ref(&temp.0));
        let script = index.resolve("Long Header").unwrap();
        assert_eq!(script.description, "Found past 4 KiB.");
    }

    #[test]
    fn markers_in_the_body_are_not_read() {
        let temp = fixture();
        write(
            &temp.0.join("scripts/raycast/helper.sh"),
            "#!/bin/sh\necho hi\n# @raycast.schemaVersion 1\n# @raycast.title Fake Title\n",
            true,
        );
        let index = Index::scan(std::slice::from_ref(&temp.0));
        assert_eq!(index.resolve("Fake Title"), Err(ResolveError::NotFound));
        assert_eq!(index.scripts.len(), 2, "{:?}", index.scripts);
    }

    #[test]
    fn two_scripts_with_one_name_are_ambiguous() {
        let temp = fixture();
        write(
            &temp.0.join("other/raycast/word-count.sh"),
            WORD_COUNT,
            true,
        );
        let index = Index::scan(std::slice::from_ref(&temp.0));
        assert_eq!(index.resolve("Word Count"), Err(ResolveError::Ambiguous));
    }

    #[test]
    fn prompt_lists_titles_descriptions_paths_and_arguments() {
        let temp = fixture();
        let index = Index::scan(std::slice::from_ref(&temp.0));
        let prompt = index.prompt();
        assert!(prompt.contains("- Word Count | "));
        assert!(prompt.contains("Count the characters selected."));
        assert!(prompt.contains("| arguments: mode, note"));
        assert!(!prompt.contains("Skipped"));
        assert!(!prompt.contains("Secret"));
        assert_eq!(
            Index::default().prompt(),
            "(no Raycast script commands were found)"
        );
    }
}
