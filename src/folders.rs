//! The folder index for spoken commands: project folders under the configured roots, with a
//! one-line description and optional spoken aliases.

use crate::config::expand;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Most of a project's doc read to find its one-line description.
const MAX_DOC: u64 = 64 * 1024;

/// One folder a Claude session can be started in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub name: String,
    pub path: PathBuf,
    pub description: String,
    pub aliases: Vec<String>,
}

/// Why a spoken folder name did not resolve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolveError {
    NotFound,
    Ambiguous,
}

/// The folders the router may pick from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Index {
    pub folders: Vec<Folder>,
}

impl Index {
    /// Scans `roots` (each up to one level of nesting) for project folders: a git repo or a
    /// folder holding CLAUDE.md, AGENTS.md or README.md. Hidden and `*-wt` folders are skipped.
    /// `aliases` maps a spoken phrase to a folder name or path; it attaches to a scanned folder
    /// or adds a folder that has not been scanned.
    pub fn scan(roots: &[PathBuf], aliases: &BTreeMap<String, String>) -> Index {
        let mut folders = Vec::new();
        for root in roots {
            let Ok(meta) = std::fs::symlink_metadata(root) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let name = root.file_name().and_then(|name| name.to_str());
            let skipped = name.is_some_and(|name| name.starts_with('.') || name.ends_with("-wt"));
            if !skipped && meta.is_dir() && is_project(root) {
                folders.push(Folder {
                    name: name.unwrap_or_default().to_owned(),
                    description: describe(root),
                    path: canonical(root.clone()),
                    aliases: Vec::new(),
                });
            }
            collect(root, 0, &mut folders);
        }
        folders.sort_by(|a, b| a.path.cmp(&b.path));
        folders.dedup_by(|a, b| a.path == b.path);

        for (alias, target) in aliases {
            let (alias, target) = (alias.trim(), target.trim());
            if alias.is_empty() || target.is_empty() {
                continue;
            }
            let path_target = target.contains('/') || target.starts_with('~');
            let found = if path_target {
                let path = canonical(expand(target));
                folders.iter_mut().find(|f| f.path == path)
            } else {
                folders
                    .iter_mut()
                    .find(|f| f.name.eq_ignore_ascii_case(target))
            };
            if let Some(folder) = found {
                add_alias(folder, alias);
            } else if path_target {
                let path = canonical(expand(target));
                if path.is_dir() {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or_default()
                        .to_owned();
                    folders.push(Folder {
                        name,
                        description: describe(&path),
                        path,
                        aliases: vec![alias.to_owned()],
                    });
                }
            }
        }
        folders.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.path.cmp(&b.path))
        });
        Index { folders }
    }

    /// The one folder `query` names by name, alias or path, ignoring ASCII case. A hyphen in a
    /// folder name also matches a space.
    pub fn resolve(&self, query: &str) -> Result<&Folder, ResolveError> {
        let query = query.trim();
        if query.is_empty() {
            return Err(ResolveError::NotFound);
        }
        let lower = query.to_lowercase();
        let spaced = lower.split_whitespace().collect::<Vec<_>>().join(" ");
        let query_path = query.starts_with('/') || query.starts_with('~');
        let expanded = query_path.then(|| canonical(expand(query)));
        let mut hits: Vec<usize> = Vec::new();
        for (i, folder) in self.folders.iter().enumerate() {
            let name = folder.name.to_lowercase();
            let path_hit = expanded.as_ref().is_some_and(|p| *p == folder.path);
            let hit = name == lower
                || name.replace('-', " ") == spaced
                || path_hit
                || folder
                    .aliases
                    .iter()
                    .any(|a| a.trim().to_lowercase() == lower);
            if hit {
                hits.push(i);
            }
        }
        match hits.as_slice() {
            [only] => Ok(&self.folders[*only]),
            [] => Err(ResolveError::NotFound),
            _ => Err(ResolveError::Ambiguous),
        }
    }

    /// The index as the lines given to the router model.
    pub fn prompt(&self) -> String {
        if self.folders.is_empty() {
            return "(no project folders were found)".into();
        }
        self.folders
            .iter()
            .map(|folder| {
                let mut line = format!("- {} | {}", folder.name, folder.path.display());
                if !folder.description.is_empty() {
                    line.push_str(" | ");
                    line.push_str(&folder.description);
                }
                if !folder.aliases.is_empty() {
                    line.push_str(" | also called: ");
                    line.push_str(&folder.aliases.join(", "));
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn add_alias(folder: &mut Folder, alias: &str) {
    if !folder.aliases.iter().any(|a| a.eq_ignore_ascii_case(alias)) {
        folder.aliases.push(alias.to_owned());
    }
}

fn canonical(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

fn collect(dir: &Path, depth: usize, out: &mut Vec<Folder>) {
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
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        if is_project(&path) {
            out.push(Folder {
                name,
                description: describe(&path),
                path: canonical(path),
                aliases: Vec::new(),
            });
        } else if depth < 1 {
            collect(&path, depth + 1, out);
        }
    }
}

fn is_project(path: &Path) -> bool {
    path.join(".git").exists()
        || ["CLAUDE.md", "AGENTS.md", "README.md"]
            .iter()
            .any(|doc| path.join(doc).is_file())
}

/// The first plain paragraph line in one of the folder's docs, cut to a short line.
fn describe(path: &Path) -> String {
    use std::io::Read;
    for doc in ["README.md", "CLAUDE.md", "AGENTS.md"] {
        let Ok(file) = std::fs::File::open(path.join(doc)) else {
            continue;
        };
        let mut text = String::new();
        if file.take(MAX_DOC).read_to_string(&mut text).is_err() {
            continue;
        }
        if let Some(line) = summary(&text) {
            return shorten(&line, 160);
        }
    }
    String::new()
}

fn summary(text: &str) -> Option<String> {
    let mut in_code = false;
    let mut heading = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            in_code = !in_code;
            continue;
        }
        if in_code || line.is_empty() {
            continue;
        }
        if let Some(title) = line.strip_prefix('#') {
            if heading.is_none() {
                heading = Some(title.trim_start_matches('#').trim().to_owned());
            }
            continue;
        }
        if line.starts_with('!')
            || line.starts_with('[')
            || line.starts_with('<')
            || line.starts_with('|')
            || line.starts_with("---")
        {
            continue;
        }
        let cleaned: String = line
            .trim_start_matches(['>', '-', '*', ' '])
            .chars()
            .filter(|c| !matches!(c, '`' | '*'))
            .collect();
        let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
        if cleaned.chars().filter(|c| c.is_alphanumeric()).count() >= 8 {
            return Some(cleaned);
        }
    }
    heading.filter(|h| !h.is_empty())
}

fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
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
                "earshot-folders-{}-{}",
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

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn fixture() -> Temp {
        let temp = Temp::new();
        let root = &temp.0;
        std::fs::create_dir_all(root.join("repo-a/.git")).unwrap();
        write(
            &root.join("repo-a/README.md"),
            "# Repo A\n\n![badge](x)\n\nDoes something useful.\n\nMore text.\n",
        );
        write(
            &root.join("nested/inner/CLAUDE.md"),
            "# Inner\n\n- A nested project.\n",
        );
        write(
            &root.join("work-wt/checkout/README.md"),
            "# Skipped\n\nWorktree.\n",
        );
        write(
            &root.join("docs-only/README.md"),
            "# Docs\n\nJust a folder.\n",
        );
        write(&root.join("no-marker/file.txt"), "nothing");
        write(&root.join("extra/hand.md"), "x");
        temp
    }

    #[test]
    fn scans_projects_nested_once_and_skips_worktrees() {
        let temp = fixture();
        let index = Index::scan(std::slice::from_ref(&temp.0), &BTreeMap::new());
        let names: Vec<_> = index.folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            ["docs-only", "inner", "repo-a"],
            "found {:?}",
            index.folders
        );
        let repo = index.resolve("repo-a").unwrap();
        assert_eq!(repo.description, "Does something useful.");
        let inner = index.resolve("inner").unwrap();
        assert_eq!(inner.description, "A nested project.");
        assert!(index.resolve("work-wt").is_err());
        assert!(index.resolve("checkout").is_err());
    }

    #[test]
    fn aliases_attach_or_add_folders() {
        let temp = fixture();
        let mut aliases = BTreeMap::new();
        aliases.insert("repo ay".into(), "REPO-A".into());
        aliases.insert("the inner one".into(), "inner".into());
        aliases.insert("hand".into(), "extra/hand.md".into());
        aliases.insert("gone".into(), temp.0.join("missing").display().to_string());
        let index = Index::scan(std::slice::from_ref(&temp.0), &aliases);
        let repo = index.resolve("repo ay").unwrap();
        assert_eq!(repo.name, "repo-a");
        assert!(repo.aliases.contains(&"repo ay".to_string()));
        assert!(index.resolve("the inner one").is_ok());
        assert!(!index.folders.iter().any(|f| f.name == "missing"));
    }

    #[test]
    fn resolves_names_aliases_paths_and_hyphen_spaces() {
        let temp = fixture();
        let mut aliases = BTreeMap::new();
        aliases.insert("ear shot".into(), "repo-a".into());
        let index = Index::scan(std::slice::from_ref(&temp.0), &aliases);
        assert_eq!(index.resolve("repo-a").unwrap().name, "repo-a");
        assert_eq!(index.resolve("REPO A").unwrap().name, "repo-a");
        assert_eq!(index.resolve("ear shot").unwrap().name, "repo-a");
        let path = temp.0.canonicalize().unwrap().join("repo-a");
        assert_eq!(
            index.resolve(&path.display().to_string()).unwrap().name,
            "repo-a"
        );
        assert_eq!(index.resolve("  inner ").unwrap().name, "inner");
        assert_eq!(index.resolve(""), Err(ResolveError::NotFound));
        assert_eq!(index.resolve("nothing"), Err(ResolveError::NotFound));
    }

    #[test]
    fn a_project_root_is_indexed_and_its_children_are_still_scanned() {
        let temp = Temp::new();
        write(&temp.0.join("README.md"), "# Root\n\nA project root.\n");
        write(
            &temp.0.join("nested/README.md"),
            "# Nested\n\nA child project.\n",
        );
        let index = Index::scan(std::slice::from_ref(&temp.0), &BTreeMap::new());
        assert_eq!(index.folders.len(), 2, "{:?}", index.folders);
        let root = temp.0.canonicalize().unwrap();
        let found = index.folders.iter().find(|f| f.path == root).unwrap();
        assert_eq!(found.description, "A project root.");
        assert_eq!(
            index.resolve("nested").unwrap().description,
            "A child project."
        );
    }

    #[test]
    fn symlinked_folders_are_not_indexed() {
        let temp = fixture();
        let outside = Temp::new();
        write(
            &outside.0.join("linked-project/README.md"),
            "# Linked\n\nOutside project.\n",
        );
        std::os::unix::fs::symlink(
            outside.0.join("linked-project"),
            temp.0.join("linked-project"),
        )
        .unwrap();
        let index = Index::scan(std::slice::from_ref(&temp.0), &BTreeMap::new());
        assert!(
            !index.folders.iter().any(|f| f.name == "linked-project"),
            "{:?}",
            index.folders
        );
        let from_link = Index::scan(&[temp.0.join("linked-project")], &BTreeMap::new());
        assert!(from_link.folders.is_empty(), "{:?}", from_link.folders);
    }

    #[test]
    fn two_folders_with_one_name_are_ambiguous() {
        let temp = fixture();
        write(
            &temp.0.join("other/repo-a/README.md"),
            "# Again\n\nSecond copy.\n",
        );
        let index = Index::scan(std::slice::from_ref(&temp.0), &BTreeMap::new());
        assert_eq!(index.resolve("repo-a"), Err(ResolveError::Ambiguous));
    }

    #[test]
    fn prompt_lists_every_folder_with_path_and_description() {
        let temp = fixture();
        let index = Index::scan(std::slice::from_ref(&temp.0), &BTreeMap::new());
        let prompt = index.prompt();
        assert!(prompt.contains("- repo-a | "));
        assert!(prompt.contains("Does something useful."));
        assert!(prompt.contains("- inner | "));
        assert!(!prompt.contains("Worktree"));
        let empty = Index::default();
        assert_eq!(empty.prompt(), "(no project folders were found)");
    }

    #[test]
    fn long_descriptions_are_cut() {
        let text = "a".repeat(200);
        assert_eq!(shorten(&text, 10).chars().count(), 10);
        assert!(shorten(&text, 10).ends_with('…'));
        assert_eq!(shorten("short", 10), "short");
    }
}
