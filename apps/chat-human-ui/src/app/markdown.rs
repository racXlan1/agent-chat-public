use egui::{
    text::{LayoutJob, TextFormat},
    FontFamily, FontId, Frame, Label, Margin, RichText, Stroke, Ui,
};
use pulldown_cmark::{CowStr, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use super::{repository::links, theme, workspace::timeline_label};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum BlockKind {
    #[default]
    Paragraph,
    Heading(HeadingLevel),
    Code,
    Rule,
}

struct Block<'a> {
    kind: BlockKind,
    list_depth: usize,
    quote_depth: usize,
    marker: Option<String>,
    spans: Vec<Span<'a>>,
}

struct Span<'a> {
    text: CowStr<'a>,
    strong: bool,
    emphasis: bool,
    code: bool,
    link: Option<CowStr<'a>>,
}

fn blocks(source: &str) -> Vec<Block<'_>> {
    let mut blocks = Vec::<Block>::new();
    let mut kind = BlockKind::Paragraph;
    let mut lists = Vec::<Option<u64>>::new();
    let mut marker = None;
    let mut quote_depth = 0;
    let mut emphasis = 0;
    let mut strong = 0;
    let mut link = None;
    let mut start_block = true;

    for event in Parser::new_ext(source, Options::ENABLE_TASKLISTS) {
        match event {
            Event::Start(Tag::Heading { level, .. }) => kind = BlockKind::Heading(level),
            Event::Start(Tag::CodeBlock(_)) => kind = BlockKind::Code,
            Event::End(TagEnd::Heading(_) | TagEnd::CodeBlock) => kind = BlockKind::Paragraph,
            Event::Start(Tag::BlockQuote) => quote_depth += 1,
            Event::End(TagEnd::BlockQuote) => quote_depth -= 1,
            Event::Start(Tag::List(first)) => lists.push(first),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                marker = Some(match lists.last_mut() {
                    Some(Some(next)) => {
                        let number = *next;
                        *next = number.saturating_add(1);
                        format!("{number}.")
                    }
                    _ => "•".to_owned(),
                });
            }
            Event::End(TagEnd::Item) => marker = None,
            Event::TaskListMarker(done) => marker = Some(if done { "[x]" } else { "[ ]" }.into()),
            Event::Start(Tag::Paragraph | Tag::HtmlBlock)
            | Event::End(TagEnd::Paragraph | TagEnd::HtmlBlock) => {}
            Event::Rule => blocks.push(Block {
                kind: BlockKind::Rule,
                list_depth: lists.len(),
                quote_depth,
                marker: marker.take(),
                spans: Vec::new(),
            }),
            Event::Start(Tag::Emphasis) => {
                emphasis += 1;
                continue;
            }
            Event::End(TagEnd::Emphasis) => {
                emphasis -= 1;
                continue;
            }
            Event::Start(Tag::Strong) => {
                strong += 1;
                continue;
            }
            Event::End(TagEnd::Strong) => {
                strong -= 1;
                continue;
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                link = url::Url::parse(&dest_url)
                    .ok()
                    .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
                    .map(|_| dest_url);
                continue;
            }
            Event::End(TagEnd::Link) => {
                link = None;
                continue;
            }
            event => {
                let (text, code) = match event {
                    Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                        (text, false)
                    }
                    Event::Code(text) => (text, true),
                    Event::SoftBreak | Event::HardBreak => (CowStr::Borrowed("\n"), false),
                    // Images contribute their alt text through child events. No external assets are loaded.
                    _ => continue,
                };
                if start_block {
                    blocks.push(Block {
                        kind,
                        list_depth: lists.len(),
                        quote_depth,
                        marker: marker.take(),
                        spans: Vec::new(),
                    });
                    start_block = false;
                }
                blocks.last_mut().unwrap().spans.push(Span {
                    text,
                    strong: strong > 0,
                    emphasis: emphasis > 0,
                    code,
                    link: link.clone(),
                });
                continue;
            }
        }
        start_block = true;
    }
    blocks
}

#[cfg(test)]
fn show(ui: &mut Ui, source: &str) {
    show_in_room(ui, source, None);
}

pub(super) fn show_in_room(ui: &mut Ui, source: &str, repo: Option<&str>) {
    let palette = theme::palette(ui.ctx());
    let bold_family = FontFamily::Name(crate::MARKDOWN_BOLD_FAMILY.into());
    let bold_family = ui
        .fonts(|fonts| fonts.families().contains(&bold_family))
        .then_some(bold_family);
    for block in blocks(source) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let indent = block.list_depth.saturating_sub(1) + block.quote_depth;
            ui.add_space((indent as f32 * 13.0).min(ui.available_width() * 0.25));
            if let Some(marker) = &block.marker {
                timeline_label::show(
                    ui,
                    Label::new(RichText::new(marker).size(13.5).color(palette.muted)),
                );
            } else if block.list_depth > 0 {
                ui.add_space(12.0);
            }
            let content = ui
                .vertical(|ui| match block.kind {
                    BlockKind::Rule => {
                        ui.separator();
                    }
                    BlockKind::Code => {
                        let text: String =
                            block.spans.iter().map(|span| span.text.as_ref()).collect();
                        Frame::NONE
                            .fill(palette.code_bg)
                            .inner_margin(Margin::same(6))
                            .show(ui, |ui| {
                                let text = text.strip_suffix('\n').unwrap_or(&text);
                                timeline_label::show(
                                    ui,
                                    Label::new(
                                        RichText::new(text).monospace().color(palette.code_text),
                                    )
                                    .wrap(),
                                );
                            });
                    }
                    _ => show_text(ui, &block, palette, bold_family.as_ref(), repo),
                })
                .response
                .rect;
            if block.quote_depth > 0 {
                ui.painter().vline(
                    content.left() - 5.0,
                    content.y_range(),
                    Stroke::new(2.0, palette.border_strong),
                );
            }
        });
    }
}

fn show_text(
    ui: &mut Ui,
    block: &Block<'_>,
    palette: theme::Palette,
    bold: Option<&FontFamily>,
    repo: Option<&str>,
) {
    // Keep inline formatting in one layout job, splitting only for clickable link widgets.
    let add_spans = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for group in block.spans.chunk_by(|a, b| a.link == b.link) {
            let mut job = LayoutJob::default();
            let mut refs = Vec::new();
            for span in group {
                let format = span_format(
                    span,
                    block.kind,
                    palette,
                    bold,
                    ui.visuals().strong_text_color(),
                );
                if span.code || span.link.is_some() {
                    job.append(&span.text, 0.0, format);
                } else {
                    links::append(
                        &mut job,
                        &mut refs,
                        &span.text,
                        format,
                        repo,
                        palette.accent,
                    );
                }
            }
            if let Some(url) = group[0].link.as_deref() {
                timeline_label::link(ui, job, url);
            } else {
                timeline_label::with_refs(ui, job, &refs);
            }
        }
    };
    if block.spans.iter().any(|span| span.link.is_some()) {
        ui.horizontal_wrapped(add_spans);
    } else {
        add_spans(ui);
    }
}

fn span_format(
    span: &Span<'_>,
    kind: BlockKind,
    palette: theme::Palette,
    bold: Option<&FontFamily>,
    strong_color: egui::Color32,
) -> TextFormat {
    let size = match kind {
        BlockKind::Heading(level) => [22.0, 19.0, 17.0, 15.5, 14.5, 13.5][level as usize - 1],
        _ => 13.5,
    };
    let mut format = TextFormat {
        font_id: FontId::proportional(size),
        color: palette.text,
        italics: span.emphasis,
        ..Default::default()
    };
    if span.strong || matches!(kind, BlockKind::Heading(_)) {
        if let Some(family) = bold {
            format.font_id.family = family.clone();
        } else {
            format.color = strong_color;
        }
        format.coords.push(b"wght", 700.0);
    }
    if span.code {
        format.font_id = FontId::monospace(size);
        format.background = palette.surface3;
        format.color = palette.code_text;
    }
    if span.link.is_some() {
        format.color = palette.accent_hover;
        format.underline = Stroke::new(1.0, format.color);
    }
    format
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_nested_blocks_and_inline_styles() {
        let parsed = blocks("## 结果\n\n> 3. ***通过***\n>    - `**原文**`\n> 4. 完成");
        assert_eq!(parsed[0].kind, BlockKind::Heading(HeadingLevel::H2));
        assert_eq!(parsed[1].marker.as_deref(), Some("3."));
        assert_eq!(parsed[1].quote_depth, 1);
        assert!(parsed[1].spans[0].strong && parsed[1].spans[0].emphasis);
        assert_eq!(parsed[2].list_depth, 2);
        assert!(parsed[2].spans[0].code);
        assert_eq!(parsed[2].spans[0].text.as_ref(), "**原文**");
        assert_eq!(parsed[3].marker.as_deref(), Some("4."));
    }

    #[test]
    fn only_web_links_are_interactive_and_code_stays_literal() {
        let parsed =
            blocks("[官网](https://example.org/a) [本机](file:///tmp/a)\n\n```rs\n**原样**\n```");
        let links: Vec<_> = parsed[0]
            .spans
            .iter()
            .filter_map(|s| s.link.as_deref())
            .collect();
        assert_eq!(links, ["https://example.org/a"]);
        assert!(parsed[0].spans.iter().any(|s| s.text.as_ref() == "本机"));
        assert_eq!(parsed[1].kind, BlockKind::Code);
        assert_eq!(parsed[1].spans[0].text.as_ref(), "**原样**\n");
    }

    #[test]
    fn wrapped_chinese_text_and_links_fit_and_only_open_after_a_click() {
        let ctx = egui::Context::default();
        let source = "> - **进度**这是一段需要自动换行的中文文本，用来检查窄窗口下段落的排版和链接。\n\n前言 [网站链接较长时最后一行也应该可以点开](https://example.org) [本机](file:///a)";
        let width = 145.0;
        let frame = |events| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 450.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| show(ui, source),
            )
        };
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            ctx.set_theme(theme);
            frame(vec![]);
            let output = frame(vec![]);
            let mut wrapped = false;
            let mut website = None;
            let mut local = None;
            for shape in &output.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
                    let rect = text.galley.rect.translate(text.pos.to_vec2());
                    assert!(rect.right() <= width + 1.0, "{rect:?} exceeds {width}");
                    let value = text.galley.text();
                    if value.contains("自动换行") {
                        wrapped = text.galley.rows.len() > 1;
                    } else if value.starts_with("网站") {
                        assert!(text.galley.rows.len() > 1);
                        let last = text.galley.rows.last().unwrap();
                        website =
                            Some(last.rect_without_leading_space().center() + text.pos.to_vec2());
                    } else if value.contains("本机") {
                        local = Some(
                            text.galley.rows[0].rect_without_leading_space().center()
                                + text.pos.to_vec2(),
                        );
                    }
                }
            }
            assert!(wrapped);
            assert!(output.platform_output.commands.is_empty());
            for (pos, expected) in [(local.unwrap(), false), (website.unwrap(), true)] {
                let pointer = |pressed| {
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            pressed,
                            button: egui::PointerButton::Primary,
                            modifiers: Default::default(),
                        },
                    ]
                };
                frame(pointer(true));
                let clicked = frame(pointer(false));
                let opened: Vec<_> = clicked
                    .platform_output
                    .commands
                    .iter()
                    .filter_map(|command| match command {
                        egui::OutputCommand::OpenUrl(url) => Some(url.url.as_str()),
                        _ => None,
                    })
                    .collect();
                if expected {
                    assert_eq!(opened, ["https://example.org"]);
                } else {
                    assert!(opened.is_empty(), "unexpected link at {pos:?}: {opened:?}");
                }
            }
        }
    }
}
