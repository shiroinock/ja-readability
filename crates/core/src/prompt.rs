//! 直し案のプロンプト(設計書 5.3)。

use std::fmt::Write;

use crate::backend::RewriteRequest;
use crate::finding::Comment;

pub(crate) struct Prompt {
    pub text: String,
    markers: Vec<String>,
}

impl Prompt {
    pub fn build(req: &RewriteRequest, conversation_fallback: Option<&str>) -> Self {
        let (target, markers) = marked_text(&req.text, &req.comments);
        let mut text = String::from("次の応答を、読み手のために直す。\n");
        if let Some(history) = conversation_fallback {
            text.push_str("元の会話を分岐できないため、渡された記録を根拠にする。\n");
            let _ = writeln!(text, "<conversation_fallback>");
            if !history.is_empty() {
                let _ = writeln!(text, "<turns>\n{}\n</turns>", escape(history));
            }
            let _ = writeln!(text, "<original>\n{}\n</original>", escape(&req.original));
            text.push_str("</conversation_fallback>\n");
        }
        let uuid = escape_attr(req.message_uuid.as_deref().unwrap_or_default());
        let _ = writeln!(
            text,
            "<target uuid=\"{uuid}\">\n{}\n</target>",
            escape(&target)
        );
        write_comments(&mut text, &req.comments);
        if !req.previous_rounds.is_empty() {
            text.push_str("<previous_rounds>\n");
            for round in &req.previous_rounds {
                let _ = writeln!(
                    text,
                    "<round n=\"{}\">\n<text>\n{}\n</text>",
                    round.n,
                    escape(&round.text),
                );
                write_comments(&mut text, &round.comments);
                let answers =
                    serde_json::to_string(&round.answers).expect("答えは JSON に変換できる");
                let _ = writeln!(text, "<answers>\n{}\n</answers>", escape(&answers));
                text.push_str("</round>\n");
            }
            text.push_str("</previous_rounds>\n");
        }
        if let Some(rules) = &req.rules {
            let _ = writeln!(text, "<rules>\n{}\n</rules>", escape(rules));
        }
        text.push_str(
            "\n決まり\n\
             1. コメントごとに、元の会話で実際に起きたこと・読んだもの・決めたことから、足りない情報を補う。\n\
             2. 元の会話に無い事実は作らない。見つからなければ本文に 〔要確認:何が要るか〕 と書き、答えの status を unknown にする。\n\
             3. コメントの無い部分は、意味を変えない。ルールに合わせた小さな直しはしてよい(changes に書く)。\n\
             4. 応答の形(見出し・箇条書き・コードブロック)は保つ。タグ内の文字参照は元の文字として読み、範囲の印は返す本文から除く。\n\
             5. ファイルは読み直してよいが、書き換えない。\n\
             6. answers にはコメントの id と答えを入れる。情報を補ったときは filled、直さなかったときは declined とし、理由を reply に書く。\n",
        );
        Self { text, markers }
    }

    pub fn remove_markers(&self, text: &mut String) -> bool {
        let mut removed = false;
        for marker in &self.markers {
            if text.contains(marker) {
                *text = text.replace(marker, "");
                removed = true;
            }
        }
        removed
    }
}

fn write_comments(text: &mut String, comments: &[Comment]) {
    text.push_str("<comments>\n");
    for comment in comments {
        let _ = writeln!(
            text,
            "<comment id=\"{}\" quote=\"{}\">{}</comment>",
            escape_attr(&comment.id),
            escape_attr(&comment.quote.exact),
            escape(&comment.body)
        );
    }
    text.push_str("</comments>\n");
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(crate) fn escape_attr(text: &str) -> String {
    escape(text).replace('"', "&quot;")
}

fn marked_text(text: &str, comments: &[Comment]) -> (String, Vec<String>) {
    let mut open = "⟦".to_string();
    let mut close = "⟧".to_string();
    while text.contains(&open) || text.contains(&close) {
        open.push('⟦');
        close.push('⟧');
    }
    let mut markers = Vec::new();
    let mut inserts = Vec::new();
    for (index, comment) in comments.iter().enumerate() {
        let Some((start, end)) = comment_range(text, comment) else {
            continue;
        };
        inserts.push((start, true, usize::MAX - end, index, markers.len()));
        markers.push(format!("{open}{}{close}", comment.id));
        inserts.push((
            end,
            false,
            usize::MAX - start,
            usize::MAX - index,
            markers.len(),
        ));
        markers.push(format!("{open}/{}{close}", comment.id));
    }
    // 同じ位置では閉じる印を先に置く。端が重なる範囲では内側を先に閉じる。
    inserts.sort_unstable();
    let mut marked = String::new();
    let mut offset = 0;
    for (position, _, _, _, marker) in inserts {
        marked.push_str(&text[offset..position]);
        marked.push_str(&markers[marker]);
        offset = position;
    }
    marked.push_str(&text[offset..]);
    (marked, markers)
}

fn comment_range(text: &str, comment: &Comment) -> Option<(usize, usize)> {
    let exact = comment.quote.exact.as_str();
    if exact.is_empty() {
        return None;
    }
    let start = comment.range.start;
    let end = comment.range.end;
    if text.get(start..end) == Some(exact) {
        return Some((start, end));
    }
    let mut best = None;
    let mut tied = false;
    // 引用が繰り返されるときは前後の文で絞る。同点なら本文には印を付けない。
    for (start, _) in text
        .char_indices()
        .filter(|&(i, _)| text[i..].starts_with(exact))
    {
        let end = start + exact.len();
        let score = usize::from(
            !comment.quote.prefix.is_empty() && text[..start].ends_with(&comment.quote.prefix),
        ) + usize::from(
            !comment.quote.suffix.is_empty() && text[end..].starts_with(&comment.quote.suffix),
        );
        match best {
            Some((best_score, _, _)) if best_score > score => {}
            Some((best_score, _, _)) if best_score == score => tied = true,
            _ => {
                best = Some((score, start, end));
                tied = false;
            }
        }
    }
    best.filter(|_| !tied).map(|(_, start, end)| (start, end))
}
