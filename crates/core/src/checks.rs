//! Markdown の対象外を元のバイト位置のまま飛ばす検査器。
use std::ops::Range;

use crate::check::{Builtin, Hit};
use crate::config::ChecksConfig;

pub(crate) fn run(check: &Builtin, text: &str, config: &ChecksConfig) -> Vec<Hit> {
    let prose = Prose::new(text);
    match check {
        Builtin::ArrowOnlyBullet => arrow_bullets(&prose),
        Builtin::SentenceLength { max } => check_sentences(&prose, *max, false),
        Builtin::CommaCount { max } => check_sentences(&prose, *max, true),
        Builtin::EnglishOutsideCode {
            allow,
            allow_acronyms,
        } => english(&prose, allow, &config.allow, *allow_acronyms),
    }
}

struct Prose<'a> {
    text: &'a str,
    ignored: Vec<bool>,
}

impl<'a> Prose<'a> {
    fn new(text: &'a str) -> Self {
        let mut prose = Self {
            text,
            ignored: vec![false; text.len()],
        };
        let mut fence = None;
        let mut offset = 0;
        let mut inline_start = 0;
        let mut paragraph = false;
        let mut list_indent = None;
        for line in text.split_inclusive('\n') {
            let end = offset + line.len();
            let unindented = line.trim_start_matches([' ', '\t']);
            let indent = line[..line.len() - unindented.len()]
                .bytes()
                .fold(0, |column, byte| {
                    if byte == b'\t' {
                        column + (4 - column % 4)
                    } else {
                        column + 1
                    }
                });
            let blank = unindented.trim().is_empty();
            let trimmed = line.trim_start_matches([' ', '\t', '>']);
            let bullet = bullet_body(trimmed);
            let in_list = list_indent.is_some_and(|minimum| indent >= minimum);
            let indented_code = indent >= 4 && !paragraph && !in_list;
            let block = non_paragraph_block(unindented);
            let body = bullet.unwrap_or(trimmed);
            let marker = body.as_bytes().first().copied();
            let width = body
                .bytes()
                .take_while(|byte| Some(*byte) == marker)
                .count();
            let starts_fence = (indent < 4 || in_list)
                && matches!(marker, Some(b'`' | b'~'))
                && width >= 3
                && (marker != Some(b'`') || !body[width..].contains('`'));
            if let Some((opening, minimum)) = fence {
                prose.ignored[offset..end].fill(true);
                if marker == Some(opening) && width >= minimum && body[width..].trim().is_empty() {
                    fence = None;
                }
                inline_start = end;
            } else if starts_fence || indented_code || blank {
                prose.ignore_inline(inline_start..offset);
                prose.ignored[offset..end].fill(true);
                paragraph = false;
                if starts_fence {
                    if !in_list {
                        list_indent = bullet.map(|body| indent + trimmed.len() - body.len());
                    }
                    fence = marker.map(|marker| (marker, width));
                }
                inline_start = end;
            } else {
                if !in_list {
                    list_indent = bullet
                        .filter(|_| !block)
                        .map(|body| indent + trimmed.len() - body.len());
                }
                paragraph = !block;
            }
            offset = end;
        }
        prose.ignore_inline(inline_start..text.len());
        prose.ignore_link_destinations();
        prose.ignore_paths();
        prose
    }

    fn ignore_link_destinations(&mut self) {
        let mut brackets = 0_usize;
        let mut skip_to = 0;
        for (index, ch) in self.text.char_indices() {
            if index < skip_to || self.ignored[index] {
                continue;
            }
            match ch {
                '\\' => {
                    if let Some(next) = self.text[index + 1..].chars().next()
                        && next.is_ascii_punctuation()
                    {
                        skip_to = index + 1 + next.len_utf8();
                    }
                }
                '[' => brackets += 1,
                ']' if brackets > 0 => {
                    brackets -= 1;
                    let start = index + 1;
                    if let Some(length) = link_destination_len(&self.text[start..]) {
                        skip_to = start + length;
                        self.ignored[start..skip_to].fill(true);
                    }
                }
                '\n' if self.text[index + 1..].starts_with('\n') => brackets = 0,
                _ => {}
            }
        }
    }

    fn ignore_inline(&mut self, range: Range<usize>) {
        let mut rest = &self.text[range.clone()];
        let mut offset = range.start;
        while let Some(index) = rest.find('`') {
            rest = &rest[index..];
            offset += index;
            let width = rest.bytes().take_while(|byte| *byte == b'`').count();
            if self.text[..offset]
                .bytes()
                .rev()
                .take_while(|byte| *byte == b'\\')
                .count()
                % 2
                == 0
                && let Some(end) = closing_ticks(&rest[width..], width)
            {
                let length = width + end;
                self.ignored[offset..offset + length].fill(true);
                rest = &rest[length..];
                offset += length;
            } else {
                rest = &rest[width..];
                offset += width;
            }
        }
    }

    fn ignore_paths(&mut self) {
        let mut starts_word = true;
        let mut skip_to = 0;
        for (index, ch) in self.text.char_indices() {
            if index < skip_to || self.ignored[index] {
                starts_word = true;
                continue;
            }
            let rest = &self.text[index..];
            if starts_word
                && [
                    "/", "./", "../", "file://", "https://", "http://", "ftp://", "www.",
                ]
                .iter()
                .any(|prefix| {
                    rest.get(..prefix.len())
                        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
                })
            {
                let length = rest
                    .char_indices()
                    .find(|(offset, ch)| {
                        *offset > 0
                            && (!ch.is_ascii()
                                || word_separator(*ch)
                                || self.ignored[index + offset])
                    })
                    .map_or(rest.len(), |(end, _)| end);
                skip_to = index + length;
                self.ignored[index..skip_to].fill(true);
                starts_word = true;
                continue;
            }
            starts_word = !ch.is_ascii() || word_separator(ch);
        }
    }

    fn visible(&self, range: Range<usize>) -> impl Iterator<Item = (usize, char)> + '_ {
        let start = range.start;
        self.text[range]
            .char_indices()
            .filter_map(move |(offset, ch)| {
                let index = start + offset;
                (!self.ignored[index]).then_some((index, ch))
            })
    }
}

fn non_paragraph_block(line: &str) -> bool {
    let trimmed = line.trim_end();
    if trimmed.starts_with('>')
        || trimmed.trim_start_matches('#').starts_with(' ')
        || (!trimmed.is_empty() && trimmed.bytes().all(|byte| byte == b'='))
    {
        return true;
    }
    for marker in ['-', '*', '_'] {
        if trimmed
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .all(|ch| ch == marker)
            && trimmed.matches(marker).count() >= 3
        {
            return true;
        }
    }
    false
}

fn link_destination_len(text: &str) -> Option<usize> {
    let rest = text.strip_prefix('(')?;
    let mut depth = 1;
    let mut escaped = false;
    for (index, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index + 2);
                }
            }
            '\n' => break,
            _ => {}
        }
    }
    None
}

fn closing_ticks(mut rest: &str, width: usize) -> Option<usize> {
    let mut offset = 0;
    while let Some(index) = rest.find('`') {
        rest = &rest[index..];
        let length = rest.bytes().take_while(|byte| *byte == b'`').count();
        offset += index + length;
        if length == width {
            return Some(offset);
        }
        rest = &rest[length..];
    }
    None
}

fn word_separator(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '`' | '('
                | ')'
                | '['
                | ']'
                | '<'
                | '>'
                | '"'
                | '\''
                | '（'
                | '）'
                | '【'
                | '】'
                | '「'
                | '」'
                | '『'
                | '』'
                | '、'
                | '。'
                | '！'
                | '？'
                | '・'
                | '：'
        )
}

fn bullet_body(trimmed: &str) -> Option<&str> {
    let body = match trimmed.as_bytes().first()? {
        b'-' | b'+' | b'*' => &trimmed[1..],
        b'0'..=b'9' => {
            let length = trimmed.bytes().take_while(u8::is_ascii_digit).count();
            match trimmed.as_bytes().get(length)? {
                b'.' | b')' => &trimmed[length + 1..],
                _ => return None,
            }
        }
        _ => return None,
    };
    body.starts_with(char::is_whitespace)
        .then(|| body.trim_start())
}

fn arrow_bullets(prose: &Prose<'_>) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut offset = 0;
    for line in prose.text.split_inclusive('\n') {
        let end = offset + line.len();
        if let Some(body) = bullet_body(line.trim_start_matches([' ', '\t', '>'])) {
            let start = end - body.len();
            let visible: String = body
                .char_indices()
                .map(|(index, ch)| {
                    if prose.ignored[start + index] {
                        '\0'
                    } else {
                        ch
                    }
                })
                .collect();
            if let Some((before, after)) = visible
                .split_once(['→', '⇒'])
                .or_else(|| visible.split_once("->"))
                && !visible.contains(['。', '、', '？', '！', '?', '!'])
                && [before, after].iter().all(|part| {
                    let length = part
                        .trim_matches(|ch: char| ch.is_whitespace() || ch == '\0')
                        .chars()
                        .filter(|ch| *ch != '\0')
                        .count();
                    (1..=40).contains(&length)
                })
                && let Some((first, _)) = prose
                    .visible(start..end)
                    .find(|(_, ch)| !ch.is_whitespace())
                && let Some((last, ch)) = prose
                    .visible(first..end)
                    .filter(|(_, ch)| !ch.is_whitespace())
                    .last()
            {
                hits.push(Hit {
                    start: first,
                    end: last + ch.len_utf8(),
                    message: "箇条書きの項目が矢印でつないだ断片です".into(),
                });
            }
        }
        offset = end;
    }
    hits
}

fn check_sentences(prose: &Prose<'_>, max: usize, commas_only: bool) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut span = None::<Range<usize>>;
    let mut count = 0;
    let mut whitespace = 0;
    let mut finish = |span: &mut Option<Range<usize>>, count: &mut usize| {
        if let Some(range) = span.take()
            && *count > max
        {
            let unit = if commas_only { "読点" } else { "字数" };
            hits.push(Hit {
                start: range.start,
                end: range.end,
                message: format!("一文の{unit}が上限を超えています（{} / {max}）", *count),
            });
        }
        *count = 0;
    };
    let mut offset = 0;
    for line in prose.text.split_inclusive('\n') {
        let end = offset + line.len();
        let trimmed = line.trim_start();
        let bullet = bullet_body(trimmed);
        let heading = trimmed
            .strip_prefix('#')
            .is_some_and(|tail| tail.trim_start_matches('#').starts_with(' '));
        if trimmed.is_empty()
            || bullet.is_some()
            || heading
            || prose.ignored[offset..end].iter().all(|ignored| *ignored)
        {
            finish(&mut span, &mut count);
            whitespace = 0;
        }
        if !heading {
            let start = bullet.map_or(offset, |body| end - body.len());
            for (index, ch) in prose.visible(start..end) {
                if ch.is_whitespace() {
                    whitespace += usize::from(span.is_some());
                    continue;
                }
                span.get_or_insert(index..index).end = index + ch.len_utf8();
                count += if commas_only {
                    usize::from(ch == '、')
                } else {
                    whitespace + 1
                };
                whitespace = 0;
                if matches!(ch, '。' | '？' | '！') {
                    finish(&mut span, &mut count);
                }
            }
        }
        offset = end;
    }
    finish(&mut span, &mut count);
    hits
}

fn english(
    prose: &Prose<'_>,
    allow: &[String],
    global: &[String],
    allow_acronyms: bool,
) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut start = None;
    let bytes = prose.text.as_bytes();
    for index in 0..=bytes.len() {
        let byte = bytes.get(index).copied().unwrap_or_default();
        let joined = matches!(byte, b'-' | b'_')
            && start.is_some()
            && bytes.get(index + 1).is_some_and(u8::is_ascii_alphabetic)
            && !prose.ignored[index + 1];
        if (byte.is_ascii_alphabetic() || joined) && !prose.ignored[index] {
            start.get_or_insert(index);
        } else if let Some(start) = start.take() {
            let word = &prose.text[start..index];
            if word.split(['-', '_']).any(|part| part.len() >= 3)
                && !(allow_acronyms
                    && (2..=4).contains(&word.len())
                    && word.bytes().all(|byte| byte.is_ascii_uppercase()))
                && !allow.iter().chain(global).any(|allowed| allowed == word)
            {
                hits.push(Hit {
                    start,
                    end: index,
                    message: format!("コードの外に英単語「{word}」があります"),
                });
            }
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn excerpts<'a>(check: Builtin, text: &'a str) -> Vec<&'a str> {
        run(&check, text, &ChecksConfig::default())
            .into_iter()
            .map(|hit| &text[hit.start..hit.end])
            .collect()
    }

    #[test]
    fn arrow_bullets_ignore_code_and_non_bullets() {
        let text = "語 → 語\n- 日付 → 値\n1. 開始 -> 終了\n+ 入力 ⇒ 出力\n- 値 → 計算 → 結果\n- 日付 → 値にします。\n- `a -> b`\n~~~\n- 無視 → 無視\n~~~\n- /x->y\n";
        assert_eq!(
            excerpts(Builtin::ArrowOnlyBullet, text),
            [
                "日付 → 値",
                "開始 -> 終了",
                "入力 ⇒ 出力",
                "値 → 計算 → 結果"
            ]
        );
    }

    #[test]
    fn sentence_length_counts_visible_characters_at_original_offsets() {
        let text = "```md\n長い長い文。\n```\n短い。いろ`hidden`はに。次！\n";
        assert_eq!(
            excerpts(Builtin::SentenceLength { max: 4 }, text),
            ["いろ`hidden`はに。"]
        );
        assert_eq!(
            excerpts(Builtin::SentenceLength { max: 3 }, "  値 形式。  "),
            ["値 形式。"]
        );
    }

    #[test]
    fn commas_reset_at_sentence_boundaries_and_skip_code() {
        let text = "短い、文。\n\n    無視、無視、無視。\n値、`無視、、`形式、規則？少ない、文。";
        assert_eq!(
            excerpts(Builtin::CommaCount { max: 1 }, text),
            ["値、`無視、、`形式、規則？"]
        );
    }

    #[test]
    fn skips_adjacent_paths_and_link_destinations_without_skipping_labels() {
        let text = "先はhttps://example.test/pathです。参照./guide.mdと../tools/example、次はfile:///example-appです。詳しくは[手順](docs/guide.md)か[Guide](docs/guide(v2).md)を参照し、outside と書きます。";
        assert_eq!(
            excerpts(
                Builtin::EnglishOutsideCode {
                    allow: vec![],
                    allow_acronyms: false
                },
                text
            ),
            ["Guide", "outside"]
        );
    }

    #[test]
    fn an_indented_line_continues_a_paragraph_or_list_but_can_start_a_code_block_after_a_break() {
        let text = "説明\n    paragraphWord\n\n- 項目\n    - nestedWord\n\n    listWord\n\n# 見出し\n    hiddenHeading\n\n説明\n\n    hiddenBlank\n続き visibleWord\n\n- - -\n    hiddenAfterBreak";
        assert_eq!(
            excerpts(
                Builtin::EnglishOutsideCode {
                    allow: vec![],
                    allow_acronyms: false
                },
                text
            ),
            ["paragraphWord", "nestedWord", "listWord", "visibleWord"]
        );
        assert_eq!(
            excerpts(
                Builtin::ArrowOnlyBullet,
                "- 項目\n    - 日付 → 値\n\n# 見出し\n    - 無視 → 無視"
            ),
            ["日付 → 値"]
        );
    }

    #[test]
    fn english_skips_paths_code_and_configured_words_and_keeps_byte_spans() {
        let text = "カタカナ `parseDate` HTTPS://example.test/path、 /example-app ./parse-date file:///example\n```\nignoreThis\n```\n日本語 parse_date parseDate parse-date API HTTP allowThis globalWord five";
        let check = Builtin::EnglishOutsideCode {
            allow: vec!["allowThis".into()],
            allow_acronyms: true,
        };
        let hits = run(
            &check,
            text,
            &ChecksConfig {
                allow: vec!["globalWord".into()],
            },
        );
        let excerpts: Vec<_> = hits.iter().map(|hit| &text[hit.start..hit.end]).collect();
        assert_eq!(excerpts, ["parse_date", "parseDate", "parse-date", "five"]);
        assert_eq!(hits[0].start, text.find("parse_date").unwrap());
        assert_eq!(
            self::excerpts(
                Builtin::EnglishOutsideCode {
                    allow: vec![],
                    allow_acronyms: false
                },
                "API"
            ),
            ["API"]
        );
    }
}
