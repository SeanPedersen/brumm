//! Gives the browser's hidden text input (eframe's "text agent", patched in `vendor/eframe`) the
//! text before the composer's cursor. Without it the phone keyboard sees an empty field, so
//! autocorrect and suggestions act on fragments detached from what is on screen.

/// Characters of context handed to the keyboard; more adds nothing for corrections.
#[cfg(any(target_family = "wasm", test))]
const CONTEXT_CHARS: usize = 256;

/// The last `CONTEXT_CHARS` characters of `text` before the char index `cursor`. Line breaks become
/// spaces: the hidden input is single-line and would strip them, which shifts every later char
/// and makes the next keystroke delete the wrong one.
#[cfg(any(target_family = "wasm", test))]
fn context_before(text: &str, cursor: usize) -> String {
    let before: Vec<char> = text
        .chars()
        .take(cursor)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let start = before.len().saturating_sub(CONTEXT_CHARS);
    before[start..].iter().collect()
}

/// Call each frame while the composer has focus; `cursor` is the caret's char index.
#[cfg(target_family = "wasm")]
pub fn mirror_composer(text: &str, cursor: usize) {
    eframe::web::set_context_before_cursor(context_before(text, cursor));
}

#[cfg(not(target_family = "wasm"))]
pub fn mirror_composer(_text: &str, _cursor: usize) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_text_before_the_cursor() {
        assert_eq!(context_before("hello world", 5), "hello");
        assert_eq!(context_before("héllo", 2), "hé");
    }

    #[test]
    fn keeps_only_the_tail_of_long_text() {
        let text = "a".repeat(CONTEXT_CHARS + 10);
        assert_eq!(
            context_before(&text, text.len()).chars().count(),
            CONTEXT_CHARS
        );
    }

    #[test]
    fn line_breaks_keep_their_char_count() {
        assert_eq!(context_before("hi\n\nyo", 99), "hi  yo");
    }

    #[test]
    fn cursor_past_the_end_is_clamped() {
        assert_eq!(context_before("abc", 99), "abc");
    }
}
