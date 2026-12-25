use chat_protocol::normalize_github_repo;
use egui::{
    text::{LayoutJob, TextFormat},
    Color32, Context, Galley, Id, Pos2, Response,
};
use std::ops::Range;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::app) struct Reference {
    pub repo: String,
    pub number: u64,
}

pub(in crate::app) type Span = (Range<usize>, Reference);

fn number(text: &str) -> Option<(u64, usize)> {
    let len = text.bytes().take_while(u8::is_ascii_digit).count();
    if text[len..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let n = text[..len].parse().ok()?;
    (n > 0).then_some((n, len))
}

fn parse_url(text: &str) -> Option<(Reference, usize)> {
    const HOST: &str = "https://github.com/";
    if !text.get(..HOST.len())?.eq_ignore_ascii_case(HOST) {
        return None;
    }
    let mut parts = text[HOST.len()..].splitn(4, '/');
    let owner = parts.next()?;
    let name = parts.next()?;
    if !matches!(parts.next()?, "issues" | "pull") {
        return None;
    }
    let digits = parts.next()?;
    let (number, len) = number(digits)?;
    let repo = normalize_github_repo(&format!("{owner}/{name}")).ok()?;
    Some((Reference { repo, number }, text.len() - digits.len() + len))
}

pub(in crate::app) fn from_url(url: &str) -> Option<Reference> {
    parse_url(url).map(|(target, _)| target)
}

// Preserve the original text and byte offsets so selecting a reference copies its exact source.
pub(in crate::app) fn append(
    job: &mut LayoutJob,
    links: &mut Vec<Span>,
    text: &str,
    format: TextFormat,
    bound: Option<&str>,
    accent: Color32,
) {
    let mut start = 0;
    for (at, ch) in text.char_indices() {
        if at < start || !matches!(ch, '#' | 'h' | 'H') {
            continue;
        }
        if text[..at]
            .chars()
            .next_back()
            .is_some_and(|p| p.is_ascii_alphanumeric() || matches!(p, '_' | '/' | '#'))
        {
            continue;
        }
        let parsed = if ch == '#' {
            bound.and_then(|repo| {
                number(&text[at + 1..]).map(|(number, len)| {
                    (
                        Reference {
                            repo: repo.to_owned(),
                            number,
                        },
                        len + 1,
                    )
                })
            })
        } else {
            parse_url(&text[at..])
        };
        if let Some((target, len)) = parsed {
            job.append(&text[start..at], 0., format.clone());
            let begin = job.text.len();
            job.append(
                &text[at..at + len],
                0.,
                TextFormat {
                    color: accent,
                    ..format.clone()
                },
            );
            links.push((begin..job.text.len(), target));
            start = at + len;
        }
    }
    job.append(&text[start..], 0., format);
}

pub(in crate::app) fn hit(response: &Response, pos: Pos2, galley: &Galley, links: &[Span]) -> bool {
    if links.is_empty() || !response.contains_pointer() {
        return false;
    }
    let Some(pointer) = response.ctx.pointer_interact_pos() else {
        return false;
    };
    let mut index = 0;
    for row in &galley.rows {
        let point = (pointer - pos - row.pos.to_vec2()).to_pos2();
        if let Some(i) = row
            .glyphs
            .iter()
            .position(|g| g.logical_rect().contains(point))
        {
            if let Some((byte, _)) = galley.text().char_indices().nth(index + i) {
                if let Some((_, target)) = links.iter().find(|(r, _)| r.contains(&byte)) {
                    if response.clicked() {
                        target.open(&response.ctx);
                    }
                    return true;
                }
            }
            return false;
        }
        index += row.char_count_including_newline().0;
    }
    false
}

impl Reference {
    pub(in crate::app) fn open(&self, ctx: &Context) {
        ctx.data_mut(|d| d.insert_temp(Id::new("github_open_item"), self.clone()));
    }

    pub(in crate::app) fn take(ctx: &Context) -> Option<Self> {
        ctx.data_mut(|d| d.remove_temp(Id::new("github_open_item")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refs_use_the_original_repo_and_preserve_chinese_and_urls() {
        let text = "中文#7，见 https://github.com/B/c/pull/22。 #0 a#9 #6foo";
        let mut job = LayoutJob::default();
        let mut spans = Vec::new();
        append(
            &mut job,
            &mut spans,
            text,
            TextFormat::default(),
            Some("X/y"),
            Color32::BLUE,
        );
        assert_eq!(job.text, text);
        assert_eq!(spans.len(), 2);
        assert_eq!(&job.text[spans[0].0.clone()], "#7");
        assert_eq!(spans[0].1.repo, "X/y");
        assert_eq!(spans[1].1.repo, "B/c");
        assert_eq!(spans[1].1.number, 22);
        assert!(from_url("https://github.com.example.com/x/y/issues/4").is_none());
        assert!(from_url("https://github.com/x/y/issues/4#issuecomment-9").is_some());
        spans.clear();
        append(
            &mut job,
            &mut spans,
            "#7",
            TextFormat::default(),
            None,
            Color32::BLUE,
        );
        assert!(spans.is_empty());
    }
}
