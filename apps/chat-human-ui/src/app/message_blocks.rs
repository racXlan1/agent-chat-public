#[derive(Debug, PartialEq, Eq)]
pub(super) enum MessageBlock<'a> {
    Text(&'a str),
    Markdown(&'a str),
    Code { language: &'a str, source: &'a str },
}

pub(super) fn parse(mut remaining: &str) -> impl Iterator<Item = MessageBlock<'_>> {
    let mut pending = None;
    std::iter::from_fn(move || {
        if let Some(block) = pending.take() {
            return Some(block);
        }
        if remaining.is_empty() {
            return None;
        }
        let Some((prefix, block, suffix)) = first_fenced_block(remaining) else {
            return Some(MessageBlock::Text(std::mem::take(&mut remaining)));
        };
        remaining = suffix;
        if prefix.is_empty() {
            Some(block)
        } else {
            pending = Some(block);
            Some(MessageBlock::Text(prefix))
        }
    })
}

fn first_fenced_block(input: &str) -> Option<(&str, MessageBlock<'_>, &str)> {
    let mut offset = 0;
    for line in input.split_inclusive('\n') {
        let opening_start = offset;
        offset += line.len();
        let Some((opening_width, language)) = fence(line) else {
            continue;
        };
        if language.contains('`') {
            continue;
        }
        let body_start = offset;
        for line in input[body_start..].split_inclusive('\n') {
            let closing_start = offset;
            offset += line.len();
            if matches!(fence(line), Some((width, "")) if width >= opening_width) {
                let body = &input[body_start..closing_start];
                // Remove only the line ending before the closing fence.
                let source = body
                    .strip_suffix("\r\n")
                    .or_else(|| body.strip_suffix('\n'))
                    .unwrap_or(body);
                let block = if language.eq_ignore_ascii_case("markdown") {
                    MessageBlock::Markdown(source)
                } else {
                    MessageBlock::Code { language, source }
                };
                return Some((&input[..opening_start], block, &input[offset..]));
            }
        }
        // An unfinished fence remains visible, including its opening line.
        return None;
    }
    None
}

fn fence(line: &str) -> Option<(usize, &str)> {
    let start = line.trim_start_matches(' ');
    if line.len() - start.len() > 3 {
        return None;
    }
    let width = start.bytes().take_while(|&b| b == b'`').count();
    (width >= 3).then(|| (width, start[width..].trim()))
}

#[cfg(test)]
mod tests {
    use super::{parse, MessageBlock::*};

    #[test]
    fn mixes_text_markdown_and_adjacent_code_without_changing_payloads() {
        let content = "说明 **原文**\r\n```MARKDOWN  \r\n# 结果\r\n- 一\r\n\r\n```\r\n```rust\nfn main() {}  \n```\n结束。";
        assert_eq!(
            parse(content).collect::<Vec<_>>(),
            [
                Text("说明 **原文**\r\n"),
                Markdown("# 结果\r\n- 一\r\n"),
                Code {
                    language: "rust",
                    source: "fn main() {}  "
                },
                Text("结束。")
            ]
        );
    }

    #[test]
    fn longer_markdown_fence_can_contain_marked_code_examples() {
        let source = "   ````markdown\n```rust\nlet x = 1;\n```\n## 标题\n   ````";
        assert_eq!(
            parse(source).collect::<Vec<_>>(),
            [Markdown("```rust\nlet x = 1;\n```\n## 标题")]
        );
    }

    #[test]
    fn plain_text_and_unfinished_or_inline_fences_stay_literal() {
        for source in [
            "# **标题**\n*原样显示*",
            "行内 ```markdown\n仍是普通文字\n这是 ``` 结尾。",
            "开头\n````markdown\n正文\n```",
            "    ```markdown\n    代码\n    ```",
            "```markdown`example`\nhello\n```",
        ] {
            assert_eq!(parse(source).collect::<Vec<_>>(), [Text(source)]);
        }
        assert_eq!(parse("").next(), None);
    }

    #[test]
    fn only_the_markdown_label_enables_formatting() {
        let source = "```\n**text**\n```\n```markdown-extra\n## x\n```\n```markdown\n```";
        assert_eq!(
            parse(source).collect::<Vec<_>>(),
            [
                Code {
                    language: "",
                    source: "**text**"
                },
                Code {
                    language: "markdown-extra",
                    source: "## x"
                },
                Markdown(""),
            ]
        );
    }
}
