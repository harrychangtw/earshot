//! What the user tells the live monitor beforehand or while it runs: folders, files and notes, one
//! to a line. A line that names a folder or a file attaches what can be read of it; any other line
//! is a note in the user's own words. It is read once, when it is attached, stays in memory, and
//! goes with every question to the model.

use crate::config::expand;
use crate::folders::{Index, ResolveError};
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::msg_send;
use objc2_foundation::{NSString, NSURL};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

/// How much of it goes with a question, in bytes: about four thousand tokens, in English as in
/// Chinese. Everything attached shares this.
const MOST: usize = 16_000;
/// What a folder says about itself, best first: a note made for this, then what it is, then what
/// its agents are told.
const DOCS: [&str; 6] = [
    "CONTEXT.md",
    "CONTEXT.txt",
    "README.md",
    "README.txt",
    "README",
    "AGENTS.md",
];
/// Read only without an AGENTS.md, which it often just points to.
const CLAUDE: &str = "CLAUDE.md";
/// Of a folder without any of those, this many of its text files are read.
const FILES: usize = 4;
/// How many names a folder's list has.
const NAMES: usize = 60;
/// How long a name may be on the capsule, in characters, before the capsule cuts it to its width.
const NAME: usize = 80;

/// One text that was attached, and what it is.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Part {
    head: String,
    text: String,
}

/// What the capsule says is attached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attached {
    pub kind: Kind,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Folder,
    File,
    Note,
    Several,
}

/// `names` as one thing to show; `None` when there are none.
fn attached(names: &[(Kind, String)]) -> Option<Attached> {
    let kind = match names {
        [] => return None,
        [(kind, _)] => *kind,
        _ => Kind::Several,
    };
    let names: Vec<_> = names.iter().map(|(_, name)| name.as_str()).collect();
    Some(Attached {
        kind,
        name: names.join(", "),
    })
}

/// Everything attached at one time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Context {
    names: Vec<(Kind, String)>,
    notes: Vec<String>,
    parts: Vec<Part>,
}

/// Where a line leads.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Found {
    Path(PathBuf),
    Note,
}

impl Context {
    /// What the capsule calls it; `None` when nothing is attached.
    pub fn name(&self) -> Option<Attached> {
        attached(&self.names)
    }

    /// The text for the model, empty when nothing is attached.
    pub fn describe(&self) -> String {
        let mut out = String::new();
        for note in &self.notes {
            out.push_str(&format!("The user's note: {note}\n"));
        }
        for part in &self.parts {
            out.push_str(&format!("--- {}\n{}\n", part.head, part.text.trim()));
        }
        out
    }

    /// Reads what each line of `text` attaches. The second value says what could not be attached.
    pub fn read(text: &str, roots: &[PathBuf], index: &Index) -> (Context, Vec<String>) {
        let mut context = Context::default();
        let mut problems = Vec::new();
        let mut seen = Vec::new();
        for line in lines(text) {
            let path = match find(line, roots, index) {
                Ok(Found::Path(path)) => path,
                Ok(Found::Note) => {
                    context.names.push((Kind::Note, short(line)));
                    context.notes.push(line.to_owned());
                    continue;
                }
                Err(why) => {
                    problems.push(why);
                    continue;
                }
            };
            if seen.contains(&path) {
                continue;
            }
            let kind = if path.is_dir() { Kind::Folder } else { Kind::File };
            let parts = if kind == Kind::Folder {
                Ok(folder(&path))
            } else {
                file(&path).map(|text| {
                    let head = format!("File {}", path.display());
                    vec![Part { head, text }]
                })
            };
            match parts {
                Ok(parts) => {
                    context.names.push((kind, short(&last(&path))));
                    context.parts.extend(parts);
                }
                Err(why) => problems.push(why),
            }
            seen.push(path);
        }
        let texts = context
            .notes
            .iter_mut()
            .chain(context.parts.iter_mut().map(|part| &mut part.text));
        share(texts.collect(), MOST);
        (context, problems)
    }
}

/// What the capsule calls the context typed as `text` until it has been read, which is nearly
/// always what it is called after that as well.
pub fn likely_name(text: &str) -> Option<Attached> {
    let names: Vec<_> = lines(text)
        .map(|line| {
            if spelled_out(line) {
                let kind = if expand(line).is_dir() { Kind::Folder } else { Kind::File };
                (kind, short(&last(Path::new(line))))
            } else {
                (Kind::Note, short(line))
            }
        })
        .collect();
    attached(&names)
}

/// The lines of `text` that say something, without the quotes a copied path may have.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(|line| {
            let line = line.trim();
            ['"', '\'']
                .iter()
                .find_map(|&quote| line.strip_prefix(quote)?.strip_suffix(quote))
                .unwrap_or(line)
        })
        .filter(|line| !line.is_empty())
}

/// Whether `line` is a path from the root or the home folder.
fn spelled_out(line: &str) -> bool {
    line.starts_with('/') || line.starts_with("~/") || line == "~"
}

fn last(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn short(name: &str) -> String {
    let mut out: String = name.chars().take(NAME).collect();
    if out.len() < name.len() {
        out.push('…');
    }
    out
}

/// What `line` names: a path, a project by its name or alias, something inside one of those
/// (`earshot/docs/guide.md`), or something right under a root. Anything else is a note.
fn find(line: &str, roots: &[PathBuf], index: &Index) -> Result<Found, String> {
    if spelled_out(line) {
        let path = expand(line);
        return if path.exists() {
            Ok(Found::Path(canonical(path)))
        } else {
            Err(format!("Nothing is at {line}, so it is not in the context"))
        };
    }
    match index.resolve(line) {
        Ok(folder) => return Ok(Found::Path(folder.path.clone())),
        Err(ResolveError::Ambiguous) => {
            return Err(format!(
                "More than one folder is called {line}: type its path instead"
            ));
        }
        Err(ResolveError::NotFound) => {}
    }
    let relative = Path::new(line);
    if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return Ok(Found::Note);
    }
    let inside = line
        .split_once('/')
        .and_then(|(first, rest)| Some(index.resolve(first).ok()?.path.join(rest)));
    Ok(inside
        .into_iter()
        .chain(roots.iter().map(|root| root.join(relative)))
        .find(|path| path.exists())
        .map_or(Found::Note, |path| Found::Path(canonical(path))))
}

fn canonical(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

/// What a folder has to say: its documents, best first, or else its first text files, and the names
/// of what is in it.
fn folder(path: &Path) -> Vec<Part> {
    let part = |file: &str| {
        let text = file_text(&path.join(file)).filter(|text| !text.trim().is_empty())?;
        let head = format!("{file} in the folder {}", path.display());
        Some(Part { head, text })
    };
    let mut names: Vec<(String, bool)> = std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path().is_dir())))
        .filter(|(name, _)| !name.starts_with('.'))
        .collect();
    names.sort();
    // By their names in the folder, whose case may differ.
    let named = |doc: &str| {
        names
            .iter()
            .find(|(name, folder)| !folder && name.eq_ignore_ascii_case(doc))
            .map(|(name, _)| name.as_str())
    };
    let mut docs: Vec<_> = DOCS.iter().filter_map(|doc| named(doc)).collect();
    if named("AGENTS.md").is_none() {
        docs.extend(named(CLAUDE));
    }
    let mut parts: Vec<_> = docs.into_iter().filter_map(part).collect();
    if parts.is_empty() {
        let texts = names.iter().filter(|(name, folder)| {
            let end = Path::new(name).extension().unwrap_or_default();
            !folder && (end.eq_ignore_ascii_case("md") || end.eq_ignore_ascii_case("txt"))
        });
        parts = texts.filter_map(|(name, _)| part(name)).take(FILES).collect();
    }
    let mut list: Vec<_> = names
        .iter()
        .take(NAMES)
        .map(|(name, folder)| format!("{name}{}", if *folder { "/" } else { "" }))
        .collect();
    if names.len() > NAMES {
        list.push(format!("and {} more", names.len() - NAMES));
    }
    parts.push(Part {
        head: format!("What is in the folder {}", path.display()),
        text: list.join(", "),
    });
    parts
}

/// The text of the document at `path`.
fn file(path: &Path) -> Result<String, String> {
    let end = path
        .extension()
        .map(|end| end.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let text = match end.as_str() {
        "pdf" => pdf_text(path),
        "docx" | "doc" | "rtf" | "rtfd" | "odt" | "html" | "htm" => converted(path),
        _ => file_text(path),
    };
    text.filter(|text| !text.trim().is_empty())
        .ok_or_else(|| format!("No text can be read from {}", last(path)))
}

/// A plain text file, no more of it than can go along. `None` when it is something else.
fn file_text(path: &Path) -> Option<String> {
    // Anything but a file, such as a pipe, could keep the reading waiting for ever.
    if !path.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MOST as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (!bytes.contains(&0)).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// The text of a document that macOS can convert.
fn converted(path: &Path) -> Option<String> {
    let output = Command::new("/usr/bin/textutil")
        .args(["-convert", "txt", "-stdout", "--"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[link(name = "PDFKit", kind = "framework")]
unsafe extern "C" {}

/// The text of the first pages of a PDF, as many as can go along.
fn pdf_text(path: &Path) -> Option<String> {
    autoreleasepool(|_| {
        let class = AnyClass::get(c"PDFDocument")?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?));
        let mut text = String::new();
        // SAFETY: PDFDocument's and PDFPage's own methods with the types they document. The
        // document is used on this thread only.
        unsafe {
            let document: Allocated<AnyObject> = msg_send![class, alloc];
            let document: Option<Retained<AnyObject>> = msg_send![document, initWithURL: &*url];
            let document = document?;
            let pages: usize = msg_send![&*document, pageCount];
            for page in 0..pages {
                let page: Option<Retained<AnyObject>> = msg_send![&*document, pageAtIndex: page];
                let words: Option<Retained<NSString>> =
                    page.and_then(|page| msg_send![&*page, string]);
                if let Some(words) = words {
                    text.push_str(&words.to_string());
                    text.push('\n');
                }
                if text.len() > MOST {
                    break;
                }
            }
        }
        Some(text)
    })
}

/// Cuts `texts` to `most` bytes together. Each may take an equal share, and what the short ones
/// leave goes to the long ones.
fn share(mut texts: Vec<&mut String>, most: usize) {
    const CUT: &str = "\n[cut here]";
    texts.sort_by_key(|text| text.len());
    let (mut left, mut count) = (most, texts.len());
    for text in texts {
        let part = left / count;
        if text.len() > part {
            let mut end = part.saturating_sub(CUT.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push_str(CUT);
        }
        left = left.saturating_sub(text.len());
        count -= 1;
    }
}

/// Where the running monitor finds what is attached now. What is typed later wins, however long
/// each takes to read.
#[derive(Clone, Default)]
pub struct Shelf(Arc<Mutex<Slot>>);

#[derive(Default)]
struct Slot {
    issued: u64,
    context: Arc<Context>,
}

impl Shelf {
    /// A number for something that is about to be read.
    pub fn issue(&self) -> u64 {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        slot.issued += 1;
        slot.issued
    }

    /// Attaches `context`, read under `number`, unless something was typed after it. Returns
    /// whether it is attached.
    pub fn put(&self, number: u64, context: Context) -> bool {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let latest = slot.issued == number;
        if latest {
            slot.context = Arc::new(context);
        }
        latest
    }

    pub fn get(&self) -> Arc<Context> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .context
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Temp {
            let path = std::env::temp_dir().join(format!(
                "huss-context-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Temp(path.canonicalize().unwrap())
        }

        fn write(&self, name: &str, text: impl AsRef<[u8]>) {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn read(&self, text: &str) -> (Context, Vec<String>) {
            let roots = [self.0.clone()];
            let aliases = BTreeMap::from([("ear shot".to_owned(), "earshot".to_owned())]);
            Context::read(text, &roots, &Index::scan(&roots, &aliases))
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn plain_words_are_a_note() {
        let temp = Temp::new();
        let (context, problems) = temp.read("this meeting is about the AMD-ITRI report\n\n..\n");
        assert!(problems.is_empty());
        assert_eq!(
            context.describe(),
            "The user's note: this meeting is about the AMD-ITRI report\nThe user's note: ..\n"
        );
        assert_eq!(temp.read(" \n ").0, Context::default());
        assert_eq!(Context::default().name(), None);
        assert_eq!(Context::default().describe(), "");
    }

    #[test]
    fn a_folder_gives_its_own_note_first_and_then_what_describes_it() {
        let temp = Temp::new();
        temp.write("earshot/README.md", "The readme.");
        temp.write("earshot/AGENTS.md", "For agents.");
        temp.write("earshot/CLAUDE.md", "@AGENTS.md");
        temp.write("earshot/context.md", "Read me first.");
        temp.write("earshot/src/main.rs", "fn main() {}");
        for named in ["earshot", "EARSHOT", "ear shot"] {
            let (context, problems) = temp.read(named);
            assert!(problems.is_empty(), "{problems:?}");
            assert_eq!(context.name().map(|it| it.name).as_deref(), Some("earshot"));
            let texts: Vec<_> = context.parts.iter().map(|p| p.text.as_str()).collect();
            assert_eq!(
                texts,
                [
                    "Read me first.",
                    "The readme.",
                    "For agents.",
                    "AGENTS.md, CLAUDE.md, README.md, context.md, src/"
                ]
            );
        }
    }

    #[test]
    fn a_folder_that_is_no_project_is_found_under_a_root_and_gives_its_texts() {
        let temp = Temp::new();
        temp.write("AMD-ITRI 結案報告/大綱.md", "第一章");
        temp.write("AMD-ITRI 結案報告/figure.png", [0u8, 1, 2]);
        let (context, problems) = temp.read("AMD-ITRI 結案報告");
        assert!(problems.is_empty());
        assert_eq!(context.name().map(|it| it.name).as_deref(), Some("AMD-ITRI 結案報告"));
        assert!(context.describe().contains("第一章"));
        assert!(context.describe().contains("figure.png, 大綱.md"));
    }

    #[test]
    fn files_are_found_by_path_and_inside_a_project() {
        let temp = Temp::new();
        temp.write("earshot/README.md", "The readme.");
        temp.write("earshot/docs/guide.md", "The guide.");
        let full = temp.0.join("earshot/docs/guide.md").display().to_string();
        for line in [full.clone(), format!("\"{full}\""), "earshot/docs/guide.md".into()] {
            let (context, problems) = temp.read(&line);
            assert!(problems.is_empty(), "{problems:?}");
            assert_eq!(context.name().map(|it| it.name).as_deref(), Some("guide.md"));
            assert_eq!(context.parts[0].text, "The guide.");
        }
        assert_eq!(temp.read(&full).0.name().map(|it| it.kind), Some(Kind::File));
        assert_eq!(temp.read("earshot").0.name().map(|it| it.kind), Some(Kind::Folder));
        // The same thing twice counts once.
        let (context, _) = temp.read(&format!("{full}\nearshot/docs/guide.md\nask about costs"));
        assert_eq!(context.name().map(|it| it.name).as_deref(), Some("guide.md, ask about costs"));
        assert_eq!(context.parts.len(), 1);
    }

    #[test]
    fn what_cannot_be_attached_is_said_and_the_rest_is_attached() {
        let temp = Temp::new();
        temp.write("picture.bin", [1u8, 0, 2]);
        temp.write("one/twin/README.md", "1");
        temp.write("two/twin/README.md", "2");
        let (context, problems) = temp.read("/no/such/thing\npicture.bin\ntwin\na note");
        assert_eq!(context.name().map(|it| it.name).as_deref(), Some("a note"));
        assert_eq!(
            problems,
            [
                "Nothing is at /no/such/thing, so it is not in the context",
                "No text can be read from picture.bin",
                "More than one folder is called twin: type its path instead",
            ]
        );
    }

    #[test]
    fn a_rich_document_gives_its_text() {
        let temp = Temp::new();
        temp.write("report.rtf", r"{\rtf1\ansi The final report.}");
        let (context, problems) = temp.read("report.rtf");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(context.parts[0].text.trim(), "The final report.");
    }

    #[test]
    fn a_pdf_gives_its_text() {
        let temp = Temp::new();
        let page = "BT /F1 24 Tf 72 700 Td (Quarterly budget) Tj ET";
        let objects = [
            "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
            "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_owned(),
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Contents 4 0 R\
             /Resources<</Font<</F1 5 0 R>>>>>>"
                .to_owned(),
            format!("<</Length {}>>stream\n{page}\nendstream", page.len()),
            "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>".to_owned(),
        ];
        let mut pdf = String::from("%PDF-1.4\n");
        let mut table = String::from("0000000000 65535 f \n");
        for (at, object) in objects.iter().enumerate() {
            table.push_str(&format!("{:010} 00000 n \n", pdf.len()));
            pdf.push_str(&format!("{} 0 obj{object}endobj\n", at + 1));
        }
        let start = pdf.len();
        pdf.push_str(&format!(
            "xref\n0 6\n{table}trailer<</Size 6/Root 1 0 R>>\nstartxref\n{start}\n%%EOF"
        ));
        temp.write("budget.pdf", pdf);
        let (context, problems) = temp.read("budget.pdf");
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(context.parts[0].text.trim(), "Quarterly budget");
    }

    #[test]
    fn long_texts_share_what_short_ones_leave() {
        let mut texts = ["報".repeat(9000), "short".to_owned(), "b".repeat(9000)];
        share(texts.iter_mut().collect(), 10_000);
        assert_eq!(texts[1], "short");
        let all: usize = texts.iter().map(String::len).sum();
        assert!((9_900..=10_000).contains(&all), "{all}");
        assert!(texts[0].ends_with("[cut here]") && texts[2].ends_with("[cut here]"));
        let mut one = ["b".repeat(100)];
        share(one.iter_mut().collect(), 100);
        assert_eq!(one[0].len(), 100);
        share(Vec::new(), 100);
    }

    #[test]
    fn the_likely_name_is_the_one_it_gets() {
        let temp = Temp::new();
        temp.write("earshot/README.md", "The readme.");
        let full = format!("{}/earshot", temp.0.display());
        for text in ["earshot", &full, "about costs\nearshot"] {
            let name = |it: Option<Attached>| it.map(|it| it.name);
            assert_eq!(name(likely_name(text)), name(temp.read(text).0.name()));
        }
        assert_eq!(likely_name(" \n"), None);
    }

    #[test]
    fn what_is_typed_last_wins_however_long_it_takes_to_read() {
        let shelf = Shelf::default();
        let note = |text: &str| Context {
            names: vec![(Kind::Note, text.into())],
            ..Context::default()
        };
        let (first, second) = (shelf.issue(), shelf.issue());
        assert!(shelf.put(second, note("second")));
        assert!(!shelf.put(first, note("first")));
        assert_eq!(shelf.get().name().map(|it| it.name).as_deref(), Some("second"));
    }
}
