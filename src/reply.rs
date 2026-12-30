//! The director's replies, read from Markdown into the few kinds of block the reply card draws.
//! A block is one row of the card: a picture or a list of steps would be another kind here, and
//! another arm where `content` turns blocks into views.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Plain,
    Bold,
    Code,
}

/// Text in one style, with the address it links to when it is a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
    pub link: Option<String>,
}

impl Span {
    fn new(text: &str, style: Style, link: Option<&str>) -> Span {
        Span {
            text: text.to_owned(),
            style,
            link: link.map(str::to_owned),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Heading(Vec<Span>),
    Text(Vec<Span>),
    /// A list item: how deep it is nested, and its bullet or number.
    Item {
        depth: usize,
        mark: String,
        text: Vec<Span>,
    },
    /// Lines kept as they are.
    Code(String),
}

/// Reads `markdown`. What it does not know stays as plain text.
pub fn parse(markdown: &str) -> Vec<Block> {
    enum Open {
        Text(String),
        Item(usize, String, String),
        Table(String),
    }
    fn close(open: &mut Option<Open>, blocks: &mut Vec<Block>) {
        blocks.extend(open.take().map(|open| match open {
            Open::Text(text) => Block::Text(spans(&text)),
            Open::Item(depth, mark, text) => Block::Item {
                depth,
                mark,
                text: spans(&text),
            },
            Open::Table(text) => Block::Code(text),
        }));
    }
    let mut blocks = Vec::new();
    let mut open = None;
    let mut lines = markdown.lines();
    while let Some(line) = lines.next() {
        let text = line.trim();
        let rule = text.len() >= 3
            && ['-', '*', '_']
                .iter()
                .any(|c| text.chars().all(|t| t == *c));
        if text.is_empty() || rule {
            close(&mut open, &mut blocks);
        } else if text.starts_with("```") {
            close(&mut open, &mut blocks);
            let code: Vec<_> = lines
                .by_ref()
                .take_while(|line| !line.trim().starts_with("```"))
                .collect();
            if !code.is_empty() {
                blocks.push(Block::Code(code.join("\n")));
            }
        } else if let Some(heading) = heading(text) {
            close(&mut open, &mut blocks);
            blocks.push(Block::Heading(spans(heading)));
        } else if let Some((mark, rest)) = item(text) {
            close(&mut open, &mut blocks);
            let indent = line.len() - line.trim_start().len();
            open = Some(Open::Item((indent / 2).min(3), mark, rest.to_owned()));
        } else if text.starts_with('|') {
            if !matches!(open, Some(Open::Table(_))) {
                close(&mut open, &mut blocks);
            }
            // The line under a table's head only draws a rule.
            if text.chars().any(|c| !"|-: ".contains(c)) {
                match &mut open {
                    Some(Open::Table(table)) => {
                        table.push('\n');
                        table.push_str(text);
                    }
                    _ => open = Some(Open::Table(text.to_owned())),
                }
            }
        } else {
            let text = text.trim_start_matches("> ");
            match &mut open {
                Some(Open::Text(whole) | Open::Item(_, _, whole)) => {
                    whole.push('\n');
                    whole.push_str(text);
                }
                _ => {
                    close(&mut open, &mut blocks);
                    open = Some(Open::Text(text.to_owned()));
                }
            }
        }
    }
    close(&mut open, &mut blocks);
    blocks
}

fn heading(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches('#');
    let level = line.len() - rest.len();
    (1..=6).contains(&level).then_some(rest)?.strip_prefix(' ')
}

/// A list item's bullet or number, and its text.
fn item(line: &str) -> Option<(String, &str)> {
    for bullet in ["- ", "* ", "+ ", "• "] {
        if let Some(rest) = line.strip_prefix(bullet) {
            return Some(("•".into(), rest.trim_start()));
        }
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    let rest = &line[digits..];
    let text = rest.strip_prefix(". ").or(rest.strip_prefix(") "))?;
    (1..=3)
        .contains(&digits)
        .then(|| (format!("{}.", &line[..digits]), text.trim_start()))
}

/// Splits a run of text by its bold and code marks, and drops the marks of links and italics.
/// Links, written as `[label](address)` or as an address itself, keep the address they open.
fn spans(text: &str) -> Vec<Span> {
    spans_in(text, None)
}

/// As [`spans`], with `href` the address of the link this run is the label of, if it is one.
fn spans_in(text: &str, href: Option<&str>) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    let mut add = |text: &str, style: Style, link: Option<&str>| {
        if text.is_empty() {
            return;
        }
        let link = link.or(href);
        match out.last_mut() {
            Some(last) if last.style == style && last.link.as_deref() == link => {
                last.text.push_str(text);
            }
            _ => out.push(Span::new(text, style, link)),
        }
    };
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some((code, after)) = enclosed(rest, "`") {
            add(code, Style::Code, None);
            rest = after;
        } else if let Some((bold, after)) = enclosed(rest, "**").or(enclosed(rest, "__")) {
            for part in spans_in(bold, href) {
                let style = if part.style == Style::Code {
                    part.style
                } else {
                    Style::Bold
                };
                add(&part.text, style, part.link.as_deref());
            }
            rest = after;
        } else if let Some((italic, after)) = enclosed(rest, "*") {
            for part in spans_in(italic, href) {
                add(&part.text, part.style, part.link.as_deref());
            }
            rest = after;
        } else if href.is_none()
            && let Some((label, url, after)) = link(rest)
        {
            for part in spans_in(label, Some(url)) {
                add(&part.text, part.style, part.link.as_deref());
            }
            rest = after;
        } else if href.is_none()
            && let Some((url, after)) = bare_url(rest)
        {
            add(url, Style::Plain, Some(url));
            rest = after;
        } else {
            let (one, after) = rest.split_at(c.len_utf8());
            add(one, Style::Plain, None);
            rest = after;
        }
    }
    out
}

/// What stands between `mark` at the start of `text` and the next one, and what comes after. The
/// marks must hug the text, so a lone star stays a star.
fn enclosed<'a>(text: &'a str, mark: &str) -> Option<(&'a str, &'a str)> {
    let inner = text.strip_prefix(mark)?;
    let end = inner.find(mark)?;
    let (inside, after) = inner.split_at(end);
    let hugs = !inside.is_empty() && inside.trim() == inside;
    hugs.then(|| (inside, &after[mark.len()..]))
}

/// A Markdown link `[label](address)`: its label, its address, and what comes after.
fn link(text: &str) -> Option<(&str, &str, &str)> {
    let (label, rest) = text.strip_prefix('[')?.split_once("](")?;
    let (url, after) = rest.split_once(')')?;
    let real = !url.is_empty() && !url.contains(['\n', ' ']);
    (!label.contains(['[', '\n']) && real).then_some((label, url, after))
}

/// An address written as itself at the start of `text`, and what comes after it. Punctuation
/// that belongs to the sentence around it stays there.
fn bare_url(text: &str) -> Option<(&str, &str)> {
    let scheme = ["https://", "http://"]
        .into_iter()
        .find(|scheme| text.starts_with(scheme))?;
    let end = text
        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`'))
        .unwrap_or(text.len());
    let mut url = &text[..end];
    while let Some(last) = url.chars().last() {
        let count =
            |open: char, close: char| url.matches(close).count() > url.matches(open).count();
        let trim = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' => true,
            ')' => count('(', ')'),
            ']' => count('[', ']'),
            '}' => count('{', '}'),
            _ => false,
        };
        if !trim || url.len() <= scheme.len() {
            break;
        }
        url = &url[..url.len() - last.len_utf8()];
    }
    (url.len() > scheme.len()).then(|| (url, &text[url.len()..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> Vec<Span> {
        vec![Span::new(text, Style::Plain, None)]
    }

    fn link(text: &str, url: &str) -> Span {
        Span::new(text, Style::Plain, Some(url))
    }

    #[test]
    fn a_reply_becomes_blocks() {
        let reply = "Two ways:\n\n## First\n- **Local** index\n  - nested\n2. Run `ls`\n   now\n\n\
                     ```sh\nls -a\n\nls\n```\n---\n| a | b |\n|---|---|\n| 1 | 2 |\n\nWhich?";
        let item = |depth, mark: &str, text| Block::Item {
            depth,
            mark: mark.into(),
            text,
        };
        assert_eq!(
            parse(reply),
            [
                Block::Text(plain("Two ways:")),
                Block::Heading(plain("First")),
                item(
                    0,
                    "•",
                    vec![
                        Span::new("Local", Style::Bold, None),
                        Span::new(" index", Style::Plain, None)
                    ]
                ),
                item(1, "•", plain("nested")),
                item(
                    0,
                    "2.",
                    vec![
                        Span::new("Run ", Style::Plain, None),
                        Span::new("ls", Style::Code, None),
                        Span::new("\nnow", Style::Plain, None)
                    ]
                ),
                Block::Code("ls -a\n\nls".into()),
                Block::Code("| a | b |\n| 1 | 2 |".into()),
                Block::Text(plain("Which?")),
            ]
        );
    }

    #[test]
    fn marks_that_mark_nothing_stay() {
        for text in [
            "2 * 3 * 4",
            "a ** b",
            "5` tall",
            "[x] done",
            "#tag",
            "3.5 km",
            "你好*",
        ] {
            assert_eq!(parse(text), [Block::Text(plain(text))], "{text}");
        }
        assert_eq!(
            spans("see [the *docs*](https://x.y) or *this*"),
            vec![
                Span::new("see ", Style::Plain, None),
                link("the docs", "https://x.y"),
                Span::new(" or this", Style::Plain, None),
            ]
        );
        assert_eq!(parse("```\nunclosed"), [Block::Code("unclosed".into())]);
        assert!(parse(" \n\n").is_empty());
    }

    #[test]
    fn a_link_keeps_its_address_and_a_written_address_is_a_link() {
        let url = "https://app.notion.com/p/445ce790c62d81558d1edb9d74c72585?pvs=204";
        assert_eq!(
            spans(&format!("Open {url} now.")),
            vec![
                Span::new("Open ", Style::Plain, None),
                link(url, url),
                Span::new(" now.", Style::Plain, None),
            ]
        );
        // Punctuation around an address belongs to the sentence, not the address.
        assert_eq!(
            spans("(see https://x.y/a_(b))."),
            vec![
                Span::new("(see ", Style::Plain, None),
                link("https://x.y/a_(b)", "https://x.y/a_(b)"),
                Span::new(").", Style::Plain, None),
            ]
        );
        // A link's label keeps the styles inside it, and never becomes a link of its own.
        assert_eq!(
            spans("[**the** `docs`](https://x.y)"),
            vec![
                Span::new("the", Style::Bold, Some("https://x.y")),
                Span::new(" ", Style::Plain, Some("https://x.y")),
                Span::new("docs", Style::Code, Some("https://x.y")),
            ]
        );
        // A scheme alone or a word that only looks like one stays plain text.
        assert_eq!(spans("https:// x"), plain("https:// x"));
        assert_eq!(spans("http:/x"), plain("http:/x"));
    }
}
