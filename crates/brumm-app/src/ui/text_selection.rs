//! Mouse selection of the text inside one bubble: which part is selected, which character is under
//! the pointer, and the highlight. A bubble paints one or more [`Segment`]s (one per markdown
//! block, or the visible slice of a long note); positions stay valid when these are laid out anew.

use std::{ops::Range, sync::Arc};

use egui::{
    Galley, Pos2, Rect, Visuals,
    text::{CCursor, CharIndex},
    text_selection::{CCursorRange, visuals::paint_text_selection},
};

use crate::ui::theme;

/// A place in a message's text. Ordered the way the text reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextPos {
    /// Index of the markdown text block; 0 for a plain message.
    pub block: usize,
    /// Byte offset in the text of that block.
    pub byte: usize,
}

/// From where the drag started to where the pointer is, in either direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextRange {
    pub anchor: TextPos,
    pub head: TextPos,
}

impl TextRange {
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// The selected bytes of a string that starts at `base` in `block` and is `len` bytes long,
    /// relative to that string.
    pub fn within(&self, block: usize, base: usize, len: usize) -> Option<Range<usize>> {
        let (from, to) = (self.anchor.min(self.head), self.anchor.max(self.head));
        if block < from.block || block > to.block {
            return None;
        }
        let local = |pos: TextPos| pos.byte.saturating_sub(base).min(len);
        let start = if block == from.block { local(from) } else { 0 };
        let end = if block == to.block { local(to) } else { len };
        (start < end).then_some(start..end)
    }

    /// Draws the highlight into `galley`, which shows `block` from byte `base` on.
    pub fn highlight(
        &self,
        visuals: &Visuals,
        galley: &mut Arc<Galley>,
        block: usize,
        base: usize,
    ) {
        let text = galley.text();
        let Some(bytes) = self.within(block, base, text.len()) else {
            return;
        };
        let cursor = |byte| CCursor::new(char_of_byte(text, byte));
        let range = CCursorRange::two(cursor(bytes.start), cursor(bytes.end));
        let mut visuals = visuals.clone();
        visuals.selection.bg_fill = theme::ACCENT;
        visuals.selection.stroke.color = theme::TEXT;
        paint_text_selection(galley, &visuals, &range, None);
    }
}

/// Selectable text as painted this frame.
pub struct Segment {
    pub origin: Pos2,
    pub galley: Arc<Galley>,
    pub block: usize,
    /// Byte offset of the galley's text in its block.
    pub base: usize,
}

impl Segment {
    pub fn rect(&self) -> Rect {
        Rect::from_min_size(self.origin, self.galley.size())
    }
}

/// The text position closest to `pointer`, also when it is beside, above or below the text.
pub fn position_at(segments: &[Segment], pointer: Pos2) -> Option<TextPos> {
    let distance = |segment: &Segment| {
        let rect = segment.rect();
        let gap = rect.clamp(pointer) - pointer;
        (gap.y.abs(), gap.x.abs())
    };
    let segment = segments.iter().min_by(|a, b| {
        let (a, b) = (distance(a), distance(b));
        a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
    })?;
    let cursor = segment.galley.cursor_from_pos(pointer - segment.origin);
    Some(TextPos {
        block: segment.block,
        byte: segment.base + byte_of_char(segment.galley.text(), cursor.index),
    })
}

fn byte_of_char(text: &str, index: CharIndex) -> usize {
    text.char_indices()
        .nth(index.0)
        .map_or(text.len(), |(byte, _)| byte)
}

fn char_of_byte(text: &str, byte: usize) -> CharIndex {
    CharIndex(
        text.char_indices()
            .take_while(|(start, _)| *start < byte)
            .count(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(block: usize, byte: usize) -> TextPos {
        TextPos { block, byte }
    }

    #[test]
    fn a_range_covers_the_same_text_in_both_directions() {
        let forward = TextRange {
            anchor: pos(0, 3),
            head: pos(2, 4),
        };
        let backward = TextRange {
            anchor: forward.head,
            head: forward.anchor,
        };
        for range in [forward, backward] {
            assert_eq!(range.within(0, 0, 10), Some(3..10));
            assert_eq!(range.within(1, 0, 5), Some(0..5));
            assert_eq!(range.within(2, 0, 9), Some(0..4));
            assert_eq!(range.within(3, 0, 9), None);
        }
    }

    #[test]
    fn a_slice_of_a_long_note_gets_only_its_part() {
        let range = TextRange {
            anchor: pos(0, 50),
            head: pos(0, 150),
        };
        assert_eq!(range.within(0, 100, 100), Some(0..50));
        assert_eq!(range.within(0, 0, 100), Some(50..100));
        assert_eq!(range.within(0, 200, 100), None);
    }

    #[test]
    fn bytes_and_chars_convert_around_multibyte_text() {
        let text = "aé😀b";
        for (index, (byte, _)) in text.char_indices().enumerate() {
            assert_eq!(byte_of_char(text, CharIndex(index)), byte);
            assert_eq!(char_of_byte(text, byte), CharIndex(index));
        }
        assert_eq!(byte_of_char(text, CharIndex(99)), text.len());
    }
}
