//! A reply's Markdown, drawn as the Python page draws it (web/app.css `.say`): 14-point text with a line height
//! of 1.68, code in a sentence on a tint, code blocks in a frame with the language and a copy button, tables with a
//! line under each row. `parse` turns the text into blocks; `show` draws them.

use super::icons;
use super::theme::{self, Palette};
use eframe::egui;
use egui::text::{LayoutJob, TextFormat};
use egui::{Align, CornerRadius, FontId, Frame, Margin, Sense, Stroke, Ui};
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Style {
    pub strong: bool,
    pub emphasis: bool,
    pub strike: bool,
    pub code: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub text: String,
    pub style: Style,
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// A task list's box: Some(true) when ticked.
    pub checked: Option<bool>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Paragraph(Vec<Span>),
    Heading(u8, Vec<Span>),
    Code { lang: String, text: String },
    List { start: Option<u64>, items: Vec<Item> },
    Quote(Vec<Block>),
    Table { head: Vec<Vec<Span>>, rows: Vec<Vec<Vec<Span>>> },
    Rule,
}

enum Container {
    Blocks(Vec<Block>),
    Item(Option<bool>, Vec<Block>),
    List(Option<u64>, Vec<Item>),
}

/// A table being read: its head cells, its rows, and the row being read.
type TableParts = (Vec<Vec<Span>>, Vec<Vec<Vec<Span>>>, Vec<Vec<Span>>);

#[derive(Default)]
struct Builder {
    stack: Vec<Container>,
    spans: Option<Vec<Span>>,
    heading: Option<u8>,
    code: Option<(String, String)>,
    style: Style,
    link: Option<String>,
    table: Option<TableParts>,
}

impl Builder {
    fn push(&mut self, block: Block) {
        match self.stack.last_mut() {
            Some(Container::Blocks(b)) | Some(Container::Item(_, b)) => b.push(block),
            _ => {}
        }
    }

    /// A tight list item has its text without a paragraph around it: that text becomes one before a block.
    fn flush(&mut self) {
        if self.heading.is_none() && self.table.is_none() {
            if let Some(spans) = self.spans.take() {
                if !spans.is_empty() {
                    self.push(Block::Paragraph(spans));
                }
            }
        }
    }

    fn text(&mut self, text: &str, code: bool) {
        let style = Style { code, ..self.style };
        let spans = self.spans.get_or_insert_with(Vec::new);
        match spans.last_mut() {
            Some(last) if last.style == style && last.link == self.link => last.text.push_str(text),
            _ => spans.push(Span { text: text.to_string(), style, link: self.link.clone() }),
        }
    }

    fn event(&mut self, ev: Event) {
        if let Some((_, code)) = &mut self.code {
            match ev {
                Event::Text(t) => code.push_str(&t),
                Event::End(TagEnd::CodeBlock) => {
                    let (lang, mut text) = self.code.take().unwrap();
                    if text.ends_with('\n') {
                        text.pop();
                    }
                    self.push(Block::Code { lang, text });
                }
                _ => {}
            }
            return;
        }
        match ev {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {
                    self.flush();
                    self.spans = Some(vec![]);
                }
                Tag::Heading { level, .. } => {
                    self.flush();
                    let n = match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        HeadingLevel::H3 => 3,
                        _ => 4,
                    };
                    self.heading = Some(n);
                    self.spans = Some(vec![]);
                }
                Tag::CodeBlock(kind) => {
                    self.flush();
                    let lang = match kind {
                        CodeBlockKind::Fenced(l) => l.split_whitespace().next().unwrap_or("").to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    self.code = Some((lang, String::new()));
                }
                Tag::List(start) => {
                    self.flush();
                    self.stack.push(Container::List(start, vec![]));
                }
                Tag::Item => self.stack.push(Container::Item(None, vec![])),
                Tag::BlockQuote(_) => {
                    self.flush();
                    self.stack.push(Container::Blocks(vec![]));
                }
                Tag::Table(_) => {
                    self.flush();
                    self.table = Some((vec![], vec![], vec![]));
                }
                Tag::TableCell => self.spans = Some(vec![]),
                Tag::Strong => self.style.strong = true,
                Tag::Emphasis => self.style.emphasis = true,
                Tag::Strikethrough => self.style.strike = true,
                Tag::Link { dest_url, .. } => self.link = Some(dest_url.to_string()),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => self.flush(),
                TagEnd::Heading(_) => {
                    let spans = self.spans.take().unwrap_or_default();
                    let level = self.heading.take().unwrap_or(4);
                    self.push(Block::Heading(level, spans));
                }
                TagEnd::Item => {
                    self.flush();
                    if let Some(Container::Item(checked, blocks)) = self.stack.pop() {
                        if let Some(Container::List(_, items)) = self.stack.last_mut() {
                            items.push(Item { checked, blocks });
                        }
                    }
                }
                TagEnd::List(_) => {
                    if let Some(Container::List(start, items)) = self.stack.pop() {
                        self.push(Block::List { start, items });
                    }
                }
                TagEnd::BlockQuote(_) => {
                    self.flush();
                    if let Some(Container::Blocks(blocks)) = self.stack.pop() {
                        self.push(Block::Quote(blocks));
                    }
                }
                TagEnd::TableCell => {
                    let cell = self.spans.take().unwrap_or_default();
                    if let Some((_, _, row)) = &mut self.table {
                        row.push(cell);
                    }
                }
                TagEnd::TableHead => {
                    if let Some((head, _, row)) = &mut self.table {
                        *head = std::mem::take(row);
                    }
                }
                TagEnd::TableRow => {
                    if let Some((_, rows, row)) = &mut self.table {
                        rows.push(std::mem::take(row));
                    }
                }
                TagEnd::Table => {
                    if let Some((head, rows, _)) = self.table.take() {
                        self.push(Block::Table { head, rows });
                    }
                }
                TagEnd::Strong => self.style.strong = false,
                TagEnd::Emphasis => self.style.emphasis = false,
                TagEnd::Strikethrough => self.style.strike = false,
                TagEnd::Link => self.link = None,
                _ => {}
            },
            Event::Text(t) | Event::Html(t) | Event::InlineHtml(t) => self.text(&t, false),
            Event::Code(t) => self.text(&t, true),
            Event::SoftBreak => self.text(" ", false),
            Event::HardBreak => self.text("\n", false),
            Event::Rule => {
                self.flush();
                self.push(Block::Rule);
            }
            Event::TaskListMarker(on) => {
                if let Some(Container::Item(checked, _)) = self.stack.last_mut() {
                    *checked = Some(on);
                }
            }
            _ => {}
        }
    }
}

pub fn parse(text: &str) -> Vec<Block> {
    let mut b = Builder { stack: vec![Container::Blocks(vec![])], ..Default::default() };
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for ev in Parser::new_ext(text, opts) {
        b.event(ev);
    }
    b.flush();
    match b.stack.into_iter().next() {
        Some(Container::Blocks(blocks)) => blocks,
        _ => vec![],
    }
}

// ---- drawing ------------------------------------------------------------------------------------------------------

/// The text of a reply: 14 points, line height 1.68 (`.say`).
pub const SIZE: f32 = theme::L;
const LINE: f32 = 1.68;

/// How a run of text looks: its size, weight and colour.
#[derive(Clone, Copy)]
pub struct Look {
    pub size: f32,
    pub color: egui::Color32,
    pub weight: u16,
}

fn job(spans: &[Span], look: Look, p: &Palette, width: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = width;
    for s in spans {
        let st = s.style;
        let font = if st.code {
            theme::mono(look.size * 0.88)
        } else if st.strong || look.weight >= 600 {
            theme::font_semibold(look.size)
        } else if look.weight >= 500 {
            theme::font_medium(look.size)
        } else {
            theme::font(look.size)
        };
        let mut f = TextFormat {
            font_id: font,
            color: if s.link.is_some() { p.violet } else { look.color },
            line_height: Some((look.size * LINE).round()),
            italics: st.emphasis,
            valign: Align::Center,
            ..Default::default()
        };
        if st.strike {
            f.strikethrough = Stroke::new(1.0, look.color);
        }
        if st.code {
            f.background = p.code_tint;
            f.background_corner_radius = CornerRadius::same(theme::RADIUS_S);
            f.background_margin = Margin::symmetric(5, 1);
            f.expand_bg = 0.0;
        }
        if s.link.is_some() {
            f.underline = Stroke::new(1.0, p.violet.gamma_multiply(0.35));
        }
        job.append(&s.text, if st.code { 5.0 } else { 0.0 }, f.clone());
        if st.code {
            // room for the background's margin on the right: a thin space with no background of its own
            let room = TextFormat {
                font_id: FontId::proportional(2.0),
                extra_letter_spacing: 4.5,
                line_height: f.line_height,
                valign: f.valign,
                ..Default::default()
            };
            job.append(" ", 0.0, room);
        }
    }
    job
}

/// A run of text that wraps, with its links clickable.
pub fn text(ui: &mut Ui, spans: &[Span], look: Look) {
    let p = theme::pal(ui);
    let width = ui.available_width();
    let galley = ui.fonts_mut(|f| f.layout_job(job(spans, look, &p, width)));
    let response = ui.add(egui::Label::new(galley.clone()).selectable(true));
    if !spans.iter().any(|s| s.link.is_some()) {
        return;
    }
    let Some(pos) = response.hover_pos() else { return };
    let at = galley.cursor_from_pos(pos - response.rect.min).index.0;
    let mut seen = 0;
    for s in spans {
        let n = s.text.chars().count() + if s.style.code { 1 } else { 0 };
        if at >= seen && at < seen + n {
            if let Some(url) = &s.link {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                if response.clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                }
                response.on_hover_text(url);
            }
            return;
        }
        seen += n;
    }
}

fn body(p: &Palette) -> Look {
    Look { size: SIZE, color: p.ink, weight: 400 }
}

/// Draw a reply's blocks.
pub fn show(ui: &mut Ui, blocks: &[Block]) {
    let p = theme::pal(ui);
    ui.spacing_mut().item_spacing.y = 0.0;
    for (i, b) in blocks.iter().enumerate() {
        if i > 0 {
            ui.add_space(gap(b));
        }
        block(ui, b, &p, body(&p));
    }
}

fn gap(b: &Block) -> f32 {
    match b {
        Block::Heading(..) => 20.0,
        Block::Code { .. } | Block::Table { .. } | Block::Rule => 12.0,
        _ => 10.0,
    }
}

fn block(ui: &mut Ui, b: &Block, p: &Palette, look: Look) {
    match b {
        Block::Paragraph(spans) => text(ui, spans, look),
        Block::Heading(level, spans) => {
            let size = match level {
                1 => 1.4 * SIZE,
                2 => 1.2 * SIZE,
                3 => 1.08 * SIZE,
                _ => SIZE,
            };
            text(ui, spans, Look { size, color: p.ink, weight: 600 });
        }
        Block::Code { lang, text } => code(ui, lang, text, p),
        Block::List { start, items } => list(ui, *start, items, p, look),
        Block::Quote(blocks) => {
            let r = ui.horizontal_top(|ui| {
                ui.add_space(14.0);
                ui.vertical(|ui| {
                    for (i, b) in blocks.iter().enumerate() {
                        if i > 0 {
                            ui.add_space(gap(b));
                        }
                        block(ui, b, p, Look { color: p.muted, ..look });
                    }
                });
            });
            let rect = r.response.rect;
            ui.painter().vline(rect.left() + 1.0, rect.y_range(), Stroke::new(2.0, p.hair));
        }
        Block::Table { head, rows } => table(ui, head, rows, p),
        Block::Rule => {
            ui.add_space(6.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, p.hair));
            ui.add_space(6.0);
        }
    }
}

fn list(ui: &mut Ui, start: Option<u64>, items: &[Item], p: &Palette, look: Look) {
    for (n, item) in items.iter().enumerate() {
        if n > 0 {
            let task = item.checked.is_some() || items[n - 1].checked.is_some();
            ui.add_space(if task { 6.0 } else { 4.0 });
        }
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let (rect, _) = ui.allocate_exact_size(egui::vec2(24.0, (look.size * LINE).round()), Sense::hover());
            match item.checked {
                Some(on) => {
                    let center = egui::pos2(rect.left() + 7.0, rect.center().y);
                    if on {
                        super::icons::pen_check(ui, center, p.ink);
                    } else {
                        let b = egui::Rect::from_center_size(center, egui::vec2(12.0, 12.0));
                        ui.painter().rect_stroke(b, 3.0, Stroke::new(1.25, p.edge), egui::StrokeKind::Inside);
                    }
                }
                None => {
                    let mark = match start {
                        Some(s) => format!("{}.", s + n as u64),
                        None => "•".to_string(),
                    };
                    let color = if start.is_some() { p.ink } else { p.muted };
                    ui.painter().text(
                        rect.right_center() - egui::vec2(7.0, 0.0),
                        egui::Align2::RIGHT_CENTER,
                        mark,
                        theme::font(look.size),
                        color,
                    );
                }
            }
            ui.vertical(|ui| {
                for (i, b) in item.blocks.iter().enumerate() {
                    if i > 0 {
                        ui.add_space(6.0);
                    }
                    block(ui, b, p, look);
                }
            });
        });
    }
}

/// The words a language reserves, coloured as the page's token roles (`.t-k`).
const KEYWORDS: &[&str] = &[
    "def",
    "return",
    "if",
    "else",
    "elif",
    "for",
    "while",
    "in",
    "import",
    "from",
    "class",
    "fn",
    "let",
    "mut",
    "pub",
    "use",
    "struct",
    "enum",
    "impl",
    "match",
    "const",
    "function",
    "var",
    "async",
    "await",
    "try",
    "except",
    "with",
    "as",
    "not",
    "and",
    "or",
    "is",
    "None",
    "True",
    "False",
    "null",
    "true",
    "false",
    "self",
    "type",
    "interface",
    "export",
    "package",
    "func",
    "go",
    "defer",
    "echo",
    "then",
    "fi",
    "do",
    "done",
    "case",
    "esac",
    "lambda",
    "yield",
];

/// A light colouring of code: strings, numbers, comments, keywords and called names.
pub fn highlight(code: &str, p: &Palette, size: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let fmt = |color| TextFormat {
        font_id: theme::mono(size),
        color,
        line_height: Some((size * 1.6).round()),
        ..Default::default()
    };
    let chars: Vec<char> = code.chars().collect();
    let mut i = 0;
    let push = |job: &mut LayoutJob, s: &[char], color| job.append(&s.iter().collect::<String>(), 0.0, fmt(color));
    while i < chars.len() {
        let c = chars[i];
        let start = i;
        if c == '#' || (c == '/' && chars.get(i + 1) == Some(&'/')) {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            push(&mut job, &chars[start..i], p.muted);
        } else if c == '"' || c == '\'' || c == '`' {
            i += 1;
            while i < chars.len() && chars[i] != c && chars[i] != '\n' {
                if chars[i] == '\\' {
                    i += 1;
                }
                i += 1;
            }
            i = (i + 1).min(chars.len());
            push(&mut job, &chars[start..i], p.string);
        } else if c.is_ascii_digit() {
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '_') {
                i += 1;
            }
            push(&mut job, &chars[start..i], p.number);
        } else if c.is_alphabetic() || c == '_' {
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let color = if KEYWORDS.contains(&word.as_str()) {
                p.keyword
            } else if chars.get(i) == Some(&'(') {
                p.function
            } else if word.starts_with(char::is_uppercase) {
                p.kind
            } else {
                p.ink
            };
            push(&mut job, &chars[start..i], color);
        } else {
            while i < chars.len() && !(chars[i].is_alphanumeric() || "_#\"'`/".contains(chars[i])) {
                i += 1;
            }
            if i == start {
                i += 1;
            }
            push(&mut job, &chars[start..i], p.ink);
        }
    }
    job
}

fn code(ui: &mut Ui, lang: &str, text: &str, p: &Palette) {
    Frame::new()
        .fill(p.codebg)
        .stroke(Stroke::new(1.0, p.hair))
        .corner_radius(CornerRadius::same(theme::RADIUS_L))
        .inner_margin(Margin { left: 14, right: 12, top: 6, bottom: 12 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let height = ui.spacing().interact_size.y;
            let (place, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), Sense::hover());
            ui.add_space(4.0);
            egui::ScrollArea::horizontal().id_salt(("code", text.len(), lang)).show(ui, |ui| {
                let mut job = highlight(text, p, theme::M);
                job.wrap.max_width = f32::INFINITY;
                ui.add(egui::Label::new(job).selectable(true).extend());
            });
            // Copy stays in reach while a long block scrolls by: the bar, drawn over the code, stops at the top of the
            // view and leaves with the end of its block.
            let lowest = (ui.min_rect().bottom() - height).max(place.top());
            let top = ui.clip_rect().top().clamp(place.top(), lowest);
            let bar = place.translate(egui::vec2(0.0, top - place.top()));
            if top > place.top() {
                let back = egui::Rect::from_min_max(bar.min - egui::vec2(13.0, 0.0), bar.max + egui::vec2(11.0, 2.0));
                ui.painter().rect_filled(back, 0.0, p.codebg);
            }
            let layout = egui::Layout::left_to_right(Align::Center);
            let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(layout));
            ui.label(egui::RichText::new(lang).font(theme::font(theme::S)).color(p.faint));
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let copy = ui.add(icons::image("copy", 14.0, p.faint).sense(Sense::click()));
                if copy.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if copy.on_hover_text("Copy").clicked() {
                    ui.ctx().copy_text(text.to_string());
                }
            });
        });
}

fn table(ui: &mut Ui, head: &[Vec<Span>], rows: &[Vec<Vec<Span>>], p: &Palette) {
    let columns = head.len().max(rows.iter().map(Vec::len).max().unwrap_or(0));
    if columns == 0 {
        return;
    }
    let head_look = Look { size: theme::S, color: p.muted, weight: 600 };
    let cell_look = Look { size: theme::M, color: p.ink, weight: 400 };
    let measure = |ui: &Ui, spans: &[Span], look: Look| {
        ui.fonts_mut(|f| f.layout_job(job(spans, look, p, f32::INFINITY))).size().x
    };
    // each column as wide as its widest cell, the last ones narrowed when the row would not fit
    let mut widths = vec![0.0f32; columns];
    for (i, c) in head.iter().enumerate() {
        widths[i] = widths[i].max(measure(ui, c, head_look));
    }
    for r in rows {
        for (i, c) in r.iter().enumerate().take(columns) {
            widths[i] = widths[i].max(measure(ui, c, cell_look));
        }
    }
    let room = ui.available_width() - 16.0 * columns as f32;
    let total: f32 = widths.iter().sum();
    if total > room && room > 0.0 {
        let scale = room / total;
        widths.iter_mut().for_each(|w| *w = (*w * scale).max(40.0));
    }
    let table_width: f32 = widths.iter().sum::<f32>() + 16.0 * columns as f32;
    let draw_row = |ui: &mut Ui, cells: &[Vec<Span>], look: Look| {
        let r = ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for (i, w) in widths.iter().enumerate() {
                ui.vertical(|ui| {
                    ui.set_width(*w + 16.0);
                    ui.add_space(6.0);
                    ui.allocate_ui(egui::vec2(*w, 0.0), |ui| {
                        if let Some(c) = cells.get(i) {
                            text(ui, c, look);
                        }
                    });
                    ui.add_space(6.0);
                });
            }
        });
        let y = r.response.rect.bottom();
        let left = r.response.rect.left();
        ui.painter().hline(left..=left + table_width - 16.0, y, Stroke::new(1.0, p.hair));
    };
    draw_row(ui, head, head_look);
    for r in rows {
        draw_row(ui, r, cell_look);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(spans: &[Span]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn paragraphs_keep_their_inline_styles() {
        let b = parse("The project has **one module**, `textkit.py`, and [a link](https://x.y).");
        let Block::Paragraph(spans) = &b[0] else { panic!("{b:?}") };
        assert_eq!(plain(spans), "The project has one module, textkit.py, and a link.");
        assert!(spans.iter().any(|s| s.text == "one module" && s.style.strong));
        assert!(spans.iter().any(|s| s.text == "textkit.py" && s.style.code));
        assert!(spans.iter().any(|s| s.text == "a link" && s.link.as_deref() == Some("https://x.y")));
    }

    #[test]
    fn a_table_row_without_its_outer_pipes_stays_in_the_table() {
        // Upstream #1186
        let b = parse("| a | b |\n|---|---|\n1 | 2\n| 3 | 4 |\n\nafter");
        let Block::Table { rows, .. } = &b[0] else { panic!("{b:?}") };
        assert_eq!(rows.iter().map(|r| r[0][0].text.as_str()).collect::<Vec<_>>(), ["1", "3"]);
        assert!(matches!(&b[1], Block::Paragraph(_)), "{b:?}");
    }

    #[test]
    fn lists_tables_and_code_blocks_are_blocks() {
        let md = "| Function | What |\n| --- | --- |\n| `slugify` | joins |\n\n1. split\n2. return `0`\n\n\
                  ```python\ndef f():\n    pass\n```\n\n- [x] done\n- [ ] not yet\n";
        let b = parse(md);
        let Block::Table { head, rows } = &b[0] else { panic!("{b:?}") };
        assert_eq!(head.iter().map(|c| plain(c)).collect::<Vec<_>>(), ["Function", "What"]);
        assert_eq!(rows.len(), 1);
        let Block::List { start: Some(1), items } = &b[1] else { panic!("{b:?}") };
        assert_eq!(items.len(), 2);
        assert!(matches!(&items[1].blocks[0], Block::Paragraph(s) if plain(s) == "return 0"));
        assert_eq!(b[2], Block::Code { lang: "python".into(), text: "def f():\n    pass".into() });
        let Block::List { start: None, items } = &b[3] else { panic!("{b:?}") };
        assert_eq!(items.iter().map(|i| i.checked).collect::<Vec<_>>(), [Some(true), Some(false)]);
    }

    #[test]
    fn a_ticked_task_is_a_pen_mark_and_an_open_one_a_thin_box_beside_the_text() {
        // Upstream ca4b4ec.
        let blocks = parse("- [x] done\n- [ ] open");
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 200.0));
        let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut left = 0.0;
        let mut out = ctx.run_ui(input, |ui| {
            left = ui.max_rect().left();
            show(ui, &blocks);
        });
        out.textures_delta.clear(); // no renderer takes the font texture here
        let (mut boxes, mut marks, mut texts) = (vec![], vec![], vec![]);
        for s in &out.shapes {
            match &s.shape {
                egui::Shape::Rect(r) if r.brush.is_some() => marks.push(r.rect.translate(egui::vec2(-left, 0.0))),
                egui::Shape::Rect(r) if r.rect.height() < 21.0 => boxes.push(r.clone()),
                egui::Shape::Text(t) => texts.push((t.pos.x - left, t.pos.y, t.galley.rect.height())),
                _ => {}
            }
        }
        assert_eq!(boxes.len(), 1, "only the open task has a box: {boxes:?}");
        assert_eq!(marks.len(), 1, "only the finished task has the mark: {marks:?}");
        assert_eq!((marks[0].size(), marks[0].center().x), (egui::vec2(20.0, 20.0), 7.0));
        let b = &boxes[0];
        assert_eq!((b.rect.size(), b.fill), (egui::vec2(12.0, 12.0), egui::Color32::TRANSPARENT));
        assert_eq!((b.stroke.width, b.rect.left() - left), (1.25, 1.0));
        assert_eq!((texts.len(), texts[0].0, texts[1].0), (2, 24.0, 24.0), "{texts:?}");
        let line = (SIZE * LINE).round();
        assert_eq!(texts[1].1 - texts[0].1, line + 6.0, "{texts:?}");
    }

    #[test]
    fn nested_lists_and_quotes_keep_their_shape() {
        let b = parse("- one\n  - inner\n- two\n\n> quoted\n\n---\n# Title");
        let Block::List { items, .. } = &b[0] else { panic!("{b:?}") };
        assert!(matches!(&items[0].blocks[1], Block::List { .. }), "{:?}", items[0]);
        assert!(matches!(&b[1], Block::Quote(q) if matches!(&q[0], Block::Paragraph(s) if plain(s) == "quoted")));
        assert_eq!(b[2], Block::Rule);
        assert!(matches!(&b[3], Block::Heading(1, s) if plain(s) == "Title"));
    }

    #[test]
    fn code_is_coloured_by_role() {
        let p = theme::palette(false);
        let job = highlight("def word_count(text):\n    return len(\"a b\") # n", &p, 12.5);
        let color_of = |word: &str| {
            let at = job.text.find(word).unwrap();
            job.sections.iter().find(|s| s.byte_range.start.0 <= at && at < s.byte_range.end.0).unwrap().format.color
        };
        assert_eq!(color_of("def"), p.keyword);
        assert_eq!(color_of("word_count"), p.function);
        assert_eq!(color_of("\"a b\""), p.string);
        assert_eq!(color_of("# n"), p.muted);
    }

    #[test]
    fn inline_code_has_one_background_box() {
        let p = theme::palette(true);
        let b = parse("add tests in `test_textkit.py`.");
        let Block::Paragraph(spans) = &b[0] else { panic!("{b:?}") };
        let look = Look { size: SIZE, color: p.ink, weight: 400 };
        let job = job(spans, look, &p, 600.0);
        let boxes = job.sections.iter().filter(|s| s.format.background != egui::Color32::TRANSPARENT).count();
        assert_eq!(boxes, 1, "{:?}", job.sections);
    }

    /// Where the language and the first line of a long code block stand, scrolled by *offset* in a view of 300 points.
    fn code_at(offset: f32) -> (egui::Rect, egui::Rect) {
        let text = vec!["let x = 1;"; 100].join("\n");
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
        let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| {
            let area = egui::ScrollArea::vertical().vertical_scroll_offset(offset);
            area.show(ui, |ui| {
                code(ui, "rust", &text, &theme::palette(true));
                ui.add_space(600.0);
            });
        });
        out.textures_delta.clear(); // no renderer takes the font texture here
        let find = |start: &str| {
            let place = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text().starts_with(start) => Some(t.visual_bounding_rect()),
                _ => None,
            });
            place.unwrap_or_else(|| panic!("no text {start:?}"))
        };
        (find("rust"), find("let"))
    }

    #[test]
    fn a_click_on_copy_over_the_scrolled_code_copies_the_block() {
        let text = vec!["let long_enough_to_reach_under_the_button = 1;"; 100].join("\n");
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 300.0));
        let mut copied = vec![];
        // the button stands at the right end of the bar; its icon is not found by a text, so try the places there
        for x in (260..300).step_by(6) {
            let at = egui::pos2(x as f32, 9.0);
            let press = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            for events in [vec![egui::Event::PointerMoved(at)], vec![press(true)], vec![press(false)]] {
                let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                let mut out = ctx.run_ui(input, |ui| {
                    egui::ScrollArea::vertical().vertical_scroll_offset(400.0).show(ui, |ui| {
                        code(ui, "rust", &text, &theme::palette(true));
                    });
                });
                out.textures_delta.clear(); // no renderer takes the font texture here
                copied.extend(out.platform_output.commands.into_iter().filter_map(|c| match c {
                    egui::OutputCommand::CopyText(t) => Some(t),
                    _ => None,
                }));
            }
        }
        assert!(copied.contains(&text), "{copied:?}");
    }

    #[test]
    fn the_copy_bar_of_a_long_code_block_stays_at_the_top_while_it_scrolls_by() {
        // Upstream c40513b
        let (bar, first) = code_at(0.0);
        assert!(bar.top() >= 0.0 && bar.bottom() <= first.top(), "over the code: {bar:?} {first:?}");
        for offset in [100.0, 900.0] {
            let (bar, first) = code_at(offset);
            assert!((-3.0..20.0).contains(&bar.top()), "{offset}: {bar:?}");
            assert!(first.top() < bar.top(), "the code goes on under it");
        }
        let height = code_at(0.0).1.height();
        let (bar, code) = code_at(height + 5.0);
        assert!(bar.bottom() <= code.bottom() + 1.0, "it leaves with its block: {bar:?} {code:?}");
    }
}
