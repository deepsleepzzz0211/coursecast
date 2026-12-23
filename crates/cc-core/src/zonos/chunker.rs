//! ZONOS text chunker (ticket 08): sentence-boundary splitting of long pages into
//! `/v2/generate` chunks without dropping a single character.

/// Chunking strategy version; the engine splits long pages on sentence boundaries
/// (ticket 02). The token stays in the model identity so changing the splitter
/// invalidates earlier pages.
pub const ZONOS_CHUNK_STRATEGY: &str = "sentence-250-v1";
/// Target character count of one `/v2/generate` chunk. Longer pages are split on
/// sentence boundaries; a single sentence longer than this is hard-split.
pub const ZONOS_CHUNK_TARGET_CHARS: usize = 250;

fn is_terminator(ch: char) -> bool {
    matches!(ch, '。' | '！' | '？' | '；' | '!' | '?' | ';' | '…')
}

fn is_closing(ch: char) -> bool {
    matches!(
        ch,
        '”' | '’' | '"' | '\'' | '）' | ')' | '】' | ']' | '」' | '』' | '》' | '}'
    )
}

fn is_sentence_end(chars: &[(usize, char)], i: usize) -> bool {
    let ch = chars[i].1;
    if is_terminator(ch) || ch == '\n' {
        return true;
    }
    if ch == '.' {
        return match chars.get(i + 1) {
            None => true,
            Some((_, next)) => next.is_whitespace() || is_closing(*next),
        };
    }
    false
}

/// Split text into sentence pieces without dropping a single character; concatenating
/// the pieces yields the original text. Boundary punctuation (including bold runs like
/// `？！` or closing quotes after `。`) stays with the sentence it ends.
fn sentence_pieces(text: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut pieces = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        if !is_sentence_end(&chars, i) {
            i += 1;
            continue;
        }
        let mut j = i;
        while let Some((_, next)) = chars.get(j + 1) {
            if is_terminator(*next) || is_closing(*next) {
                j += 1;
            } else {
                break;
            }
        }
        let end = chars[j].0 + chars[j].1.len_utf8();
        if end > start {
            pieces.push(&text[start..end]);
        }
        start = end;
        i = j + 1;
    }
    if start < text.len() {
        pieces.push(&text[start..]);
    }
    pieces
}

/// Split one page's text into `/v2/generate` chunks: sentences are accumulated up to
/// roughly [`ZONOS_CHUNK_TARGET_CHARS`] characters, and a single sentence without any
/// sentence boundary is hard-split at a character boundary. The concatenation of the
/// returned chunks always equals `text` exactly (no dropped whitespace or punctuation).
pub fn split_text_chunks(text: &str) -> Vec<String> {
    if text.chars().count() <= ZONOS_CHUNK_TARGET_CHARS {
        return vec![text.to_string()];
    }
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_chars = 0usize;

    for piece in sentence_pieces(text) {
        let piece_chars = piece.chars().count();
        if piece.trim().is_empty() {
            // Inter-sentence whitespace/newlines stay attached to the surrounding text.
            current.push_str(piece);
            current_chars += piece_chars;
            continue;
        }
        if current.trim().is_empty() || current_chars + piece_chars <= ZONOS_CHUNK_TARGET_CHARS {
            current.push_str(piece);
            current_chars += piece_chars;
        } else {
            chunks.push(std::mem::take(&mut current));
            current.push_str(piece);
            current_chars = piece_chars;
        }
        // A sentence longer than the target has no usable boundary: hard-split it.
        while current_chars > ZONOS_CHUNK_TARGET_CHARS {
            let split_at = current
                .char_indices()
                .nth(ZONOS_CHUNK_TARGET_CHARS)
                .map(|(idx, _)| idx)
                .expect("char count exceeds the target");
            let rest = current.split_off(split_at);
            chunks.push(std::mem::take(&mut current));
            current = rest;
            current_chars = current.chars().count();
        }
    }
    if !current.is_empty() {
        if current.trim().is_empty() && !chunks.is_empty() {
            if let Some(last) = chunks.last_mut() {
                last.push_str(&current);
            }
        } else if !current.trim().is_empty() || chunks.is_empty() {
            chunks.push(current);
        }
    }
    if chunks.is_empty() {
        chunks.push(text.to_string());
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_stays_one_exact_chunk() {
        let text = "你好，世界。This is one short sentence.";
        assert_eq!(split_text_chunks(text), vec![text.to_string()]);
    }

    #[test]
    fn long_chinese_page_splits_on_sentence_boundaries_preserving_text() {
        let sentence = "这是用于测试切段的中文句子，字数刚好合适。";
        let text: String = (0..30).map(|_| sentence).collect();
        let chunks = split_text_chunks(&text);
        assert!(chunks.len() > 1, "a 30-sentence page must split");
        assert_eq!(chunks.concat(), text, "no character may be dropped");
        for chunk in &chunks {
            assert!(
                chunk.chars().count() <= ZONOS_CHUNK_TARGET_CHARS,
                "chunk too long: {} chars",
                chunk.chars().count()
            );
            assert!(
                chunk.ends_with('。'),
                "chunk must end on a sentence boundary: {chunk}"
            );
        }
        // ~600 chars / 250 target -> 3 chunks, not one per sentence
        assert!((2..=4).contains(&chunks.len()), "{} chunks", chunks.len());
    }

    #[test]
    fn long_english_page_splits_on_sentence_boundaries() {
        let sentence = "This is a plain English test sentence with enough words. ";
        let text = sentence.repeat(25);
        let chunks = split_text_chunks(&text);
        assert!(chunks.len() > 1);
        assert_eq!(chunks.concat(), text);
        for chunk in &chunks {
            assert!(chunk.chars().count() <= ZONOS_CHUNK_TARGET_CHARS + 1);
            assert!(chunk.trim_end().ends_with('.'), "bad boundary: {chunk}");
        }
    }

    #[test]
    fn single_overlong_sentence_is_hard_split_without_losing_chars() {
        let text = "中".repeat(601);
        let chunks = split_text_chunks(&text);
        assert_eq!(chunks.len(), 3, "601 chars / 250 target");
        assert_eq!(chunks[0].chars().count(), 250);
        assert_eq!(chunks[1].chars().count(), 250);
        assert_eq!(chunks[2].chars().count(), 101);
        assert_eq!(chunks.concat(), text);
    }

    #[test]
    fn trailing_whitespace_and_closing_quotes_stay_with_their_sentence() {
        let text = format!("“{}。” \n{}", "甲".repeat(240), "乙".repeat(20));
        let chunks = split_text_chunks(&text);
        assert_eq!(chunks.concat(), text);
        assert!(
            chunks[0].ends_with("。” \n"),
            "boundary punctuation + quotes + newline stay with the sentence: {:?}",
            chunks[0]
        );
    }
}
