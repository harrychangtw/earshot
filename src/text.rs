//! From Whisper's output to the text that is inserted.

/// Whisper's mark for a silent stretch, which can follow real words.
const BLANK: &str = "[BLANK_AUDIO]";

/// Cleans a transcript for insertion: one line, no control characters (so a paste can never press
/// Enter or send an escape sequence), `replacements` applied, and a space at the end so the
/// next dictation does not run into it. `None` when nothing was said.
pub fn finish(raw: &str, replacements: &[(String, String)]) -> Option<String> {
    let line = one_line(&raw.replace(BLANK, " "));
    if !line.chars().any(char::is_alphanumeric) || is_annotation(&line) {
        return None;
    }
    let mut text = line;
    for (from, to) in replacements {
        text = replace_words(&text, from, to);
    }
    // Again, because a replacement can hold anything.
    Some(one_line(&text) + " ")
}

/// `text` without unsafe characters, its words one space apart.
fn one_line(text: &str) -> String {
    let visible: String = text
        .chars()
        .map(|c| if is_unsafe(c) { ' ' } else { c })
        .collect();
    visible.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Control characters, line separators, and the invisible marks that reorder text.
fn is_unsafe(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{2028}' | '\u{2029}' | '\u{200e}' | '\u{200f}')
        || ('\u{202a}'..='\u{202e}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

/// Whisper's marks for sounds that are not words, such as `[BLANK_AUDIO]` or `(wind blowing)`.
fn is_annotation(line: &str) -> bool {
    [('[', ']'), ('(', ')')].iter().any(|&(open, close)| {
        line.starts_with(open) && line.find(close) == Some(line.len() - close.len_utf8())
    })
}

/// Replaces `from` where it stands as whole words, ignoring ASCII case.
fn replace_words(text: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut before = None;
    while let Some(c) = rest.chars().next() {
        let hit = !from.is_empty()
            && !before.is_some_and(char::is_alphanumeric)
            && rest
                .get(..from.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(from))
            && !rest[from.len()..]
                .chars()
                .next()
                .is_some_and(char::is_alphanumeric);
        let taken = if hit { from.len() } else { c.len_utf8() };
        out.push_str(if hit { to } else { &rest[..taken] });
        before = rest[..taken].chars().last();
        rest = &rest[taken..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(raw: &str) -> Option<String> {
        finish(raw, &[])
    }

    #[test]
    fn one_line_with_a_space_at_the_end() {
        assert_eq!(plain(" Hello there. ").as_deref(), Some("Hello there. "));
        assert_eq!(
            plain("one\ntwo\r\nthree\t4").as_deref(),
            Some("one two three 4 ")
        );
    }

    #[test]
    fn nothing_that_drives_a_terminal_survives() {
        let text = plain("rm\u{1b}[201~\r\u{3}x\u{2028}y\u{202e}z\u{7f}").unwrap();
        assert_eq!(text, "rm [201~ x y z ");
    }

    #[test]
    fn shell_characters_and_unicode_stay() {
        let said = "echo \"$HOME\" `x` \\ é 你好 🙂";
        assert_eq!(plain(said).unwrap(), format!("{said} "));
    }

    #[test]
    fn no_words_is_nothing() {
        for raw in ["", " . ", "...", "[BLANK_AUDIO]", "(wind blowing)", "\n"] {
            assert_eq!(plain(raw), None, "{raw:?}");
        }
        assert!(plain("(a) or (b)").is_some());
        assert_eq!(plain("Ship it. [BLANK_AUDIO]").unwrap(), "Ship it. ");
    }

    #[test]
    fn replacements_match_whole_words_in_any_case() {
        let pairs = [
            ("ghosty".into(), "Ghostty".into()),
            ("t mux".into(), "tmux".into()),
        ];
        assert_eq!(
            finish("Ghosty, T Mux and ghostyard; é ghosty", &pairs).unwrap(),
            "Ghostty, tmux and ghostyard; é Ghostty "
        );
    }

    #[test]
    fn a_replacement_cannot_press_enter() {
        let pairs = [("new line".into(), "\r\n".into())];
        assert_eq!(finish("git push new line", &pairs).unwrap(), "git push ");
    }

    #[test]
    fn a_replacement_may_hold_its_own_word() {
        let pairs = [
            ("tree".into(), "tree tree".into()),
            (String::new(), "x".into()),
        ];
        assert_eq!(finish("tree", &pairs).unwrap(), "tree tree ");
    }
}
