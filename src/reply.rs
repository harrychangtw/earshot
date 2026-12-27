//! The director's replies, read from Markdown into the few kinds of block the reply card draws.
//! A block is one row of the card: a picture or a list of steps would be another kind here, and
//! another arm where `content` turns blocks into views.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Plain,
    Bold,
    Code,
}

/// Text in one style.
pub type Span = (String, Style);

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
fn spans(text: &str) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    let mut add = |text: &str, style: Style| match out.last_mut() {
        Some((last, kind)) if *kind == style => last.push_str(text),
        _ if text.is_empty() => {}
        _ => out.push((text.to_owned(), style)),
    };
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some((code, after)) = enclosed(rest, "`") {
            add(code, Style::Code);
            rest = after;
        } else if let Some((bold, after)) = enclosed(rest, "**").or(enclosed(rest, "__")) {
            for (part, style) in spans(bold) {
                let code = style == Style::Code;
                add(&part, if code { style } else { Style::Bold });
            }
            rest = after;
        } else if let Some((italic, after)) = enclosed(rest, "*") {
            for (part, style) in spans(italic) {
                add(&part, style);
            }
            rest = after;
        } else if let Some((label, after)) = link(rest) {
            add(label, Style::Plain);
            rest = after;
        } else {
            let (one, after) = rest.split_at(c.len_utf8());
            add(one, Style::Plain);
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

fn link(text: &str) -> Option<(&str, &str)> {
    let (label, rest) = text.strip_prefix('[')?.split_once("](")?;
    let (_, after) = rest.split_once(')')?;
    (!label.contains(['[', '\n'])).then_some((label, after))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> Vec<Span> {
        vec![(text.into(), Style::Plain)]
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
                        ("Local".into(), Style::Bold),
                        (" index".into(), Style::Plain)
                    ]
                ),
                item(1, "•", plain("nested")),
                item(
                    0,
                    "2.",
                    vec![
                        ("Run ".into(), Style::Plain),
                        ("ls".into(), Style::Code),
                        ("\nnow".into(), Style::Plain)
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
            plain("see the *docs* or this")
        );
        assert_eq!(parse("```\nunclosed"), [Block::Code("unclosed".into())]);
        assert!(parse(" \n\n").is_empty());
    }
}
