//! From Whisper's output to the text that is inserted.

/// Whisper's mark for a silent stretch, which can follow real words.
const BLANK: &str = "[BLANK_AUDIO]";

/// Cleans a transcript for insertion: one line, no control characters (so a paste can never press
/// Enter or send an escape sequence), `replacements` applied, and a space at the end so the
/// next dictation does not run into it. `None` when nothing was said, or when the model only
/// echoed the glossary `prompt` it was given.
pub fn finish(
    raw: &str,
    replacements: &[(String, String)],
    prompt: Option<&str>,
) -> Option<String> {
    let line = one_line(&raw.replace(BLANK, " "));
    if !line.chars().any(char::is_alphanumeric)
        || is_annotation(&line)
        || is_glossary_echo(&line, prompt)
    {
        return None;
    }
    let mut text = line;
    for (from, to) in replacements {
        text = replace_words(&text, from, to);
    }
    // Again, because a replacement can hold anything.
    Some(one_line(&text) + " ")
}

/// Whether `raw` is the glossary `prompt` the model was given, or a long run of it, rather than
/// words someone said: on near-silence the model sometimes returns its own prompt. A sentence that
/// only names a few glossary words has other words in it and is kept.
pub fn is_glossary_echo(raw: &str, prompt: Option<&str>) -> bool {
    let Some(prompt) = prompt else {
        return false;
    };
    let prompt = words(prompt);
    let said = words(raw);
    if said.is_empty() || prompt.is_empty() {
        return false;
    }
    let heading = said.first().is_some_and(|word| word == "glossary");
    let from_prompt = said.iter().filter(|word| prompt.contains(word)).count();
    if from_prompt != said.len() {
        return false;
    }
    heading && said.len() > 1 || said.iter().filter(|word| *word != "glossary").count() >= ECHO_RUN
}

/// How many glossary words in a row, without the heading, are a run of the prompt and not speech.
const ECHO_RUN: usize = 4;

/// The lowercase alphanumeric words of `text`.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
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
        finish(raw, &[], None)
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
            finish("Ghosty, T Mux and ghostyard; é ghosty", &pairs, None).unwrap(),
            "Ghostty, tmux and ghostyard; é Ghostty "
        );
    }

    #[test]
    fn a_replacement_cannot_press_enter() {
        let pairs = [("new line".into(), "\r\n".into())];
        assert_eq!(
            finish("git push new line", &pairs, None).unwrap(),
            "git push "
        );
    }

    #[test]
    fn a_replacement_may_hold_its_own_word() {
        let pairs = [
            ("tree".into(), "tree tree".into()),
            (String::new(), "x".into()),
        ];
        assert_eq!(finish("tree", &pairs, None).unwrap(), "tree tree ");
    }

    #[test]
    fn the_glossary_prompt_or_a_long_run_of_it_is_not_a_transcript() {
        let prompt = Some(
            "Glossary: claude-roost, deepseek-v4.1-flash, GLM 5.4, Pageboy, cue, tmux, Ghostty.",
        );
        for raw in [
            "Glossary: claude-roost, deepseek-v4.1-flash, GLM 5.4, Pageboy, cue, tmux, Ghostty.",
            "glossary claude roost deepseek v4 1 flash glm 5 4 pageboy cue tmux ghostty",
            "Glossary: claude-roost, deepseek-v4.1-flash, GLM 5.4, Pageboy, cue, tmux, Ghostty. \
             Glossary: claude-roost, deepseek-v4.1-flash, GLM 5.4, Pageboy, cue, tmux, Ghostty.",
            "claude-roost, deepseek-v4.1-flash, GLM 5.4, Pageboy, cue, tmux, Ghostty, tmux, Ghostty",
            "Glossary: claude-roost, deepseek-v4.1-flash",
        ] {
            assert!(is_glossary_echo(raw, prompt), "{raw:?}");
            assert_eq!(finish(raw, &[], prompt), None, "{raw:?}");
        }
        // Without a glossary there is nothing to echo, and a line with other words is speech.
        assert!(!is_glossary_echo("Glossary: Safari.", None));
        assert_eq!(
            finish("Glossary: Safari.", &[], None).unwrap(),
            "Glossary: Safari. "
        );
        assert!(!is_glossary_echo("Glossary: Safari.", prompt));
        let small = Some("Glossary: tmux, Ghostty.");
        assert!(is_glossary_echo("Glossary: tmux, Ghostty.", small));
        assert!(is_glossary_echo("tmux, Ghostty, tmux, Ghostty", small));
    }

    #[test]
    fn a_sentence_naming_a_few_glossary_words_is_kept() {
        let prompt = Some(
            "Glossary: claude-roost, deepseek-v4.1-flash, GLM 5.4, Pageboy, cue, tmux, Ghostty.",
        );
        for said in [
            "Open tmux and Ghostty.",
            "Run claude-roost on deepseek-v4.1-flash in tmux, then open Pageboy.",
            "tmux",
            "tmux and Ghostty",
            "Glossary of terms",
            "Tell me about the glossary",
        ] {
            assert!(!is_glossary_echo(said, prompt), "{said:?}");
            assert!(finish(said, &[], prompt).is_some(), "{said:?}");
        }
        let small = Some("Glossary: tmux, Ghostty.");
        assert!(!is_glossary_echo("Open tmux, then Ghostty.", small));
        assert!(!is_glossary_echo("tmux", small));
        assert!(!is_glossary_echo("tmux Ghostty", small));
    }
}
