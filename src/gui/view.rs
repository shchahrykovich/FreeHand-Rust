//! The conversation and the composer under it, as the Python page draws them (web/app.css: `.you`, `.turn`,
//! `.step`, `.say`, `#composer`).

use super::icons;
use super::md;
use super::models;
use super::questions;
use super::theme::{self, Palette};
use crate::chat::Chat;
use crate::conversation::{Entry, Step, Work};
use crate::session::{self, EFFORTS};
use eframe::egui;
use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{
    Align, Color32, CornerRadius, Frame, Id, Key, KeyboardShortcut, Margin, Modifiers, Rect, RichText, ScrollArea,
    Sense, Stroke, TextEdit, Ui,
};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;

/// The width of the conversation and of the composer (`#log > * { max-width: 760px }`).
pub const COLUMN: f32 = 760.0;

/// What the person asked for, applied by the app after drawing.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Send(String),
    /// Answers to a request of the model's, by its id; None skips it.
    Answer(String, Option<Vec<String>>),
    Stop,
    /// "Try again" after the model request of this turn failed.
    Resume(i64),
    Model(String),
    Effort(String),
    RefreshModels,
    OpenSettings,
    Fork(PathBuf),
    /// A new conversation in this folder; None: in no folder.
    WorkIn(Option<PathBuf>),
    AddFolder,
}

/// The models the picker offers for one provider.
#[derive(Default)]
pub struct ModelList {
    pub models: Vec<String>,
    pub loading: bool,
    pub error: Option<String>,
}

/// Parsed replies, by the hash of their text.
pub type MdCache = HashMap<u64, Arc<Vec<md::Block>>>;

fn parsed(cache: &mut MdCache, text: &str) -> Arc<Vec<md::Block>> {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    let key = h.finish();
    if cache.len() > 400 {
        cache.clear(); // a streamed reply leaves one entry per frame
    }
    cache.entry(key).or_insert_with(|| Arc::new(md::parse(text))).clone()
}

/// A centered column of at most COLUMN wide, with *pad* on each side when the room is short.
pub fn column<R>(ui: &mut Ui, pad: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let width = ui.available_width();
    let inner = COLUMN.min(width - 2.0 * pad).max(200.0);
    let side = ((width - inner) / 2.0).max(0.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(side);
        ui.vertical(|ui| {
            ui.set_width(inner);
            add(ui)
        })
        .inner
    })
    .inner
}

/// A row of text cut to one line with "…".
pub fn line(text: &str, font: egui::FontId, color: Color32, width: f32) -> LayoutJob {
    let mut job = LayoutJob::single_section(text.to_string(), TextFormat::simple(font, color));
    job.wrap = TextWrapping::truncate_at_width(width.max(10.0));
    job
}

/// "18:11": the local time of a moment.
fn clock(t: f64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(t as i64, 0).single().map(|d| d.format("%H:%M").to_string()).unwrap_or_default()
}

pub struct Shown<'a> {
    pub chat: &'a Chat,
    pub thinking: &'a str,
    pub now: f64,
}

pub fn conversation(ui: &mut Ui, s: Shown, cache: &mut MdCache, actions: &mut Vec<Action>) {
    let p = theme::pal(ui);
    let chat = s.chat;
    let key = chat.dir.as_ref().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let busy = chat.busy();
    let doing = match chat {
        c if c.stopping() => "Stopping…".into(),
        c if c.waits_for_answer() => "Waiting for your answer".into(),
        c => c.conv.doing(),
    };
    ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).id_salt(("conv", &key)).show(ui, |ui| {
        column(ui, 32.0, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.add_space(20.0);
            let entries = &chat.conv.entries;
            let mut ended: Option<f64> = None;
            for (i, entry) in entries.iter().enumerate() {
                ui.push_id(i, |ui| match entry {
                    Entry::User { text, queued, shared, at } => {
                        ui.add_space(if i == 0 { 0.0 } else { 18.0 });
                        let tag = if *queued {
                            Some("Sent while the model worked")
                        } else if *shared {
                            Some("You ran a command and shared its output")
                        } else {
                            None
                        };
                        user(ui, text, tag, *shared, *at, &p);
                        ui.add_space(18.0);
                    }
                    Entry::Work(w) => {
                        ended = w.ended;
                        work(ui, w, Id::unique(("work", &key, i)), &s, &doing, &p);
                    }
                    Entry::Reply(text) => {
                        ui.add_space(12.0);
                        md::show(ui, &parsed(cache, text));
                        let ends_turn = !matches!(entries.get(i + 1), Some(Entry::Work(_)) | Some(Entry::Reply(_)));
                        if ends_turn && !(busy && i + 1 == entries.len()) {
                            reply_foot(ui, text, chat.dir.clone(), ended, &p, actions);
                        }
                        ui.add_space(12.0);
                    }
                    Entry::Note { text, error } => {
                        // only the newest failure can be tried again
                        let failed = chat.failed_turn().filter(|_| *error && i + 1 == entries.len());
                        ui.add_space(if *error { 12.0 } else { 8.0 });
                        let again = failed.map(|_| if chat.summary_failed() { Again::Summary } else { Again::Request });
                        if note(ui, text, *error, again, &p) {
                            actions.extend(failed.map(Action::Resume));
                        }
                        ui.add_space(if *error { 12.0 } else { 8.0 });
                    }
                });
            }
            if busy && !matches!(entries.last(), Some(Entry::Work(_))) {
                let secs = chat.started.map(|t| (s.now - t).max(0.0) as i64).unwrap_or(0);
                working(ui, &format!("{doing} · {secs}s"), &p);
            }
            for q in &chat.queued {
                ui.add_space(18.0);
                user(ui, q, Some("Waiting for the model's next step"), false, None, &p);
            }
            if !busy && !chat.status.is_empty() {
                ui.add_space(10.0);
                ui.add(egui::Label::new(RichText::new(&chat.status).font(theme::font(theme::S)).color(p.faint)).wrap());
            }
            ui.add_space(32.0);
        });
    });
}

/// What the button in a failure's box does once more.
#[derive(Clone, Copy, PartialEq)]
enum Again {
    Request,
    /// The summary that should have made room, and then the request (`.compact-retry`).
    Summary,
}

/// How a turn ended (`.receipt`). A failure is the one line here the person must not miss: it is tinted as the retry
/// before it was, in red, but its words stay the colour of text, since a paragraph of red is hard to read. With *again*
/// it has a button "Try again", or under the text one that retries the summary; true when that was clicked.
fn note(ui: &mut Ui, text: &str, error: bool, again: Option<Again>, p: &Palette) -> bool {
    const AGAIN: f32 = 78.0;
    let label = |size, color| egui::Label::new(RichText::new(text).font(theme::font(size)).color(color)).wrap();
    if !error {
        ui.add(label(theme::S, p.faint));
        return false;
    }
    let row = |ui: &mut Ui| {
        ui.spacing_mut().interact_size.y = 20.0;
        ui.horizontal_top(|ui| {
            alert_mark(ui, p.red);
            let width = ui.available_width() - if again == Some(Again::Request) { AGAIN + 8.0 } else { 0.0 };
            let below = ui.vertical(|ui| {
                ui.set_width(width);
                ui.add_space(1.0); // the text's line is 18 points high, the mark's 20
                ui.add(label(theme::M, p.ink));
                if again != Some(Again::Summary) {
                    return false;
                }
                let hint = "Your messages are saved. Retrying may incur charges.";
                ui.add(egui::Label::new(RichText::new(hint).font(theme::font(theme::M)).color(p.muted)).wrap());
                ui.add_space(4.0);
                again_button(ui, "Retry compaction and continue", None, p)
            });
            below.inner || (again == Some(Again::Request) && again_button(ui, "Try again", Some(AGAIN), p))
        })
        .inner
    };
    tinted(p, p.red, 0.09).show(ui, row).inner
}

/// The button in a failure's box (`.receipt.err .again`), as wide as its words without a *width*; true when it was
/// clicked.
fn again_button(ui: &mut Ui, label: &str, width: Option<f32>, p: &Palette) -> bool {
    let words = ui.fonts_mut(|f| f.layout_no_wrap(label.to_string(), theme::font_medium(theme::S), p.ink));
    let (rect, r) = ui.allocate_exact_size(egui::vec2(width.unwrap_or(words.size().x + 20.0), 22.0), Sense::click());
    if r.hovered() {
        ui.painter().rect_filled(rect, theme::RADIUS_S, p.hover);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let edge = Stroke::new(1.0, p.ink.gamma_multiply(0.16));
    ui.painter().rect_stroke(rect, theme::RADIUS_S, edge, egui::StrokeKind::Inside);
    ui.painter().galley(rect.center() - words.size() / 2.0, words, p.ink);
    r.on_hover_text("Continue from the last saved step").clicked()
}

/// A line about the work itself: a context edit, or a retry or a failed compaction (*warn*), tinted as the notice over
/// the composer is.
fn event(ui: &mut Ui, text: &str, warn: bool, p: &Palette) {
    let label = |color| egui::Label::new(RichText::new(text).font(theme::font(theme::S)).color(color)).wrap();
    ui.horizontal_top(|ui| {
        ui.spacing_mut().interact_size.y = 20.0;
        ui.add_space(18.0);
        if !warn {
            ui.add(label(p.faint));
            return;
        }
        tinted(p, p.amber, 0.13).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                alert_mark(ui, p.amber);
                ui.vertical(|ui| {
                    ui.add_space(2.0);
                    ui.add(label(p.ink));
                });
            });
        });
    });
}

/// "Thinking · 12s", a light passing over it (`.working`, `.shimmer`).
fn working(ui: &mut Ui, text: &str, p: &Palette) {
    ui.add_space(14.0);
    let t = ui.input(|i| i.time) as f32;
    let chars: Vec<char> = text.chars().collect();
    let mut job = LayoutJob::default();
    let at = ((t / 2.4).fract() * 2.0 - 0.5) * chars.len() as f32;
    for (k, c) in chars.iter().enumerate() {
        let near = (1.0 - ((k as f32 - at).abs() / 4.0)).clamp(0.0, 1.0);
        let color = p.muted.lerp_to_gamma(p.ink, near);
        job.append(&c.to_string(), 0.0, TextFormat::simple(theme::font(theme::M), color));
    }
    ui.label(job);
    ui.ctx().request_repaint();
}

/// A person's message (`.you`): a bubble on the right, as wide as its words up to 80% of the column (92% in a narrow
/// window), so that it is never mistaken for the composer. A queued message has a dashed outline. Under the pointer it
/// shows when it was sent.
fn user(ui: &mut Ui, text: &str, tag: Option<&str>, mono: bool, at: Option<f64>, p: &Palette) {
    const PAD: egui::Vec2 = egui::vec2(15.0, 9.0); // the CSS padding and its 1px border
    let right = |ui: &mut Ui, width: f32, add: &mut dyn FnMut(&mut Ui)| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space((ui.available_width() - width).max(0.0));
            add(ui);
        })
    };
    if let Some(tag) = tag {
        let g = ui.fonts_mut(|f| f.layout_no_wrap(tag.to_string(), theme::font(theme::S), p.faint));
        right(ui, g.size().x, &mut |ui| {
            ui.label(g.clone());
        });
        ui.add_space(4.0);
    }
    let share = if ui.ctx().content_rect().width() <= 600.0 { 0.92 } else { 0.8 };
    let font = if mono { theme::mono(theme::S) } else { theme::font(theme::L) };
    let line_height = Some((font.size * 1.55).round());
    let shown = if mono { clip_lines(text, 20) } else { text.to_string() };
    let mut job = LayoutJob::default();
    job.wrap.max_width = ui.available_width() * share - 2.0 * PAD.x;
    let words = TextFormat { font_id: font, color: p.ink, line_height, ..Default::default() };
    match crate::questions::late_answers(text).filter(|_| !mono) {
        // The model reads the message as it was sent; the person sees each question in small print over the answer.
        Some(pairs) => {
            let small = TextFormat::simple(theme::font(theme::S), p.muted);
            for (i, (question, answer)) in pairs.into_iter().enumerate() {
                if !question.is_empty() {
                    let line_height = Some(if i > 0 { 28.0 } else { 18.0 });
                    let gap = if i > 0 { "\n" } else { "" };
                    let format = TextFormat { line_height, valign: Align::BOTTOM, ..small.clone() };
                    job.append(&format!("{gap}{question}\n"), 0.0, format);
                }
                job.append(answer, 0.0, words.clone());
            }
        }
        None => job.append(&shown, 0.0, words),
    }
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    right(ui, galley.size().x + 2.0 * PAD.x, &mut |ui| {
        let bubble = Frame::new()
            .fill(p.bg.lerp_to_gamma(p.ink, 0.07))
            .corner_radius(CornerRadius::same(theme::RADIUS_XL))
            .inner_margin(Margin::symmetric(PAD.x as i8, PAD.y as i8))
            .show(ui, |ui| ui.add(egui::Label::new(galley.clone()).selectable(true)));
        if tag.is_some() && !mono {
            dashed_outline(
                ui,
                bubble.response.rect.shrink(0.5),
                f32::from(theme::RADIUS_XL) - 0.5,
                p.ink.gamma_multiply(0.24),
            );
        }
        // Drawn in the gap under the bubble, which counts as part of it: the pointer can go to the time.
        let rect = bubble.response.rect;
        let around = rect.with_max_y(rect.bottom() + 18.0);
        if let Some(at) = at.filter(|_| ui.rect_contains_pointer(around)) {
            let place = rect.right_bottom() + egui::vec2(-5.0, 2.0);
            ui.painter().text(place, egui::Align2::RIGHT_TOP, clock(at), theme::font(theme::S), p.faint);
        }
    });
}

/// A dashed line around a rounded box (`border: 1px dashed`), which egui's own strokes cannot draw.
fn dashed_outline(ui: &Ui, rect: Rect, radius: f32, color: Color32) {
    let mut path = vec![];
    egui::epaint::tessellator::path::rounded_rectangle(&mut path, egui::epaint::RoundedRect::new(rect, radius));
    path.extend(path.first().copied());
    ui.painter().extend(egui::Shape::dashed_line(&path, Stroke::new(1.0, color), 3.0, 3.0));
}

fn clip_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= n {
        return text.to_string();
    }
    format!("{}\n… {} more lines", lines[..n].join("\n"), lines.len() - n)
}

/// A small icon button (`.act`, `.icon`): the icon in *color*, ink and a tint when hovered.
pub fn icon_button(ui: &mut Ui, name: &str, size: f32, box_size: f32, color: Color32, tip: &str) -> egui::Response {
    let p = theme::pal(ui);
    let (rect, r) = ui.allocate_exact_size(egui::vec2(box_size, box_size), Sense::click());
    let hot = r.hovered() || r.has_focus();
    if hot {
        ui.painter().rect_filled(rect, theme::RADIUS_S, p.hover);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    icons::paint(ui, rect, name, size, if hot { p.ink } else { color });
    if tip.is_empty() {
        r
    } else {
        r.on_hover_text(tip)
    }
}

/// Under a turn's answer (`.say .foot`): copy, fork, and when it was written.
fn reply_foot(ui: &mut Ui, text: &str, dir: Option<PathBuf>, ended: Option<f64>, p: &Palette, out: &mut Vec<Action>) {
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.add_space(-6.0);
        if icon_button(ui, "copy", 15.0, 25.0, p.faint, "Copy the answer").clicked() {
            ui.ctx().copy_text(text.to_string());
        }
        if let Some(dir) = dir {
            if icon_button(ui, "branch", 15.0, 25.0, p.faint, "Fork: a new conversation from here").clicked() {
                out.push(Action::Fork(dir));
            }
        }
        if let Some(t) = ended {
            ui.add_space(6.0);
            ui.label(RichText::new(clock(t)).font(theme::font(theme::S)).color(p.faint));
        }
    });
}

/// A turn's work (`.turn`): one line, "Worked for 22s ›", that opens onto its steps. While the model works the
/// steps are shown, with "Thinking · 3s" under them.
fn work(ui: &mut Ui, w: &Work, id: Id, s: &Shown, doing: &str, p: &Palette) {
    let (thinking, now) = (s.thinking, s.now);
    let running = w.ended.is_none();
    ui.add_space(12.0);
    let mut open = running || ui.ctx().data(|d| d.get_temp::<bool>(id).unwrap_or(false));
    if !running {
        let font = theme::font(theme::M);
        let label = w.label(now);
        let galley = ui.fonts_mut(|f| f.layout_no_wrap(label, font, p.muted));
        let size = egui::vec2(galley.size().x + 18.0, 22.0);
        let (rect, r) = ui.allocate_exact_size(size, Sense::click());
        let color = if r.hovered() { p.ink } else { p.muted };
        if r.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        ui.painter().galley_with_override_text_color(
            egui::pos2(rect.left(), rect.center().y - galley.size().y / 2.0),
            galley.clone(),
            color,
        );
        let chev = Rect::from_center_size(egui::pos2(rect.right() - 6.0, rect.center().y), egui::vec2(12.0, 12.0));
        icons::paint(ui, chev, if open { "down" } else { "chev" }, 12.0, p.faint);
        if r.clicked() {
            open = !open;
            ui.ctx().data_mut(|d| d.insert_temp(id, open));
        }
    }
    if open {
        ui.add_space(4.0);
        let steps = |ui: &mut Ui| steps(ui, w, id, thinking, p);
        if running {
            steps(ui);
            let secs = (now - w.started).max(0.0) as i64;
            working(ui, &format!("{doing} · {secs}s"), p);
        } else {
            ScrollArea::vertical()
                .id_salt(id.with("body"))
                .max_height(320.0)
                .auto_shrink([false, true])
                .show(ui, steps);
            ui.add_space(10.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, p.hair));
            ui.add_space(6.0);
        }
    }
}

fn steps(ui: &mut Ui, w: &Work, id: Id, thinking: &str, p: &Palette) {
    let mut dots: Vec<egui::Pos2> = vec![];
    for (k, step) in w.steps.iter().enumerate() {
        ui.push_id(k, |ui| match step {
            Step::Thought { title, body } => {
                if thinking == "off" || (title.is_empty() && body.is_empty()) {
                    return;
                }
                ui.add_space(4.0);
                ui.horizontal_top(|ui| {
                    ui.add_space(18.0);
                    ui.vertical(|ui| {
                        if !title.is_empty() {
                            ui.label(RichText::new(title).font(theme::font_medium(theme::M)).color(p.soft));
                        }
                        if thinking == "full" && !body.is_empty() {
                            let look = md::Look { size: theme::M, color: p.muted, weight: 400 };
                            for b in md::parse(body) {
                                if let md::Block::Paragraph(spans) = b {
                                    md::text(ui, &spans, look);
                                }
                            }
                        }
                    });
                });
                ui.add_space(4.0);
            }
            Step::Command { description, command, output, status } => {
                let failed = status.as_deref().is_some_and(|s| !s.is_empty() && !s.starts_with("exit 0"));
                let shown = ToolStep { description, command, output, status: status.as_deref(), failed };
                dots.push(tool_step(ui, shown, id.with(k), p));
            }
            Step::Question { title, answer, status } => {
                let failed = matches!(status.as_deref(), Some("" | "stopped"));
                let shown =
                    ToolStep { description: title, command: "", output: answer, status: status.as_deref(), failed };
                dots.push(tool_step(ui, shown, id.with(k), p));
            }
            Step::Event { text, warn } => {
                ui.add_space(4.0);
                event(ui, text, *warn, p);
                ui.add_space(4.0);
            }
        });
    }
    // the thread from one dot's lower edge to the next one's upper edge
    for pair in dots.windows(2) {
        let x = pair[0].x;
        ui.painter().vline(x, (pair[0].y + 5.0)..=(pair[1].y - 5.0), Stroke::new(1.0, p.hair));
    }
}

struct ToolStep<'a> {
    description: &'a str,
    command: &'a str,
    output: &'a str,
    status: Option<&'a str>,
    failed: bool,
}

/// A command or a question (`.step`): a dot, what it does, its time; opened, the command and its output. Returns
/// where the dot is.
fn tool_step(ui: &mut Ui, step: ToolStep, id: Id, p: &Palette) -> egui::Pos2 {
    let ToolStep { description, command, output, status, failed } = step;
    let running = status.is_none();
    let mut open = ui.ctx().data(|d| d.get_temp::<bool>(id).unwrap_or(false));
    ui.add_space(2.0);
    let width = ui.available_width();
    let (rect, r) = ui.allocate_exact_size(egui::vec2(width, 24.0), Sense::click());
    let hot = r.hovered();
    if hot {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let dot = egui::pos2(rect.left() + 3.5, rect.center().y);
    let painter = ui.painter();
    if running {
        let t = ui.input(|i| i.time) as f32;
        let alpha = 0.35 + 0.65 * (0.5 + 0.5 * (t * std::f32::consts::TAU / 1.2).cos());
        painter.circle_filled(dot, 4.25, p.pink.gamma_multiply(alpha));
        ui.ctx().request_repaint();
    } else if failed {
        painter.circle_filled(dot, 4.25, p.red);
    } else {
        painter.circle(dot, 3.5, p.bg, Stroke::new(1.5, p.edge));
    }
    // the time, or what ended it: "exit 0, 0.1s" shows as "0.1s"
    let shown = match status {
        None => "running".to_string(),
        Some(s) if !failed => s.rsplit(", ").next().unwrap_or(s).to_string(),
        Some(s) => s.to_string(),
    };
    let status_color = if running {
        p.pink
    } else if failed {
        p.red
    } else {
        p.faint
    };
    let status_galley = ui.fonts_mut(|f| f.layout_no_wrap(shown, theme::font(theme::S), status_color));
    let right = rect.right() - 16.0;
    let sx = right - status_galley.size().x;
    let text_left = rect.left() + 18.0;
    let room = sx - text_left - 10.0;
    let (title, font) = if description.is_empty() {
        (command.lines().next().unwrap_or("").to_string(), theme::mono(theme::S))
    } else {
        (description.to_string(), theme::font(theme::M))
    };
    let color = if hot { p.ink } else { p.soft };
    let galley = ui.fonts_mut(|f| f.layout_job(line(&title, font, color, room)));
    let painter = ui.painter();
    painter.galley(egui::pos2(text_left, rect.center().y - galley.size().y / 2.0), galley, color);
    painter.galley(egui::pos2(sx, rect.center().y - status_galley.size().y / 2.0), status_galley, status_color);
    let chev = Rect::from_center_size(egui::pos2(rect.right() - 6.0, rect.center().y), egui::vec2(12.0, 12.0));
    icons::paint(ui, chev, if open { "down" } else { "chev" }, 12.0, p.faint);
    if r.clicked() {
        open = !open;
        ui.ctx().data_mut(|d| d.insert_temp(id, open));
    }
    if open {
        ui.horizontal_top(|ui| {
            ui.add_space(18.0);
            ui.vertical(|ui| {
                if !command.is_empty() {
                    pre(ui, command, id.with("cmd"), p);
                }
                if !output.is_empty() {
                    pre(ui, output, id.with("out"), p);
                }
            });
        });
    }
    dot
}

/// Text as the page's `.step pre`: small mono on the code colour, scrolled past 200 points.
fn pre(ui: &mut Ui, text: &str, id: Id, p: &Palette) {
    ui.add_space(2.0);
    Frame::new()
        .fill(p.codebg)
        .stroke(Stroke::new(1.0, p.hair))
        .corner_radius(CornerRadius::same(theme::RADIUS_M))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ScrollArea::vertical().id_salt(id).max_height(200.0).auto_shrink([false, true]).show(ui, |ui| {
                let mut job = LayoutJob::default();
                job.wrap.max_width = ui.available_width();
                job.append(
                    text,
                    0.0,
                    TextFormat {
                        font_id: theme::mono(theme::S),
                        color: p.soft,
                        line_height: Some(18.6),
                        ..Default::default()
                    },
                );
                ui.add(egui::Label::new(job).selectable(true));
            });
        });
    ui.add_space(8.0);
}

/// The warning mark before a line of text (`.mark`), in the middle of the line.
fn alert_mark(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(15.0, 20.0), Sense::hover());
    icons::paint(ui, rect, "alert", 15.0, color);
}

/// The box of a warning or a failure (`#notice`, `.retry-status`, `.receipt.err`): tinted, not outlined, so that it
/// does not look like an input.
fn tinted(p: &Palette, color: Color32, share: f32) -> Frame {
    Frame::new()
        .fill(p.bg.lerp_to_gamma(color, share))
        .corner_radius(CornerRadius::same(theme::RADIUS_L))
        .inner_margin(Margin::symmetric(11, 7))
}

/// Something is wrong (`#notice`): a tinted box in the middle, as wide as its words, with a link that mends it. True
/// when the link was clicked.
fn notice(ui: &mut Ui, text: &str, link: &str, p: &Palette) -> bool {
    const GAP: f32 = 8.0;
    let link = RichText::new(link).font(theme::font(theme::M)).color(p.ink).underline();
    let link_width = ui.fonts_mut(|f| f.layout_no_wrap(link.text().into(), theme::font(theme::M), p.ink).size().x);
    let around = 2.0 * 11.0 + 15.0 + 2.0 * GAP + link_width;
    let mut job = LayoutJob::default();
    job.wrap.max_width = (ui.available_width() - around).max(80.0);
    let line_height = Some(20.0);
    job.append(
        text,
        0.0,
        TextFormat { font_id: theme::font(theme::M), color: p.ink, line_height, ..Default::default() },
    );
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(((ui.available_width() - around - galley.size().x) / 2.0).max(0.0));
        let row = |ui: &mut Ui| {
            ui.spacing_mut().interact_size.y = 20.0;
            ui.spacing_mut().item_spacing.x = GAP;
            ui.horizontal_top(|ui| {
                alert_mark(ui, p.amber);
                ui.add(egui::Label::new(galley));
                ui.add(egui::Label::new(link).sense(Sense::click())).clicked()
            })
            .inner
        };
        tinted(p, p.amber, 0.13).show(ui, row).inner
    })
    .inner
}

pub fn composer_id() -> Id {
    Id::unique("composer")
}

/// The message box (`#composer`) with the model chip and the send / stop button, and the hint under it.
pub fn composer(ui: &mut Ui, chat: &Chat, draft: &mut String, models: &ModelList, actions: &mut Vec<Action>) {
    let p = theme::pal(ui);
    let busy = chat.busy();
    questions::cards(ui, chat, actions);
    if let Some(problem) = chat.settings_problem() {
        notice(ui, problem, "", &p); // config.json is mended in an editor
        ui.add_space(8.0);
    }
    if let Some(problem) = chat.credentials_problem() {
        if notice(ui, problem.lines().next().unwrap_or(""), "Sign in…", &p) {
            actions.push(Action::OpenSettings);
        }
        ui.add_space(8.0);
    }
    let focused = ui.ctx().memory(|m| m.has_focus(composer_id()));
    Frame::new()
        .fill(p.raised)
        .stroke(Stroke::new(1.0, if focused { p.edge } else { p.hair }))
        .corner_radius(CornerRadius::same(theme::RADIUS_XL))
        .inner_margin(Margin { left: 16, right: 10, top: 14, bottom: 8 })
        .shadow(egui::Shadow { offset: [0, 3], blur: 14, spread: 0, color: Color32::from_black_alpha(9) })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let hint = RichText::new("Ask anything, or describe a task").color(p.faint);
            let max = (ui.ctx().content_rect().height() * 0.4).max(80.0);
            ScrollArea::vertical().id_salt("composer-scroll").max_height(max).auto_shrink([false, true]).show(
                ui,
                |ui| {
                    let edit = TextEdit::multiline(draft)
                        .id(composer_id())
                        .hint_text(hint)
                        .font(theme::font(theme::L))
                        .text_color(p.ink)
                        .frame(Frame::new())
                        .margin(Margin { left: 0, right: 6, top: 4, bottom: 14 })
                        .desired_rows(1)
                        .desired_width(f32::INFINITY)
                        .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter));
                    let r = ui.add(edit);
                    let enter = r.has_focus()
                        && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift && !i.modifiers.alt);
                    if enter && !draft.trim().is_empty() {
                        actions.push(Action::Send(std::mem::take(draft).trim().to_string()));
                    }
                },
            );
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let empty = draft.trim().is_empty();
                    let stop = busy && empty;
                    if send_button(ui, stop, empty && !busy, &p) {
                        if stop {
                            actions.push(Action::Stop);
                        } else if !empty {
                            actions.push(Action::Send(std::mem::take(draft).trim().to_string()));
                        }
                    }
                    model_chip(ui, chat, models, busy, actions, &p);
                });
            });
        });
    let hint = if busy {
        "Enter sends for the next step · Esc stops · Shift+Enter new line"
    } else {
        "Enter sends · Shift+Enter new line"
    };
    ui.horizontal(|ui| {
        ui.add_space(6.0);
        ui.label(RichText::new(hint).font(theme::font(theme::S)).color(p.faint));
    });
    if busy && ui.input(|i| i.key_pressed(Key::Escape)) {
        actions.push(Action::Stop);
    }
}

/// The round button (`.round`): an arrow to send, a square to stop; faded while there is nothing to send.
fn send_button(ui: &mut Ui, stop: bool, faded: bool, p: &Palette) -> bool {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(30.0, 30.0), Sense::click());
    let alpha = if faded {
        0.28
    } else if r.hovered() {
        0.85
    } else {
        1.0
    };
    ui.painter().rect_filled(rect, theme::RADIUS_M, p.ink.gamma_multiply(alpha));
    if stop {
        ui.painter().rect_filled(Rect::from_center_size(rect.center(), egui::vec2(8.0, 8.0)), 1.5, p.bg);
    } else {
        icons::paint(ui, rect, "send", 16.0, p.bg);
    }
    if !faded {
        ui.ctx().set_cursor_icon(if r.hovered() { egui::CursorIcon::PointingHand } else { egui::CursorIcon::Default });
    }
    let tip = if stop { "Stop (Esc)" } else { "Send (Enter)" };
    r.on_hover_text(tip).clicked() && !faded
}

/// An effort as the page names it (app.js `effortName`): "Off" for none, "Extra high" for xhigh, otherwise the word
/// with a capital.
fn effort_label(e: &str) -> String {
    match e {
        "none" => return "Off".into(),
        "xhigh" => return "Extra high".into(),
        _ => {}
    }
    let mut c = e.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// The efforts the bar offers: the page's levels for a model it knows nothing about (app.js `effortsFor`), and the
/// effort in use when it is not one of them, in its place among all levels. *all* is what the session can use.
fn offered_efforts(effort: &str, all: &[&'static str]) -> Vec<&'static str> {
    let unused = |e: &str| (e == "none" || (e == "persistent" && !all.contains(&e))) && e != effort;
    EFFORTS.iter().copied().chain(["persistent"]).filter(|e| !unused(e)).collect()
}

/// A popup menu under or over *r*. Not justified: egui would spread a wrapped line's words to both edges.
pub fn menu(r: &egui::Response, p: &Palette) -> egui::Popup<'static> {
    egui::Popup::menu(r).layout(egui::Layout::top_down(Align::Min)).frame(popup_frame(p))
}

/// The model chip (`#model`): the model's icon and name, the effort after it; opens the models panel.
fn model_chip(ui: &mut Ui, chat: &Chat, models: &ModelList, busy: bool, actions: &mut Vec<Action>, p: &Palette) {
    let model = chat.model();
    let effort = chat.effort();
    let name = models::label(&model);
    let name_g = ui.fonts_mut(|f| f.layout_no_wrap(name, theme::font(theme::S), p.ink));
    let effort_g = ui.fonts_mut(|f| f.layout_no_wrap(effort_label(&effort), theme::font(theme::S), p.muted));
    let logo = icons::model(&model, 14.0, p.ink);
    let w = 9.0 + logo.as_ref().map_or(0.0, |_| 20.0) + name_g.size().x + 5.0 + effort_g.size().x + 5.0 + 14.0 + 9.0;
    let (rect, r) = ui.allocate_exact_size(egui::vec2(w, 26.0), Sense::click());
    let hot = r.hovered() && !busy;
    if hot {
        ui.painter().rect_filled(rect, theme::RADIUS_S, p.hover);
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let mut x = rect.left() + 9.0;
    let cy = rect.center().y;
    if let Some(img) = logo {
        img.paint_at(ui, Rect::from_center_size(egui::pos2(x + 7.0, cy), egui::vec2(14.0, 14.0)));
        x += 20.0;
    }
    let (nw, nh) = (name_g.size().x, name_g.size().y);
    ui.painter().galley(egui::pos2(x, cy - nh / 2.0), name_g, p.ink);
    x += nw + 5.0;
    let (ew, eh) = (effort_g.size().x, effort_g.size().y);
    ui.painter().galley(egui::pos2(x, cy - eh / 2.0), effort_g, p.muted);
    x += ew + 5.0;
    icons::paint(ui, Rect::from_center_size(egui::pos2(x + 7.0, cy), egui::vec2(14.0, 14.0)), "down", 14.0, p.faint);
    let r = r.on_hover_text(if busy { "Change the model when the model is not working" } else { model.as_str() });
    if busy {
        return;
    }
    menu(&r, p)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .align(egui::RectAlign::TOP_END)
        .gap(6.0)
        .width(340.0)
        .show(|ui| models_panel(ui, &model, &effort, &session::model_efforts(&chat.cfg), models, actions, p));
}

pub fn popup_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.raised)
        .stroke(Stroke::new(1.0, p.hair))
        .corner_radius(CornerRadius::same(theme::RADIUS_L))
        .inner_margin(Margin::same(6))
        .shadow(egui::Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(if p.dark { 115 } else { 20 }),
        })
}

/// A row of a popup menu (`.pop button`): text and a tint when hovered; the one in use (*on*) in bold, tinted and
/// checked in violet, as the models panel marks the current model.
pub fn menu_row(ui: &mut Ui, text: &str, on: bool, color: Color32) -> egui::Response {
    let p = theme::pal(ui);
    let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 28.0), Sense::click());
    if r.hovered() || on {
        ui.painter().rect_filled(rect, theme::RADIUS_S, p.hover);
    }
    let font = if on { theme::font_semibold(theme::M) } else { theme::font(theme::M) };
    let g = ui.fonts_mut(|f| f.layout_job(line(text, font, color, rect.width() - 40.0)));
    let y = rect.center().y - g.size().y / 2.0;
    ui.painter().galley(egui::pos2(rect.left() + 10.0, y), g, color);
    if on {
        let c = Rect::from_center_size(egui::pos2(rect.right() - 16.0, rect.center().y), egui::vec2(15.0, 15.0));
        icons::paint(ui, c, "check", 15.0, p.violet);
    }
    if r.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    r
}

/// Equal parts side by side on a tint, the chosen one raised (`.seg`); the value clicked, if any.
pub fn segmented<'a>(ui: &mut Ui, value: &str, choices: &[(&'a str, String)], p: &Palette) -> Option<&'a str> {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 28.0), Sense::hover());
    ui.painter().rect_filled(rect, theme::RADIUS_M, p.hover);
    let inner = rect.shrink(2.0);
    let widths = cell_widths(ui, choices, inner.width());
    let mut picked = None;
    let mut x = inner.left();
    for (i, (v, text)) in choices.iter().enumerate() {
        let cell = Rect::from_min_size(egui::pos2(x, inner.top()), egui::vec2(widths[i], inner.height()));
        x += widths[i] + 2.0;
        // two controls side by side share a parent: their first choice tells their cells apart
        let r = ui.interact(cell, Id::unique(("seg", choices[0].0, i)), Sense::click());
        let on = *v == value;
        if on {
            ui.painter().rect_filled(
                cell.translate(egui::vec2(0.0, 1.0)),
                theme::RADIUS_S,
                Color32::from_black_alpha(46),
            );
            ui.painter().rect_filled(cell, theme::RADIUS_S, p.raised);
        }
        let color = if on || r.hovered() { p.ink } else { p.muted };
        ui.painter().text(cell.center(), egui::Align2::CENTER_CENTER, text, theme::font(theme::S), color);
        if r.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if r.clicked() && !on {
            picked = Some(*v);
        }
    }
    picked
}

/// The widths of a bar's cells: each its text and some room, the space left shared out equally; when the texts do not
/// fit, each in proportion to its text.
fn cell_widths(ui: &Ui, choices: &[(&str, String)], width: f32) -> Vec<f32> {
    let text: Vec<f32> = choices
        .iter()
        .map(|(_, t)| {
            ui.fonts_mut(|f| f.layout_no_wrap(t.clone(), theme::font(theme::S), Color32::WHITE).size().x) + 14.0
        })
        .collect();
    let room = width - 2.0 * (choices.len() as f32 - 1.0);
    let sum: f32 = text.iter().sum();
    if sum <= room {
        let extra = (room - sum) / choices.len() as f32;
        text.iter().map(|w| w + extra).collect()
    } else {
        text.iter().map(|w| w * room / sum).collect()
    }
}

/// The models panel (`.pop.models`): a search, the models, the effort.
fn models_panel(
    ui: &mut Ui,
    model: &str,
    effort: &str,
    efforts: &[&'static str],
    models: &ModelList,
    out: &mut Vec<Action>,
    p: &Palette,
) {
    let find_id = Id::unique("model-find");
    let mut find = ui.ctx().data(|d| d.get_temp::<String>(find_id).unwrap_or_default());
    Frame::new()
        .fill(p.bg)
        .stroke(Stroke::new(1.0, p.hair))
        .corner_radius(CornerRadius::same(theme::RADIUS_S))
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = 16.0;
            let r = ui.add(
                TextEdit::singleline(&mut find)
                    .hint_text(RichText::new("Search models").color(p.faint))
                    .font(theme::font(theme::M))
                    .frame(Frame::new())
                    .margin(Margin::ZERO)
                    .desired_width(f32::INFINITY),
            );
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !find.trim().is_empty() {
                out.push(Action::Model(find.trim().to_string()));
                find.clear();
                ui.close();
            }
        });
    ui.add_space(4.0);
    let q = find.trim().to_lowercase();
    let mut listed = models.models.clone();
    if !model.is_empty() && !listed.iter().any(|m| m == model) {
        listed.insert(0, model.to_string());
    }
    listed.retain(|m| q.is_empty() || m.to_lowercase().contains(&q) || models::label(m).to_lowercase().contains(&q));
    let note = |ui: &mut Ui, text: &str, color: Color32| {
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            ui.add(egui::Label::new(RichText::new(text).font(theme::font(theme::S)).color(color)).wrap());
        });
        ui.add_space(2.0);
    };
    if models.loading {
        note(ui, "Looking for models…", p.faint);
    }
    if let Some(e) = &models.error {
        note(ui, &clip_lines(e, 3), p.red);
    }
    ScrollArea::vertical().id_salt("model-list").max_height(260.0).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for m in &listed {
            // the panel stays open, so the effort can be set next (app.js `pick(row)`); Enter in the search closes
            if menu_row(ui, &models::label(m), m == model, p.ink).on_hover_text(m).clicked() && m != model {
                out.push(Action::Model(m.clone()));
            }
        }
    });
    ui.add_space(6.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, p.hair));
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add_space(6.0);
        ui.label(RichText::new("Reasoning effort").font(theme::font(theme::S)).color(p.faint));
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(6.0);
            let r = ui.add(
                egui::Label::new(RichText::new("Refresh the list").font(theme::font(theme::S)).color(p.faint))
                    .sense(Sense::click()),
            );
            if r.clicked() {
                out.push(Action::RefreshModels);
            }
        });
    });
    ui.add_space(6.0);
    let offered = offered_efforts(effort, efforts);
    let choices: Vec<(&str, String)> = offered.iter().map(|e| (*e, effort_label(e))).collect();
    if let Some(level) = segmented(ui, effort, &choices, p) {
        out.push(Action::Effort(level.to_string()));
    }
    if offered.contains(&"persistent") {
        ui.add_space(6.0);
        note(ui, "Persistent can run for up to 24 hours and may cost more.", p.faint);
    }
    ui.add_space(2.0);
    ui.ctx().data_mut(|d| d.insert_temp(find_id, find));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn efforts_are_named_and_offered_as_on_the_python_page() {
        assert_eq!(effort_label("none"), "Off");
        assert_eq!(effort_label("xhigh"), "Extra high");
        assert_eq!(effort_label("medium"), "Medium");
        let levels = ["low", "medium", "high", "xhigh", "max"];
        assert_eq!(offered_efforts("high", EFFORTS), levels);
        // an effort set elsewhere stays in the bar, in its place among the levels
        assert_eq!(offered_efforts("none", EFFORTS), ["none", "low", "medium", "high", "xhigh", "max"]);
        let native = [EFFORTS, &["persistent"]].concat();
        assert_eq!(offered_efforts("high", &native), [&levels[..], &["persistent"]].concat());
        assert_eq!(offered_efforts("persistent", EFFORTS).last(), Some(&"persistent"));
    }

    /// What *add* paints in a column of *width* points on a screen of the same width.
    fn painted(width: f32, mut add: impl FnMut(&mut Ui)) -> Vec<egui::Shape> {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 600.0));
        let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| add(ui));
        out.textures_delta.clear(); // no renderer takes the font texture here
        out.shapes.into_iter().map(|s| s.shape).collect()
    }

    /// The area painted in *fill*.
    fn filled(shapes: &[egui::Shape], fill: Color32) -> Rect {
        let found = shapes.iter().find_map(|s| match s {
            egui::Shape::Rect(r) if r.fill == fill => Some(r.rect),
            _ => None,
        });
        found.unwrap_or_else(|| panic!("nothing is filled with {fill:?}: {shapes:?}"))
    }

    fn text_color(shapes: &[egui::Shape], start: &str) -> Color32 {
        let found = shapes.iter().find_map(|s| match s {
            egui::Shape::Text(t) if t.galley.text().starts_with(start) => Some(t.galley.job.sections[0].format.color),
            _ => None,
        });
        found.unwrap_or_else(|| panic!("no text {start:?}: {shapes:?}"))
    }

    #[test]
    fn a_message_shows_when_it_was_sent_under_the_pointer() {
        // Upstream 215fb11
        let p = theme::palette(true);
        let sent = 1_767_000_000.0;
        let shown = |pointer: egui::Pos2, at: Option<f64>| {
            let ctx = egui::Context::default();
            let mut texts = vec![];
            for _ in 0..2 {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(760.0, 600.0))),
                    events: vec![egui::Event::PointerMoved(pointer)],
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    user(ui, "hello", None, false, at, &p);
                    ui.add_space(18.0);
                });
                out.textures_delta.clear();
                texts = out.shapes.into_iter().map(|s| s.shape).collect::<Vec<_>>();
            }
            let texts = texts.iter().filter_map(|s| match s {
                egui::Shape::Text(t) => Some((t.galley.text().to_string(), t.visual_bounding_rect())),
                _ => None,
            });
            texts.collect::<Vec<_>>()
        };
        let bubble = shown(egui::pos2(5.0, 500.0), Some(sent));
        assert_eq!(bubble.len(), 1, "nothing without the pointer: {bubble:?}");
        let on = bubble[0].1.center();
        let hovered = shown(on, Some(sent));
        assert_eq!(hovered[1].0, clock(sent));
        assert!(hovered[1].1.top() > hovered[0].1.bottom() && hovered[1].1.right() <= 760.0, "{hovered:?}");
        assert_eq!(shown(hovered[1].1.center(), Some(sent)).len(), 2, "the pointer can go to the time");
        assert_eq!(shown(on, None).len(), 1, "a time that is not known is not shown");
    }

    #[test]
    fn a_notice_is_tinted_and_in_the_middle_as_wide_as_its_words() {
        let p = theme::palette(true);
        let fill = p.bg.lerp_to_gamma(p.amber, 0.13);
        let area = |text: &str| {
            let shapes = painted(760.0, |ui| {
                notice(ui, text, "Sign in…", &p);
            });
            assert_eq!(text_color(&shapes, "No"), p.ink);
            filled(&shapes, fill)
        };
        let short = area("Not signed in.");
        assert!(short.width() < 260.0 && (short.center().x - 380.0).abs() < 1.5, "{short:?}");
        let long = area(&"No key for this service. ".repeat(12));
        assert!(long.width() <= 760.5 && long.height() > short.height() + 15.0, "{long:?}");
    }

    #[test]
    fn a_failed_turn_and_a_retry_have_a_mark_and_calm_text() {
        let p = theme::palette(true);
        let failure = |text: &str, again: Option<Again>| {
            painted(400.0, |ui| {
                note(ui, text, true, again, &p);
            })
        };
        let failed = failure("HTTP 401", None);
        assert_eq!(text_color(&failed, "HTTP 401"), p.ink);
        let area = filled(&failed, p.bg.lerp_to_gamma(p.red, 0.09));
        assert!(area.width() <= 400.5, "{area:?}");
        let long = failure(&"HTTP 502 from the service ".repeat(12), Some(Again::Request));
        assert_eq!(text_color(&long, "Try again"), p.ink);
        let area = filled(&long, p.bg.lerp_to_gamma(p.red, 0.09));
        assert!(area.right() <= 400.5 && area.height() > 60.0, "the reason wraps beside the button: {area:?}");
        let stopped = painted(760.0, |ui| {
            note(ui, "Interrupted", false, None, &p);
        });
        assert_eq!(text_color(&stopped, "Interrupted"), p.faint);
        let retry = painted(760.0, |ui| event(ui, "HTTP 500; retrying in 2s", true, &p));
        assert_eq!(text_color(&retry, "HTTP 500"), p.ink);
        let area = filled(&retry, p.bg.lerp_to_gamma(p.amber, 0.13));
        assert!(area.left() >= 18.0 && area.right() <= 760.5, "{area:?}");
        let long = painted(400.0, |ui| event(ui, &"HTTP 500 again and again ".repeat(12), true, &p));
        let area = filled(&long, p.bg.lerp_to_gamma(p.amber, 0.13));
        assert!(area.right() <= 400.5 && area.height() > 60.0, "a long reason wraps: {area:?}");
    }

    #[test]
    fn a_failed_summary_has_its_own_button_under_the_reason_also_in_a_narrow_window() {
        // Upstream #1537.
        let p = theme::palette(true);
        for width in [320.0, 760.0] {
            let shapes = painted(width, |ui| {
                note(ui, &"The context is full. ".repeat(6), true, Some(Again::Summary), &p);
            });
            let area = filled(&shapes, p.bg.lerp_to_gamma(p.red, 0.09));
            assert!(area.right() <= width + 0.5, "{area:?}");
            let place = |start: &str| {
                let found = shapes.iter().find_map(|s| match s {
                    egui::Shape::Text(t) if t.galley.text().starts_with(start) => Some(t.visual_bounding_rect()),
                    _ => None,
                });
                found.unwrap_or_else(|| panic!("no text {start:?}"))
            };
            let (reason, hint) = (place("The context"), place("Your messages are saved. Retrying may incur charges."));
            let button = place("Retry compaction and continue");
            assert!(reason.bottom() <= hint.top() && hint.bottom() <= button.top(), "{reason:?} {hint:?} {button:?}");
            let edge = shapes.iter().find_map(|s| match s {
                egui::Shape::Rect(r) if r.rect.contains_rect(button) && r.rect != area => Some(r.rect),
                _ => None,
            });
            let edge = edge.unwrap_or_else(|| panic!("the edge of the button is not around its words: {button:?}"));
            assert!(area.contains_rect(edge) && edge.width() > button.width() + 10.0, "{edge:?} {button:?}");
        }
    }

    #[test]
    fn a_sent_message_is_a_bubble_on_the_right_as_wide_as_its_words() {
        let p = theme::palette(true);
        let fill = p.bg.lerp_to_gamma(p.ink, 0.07);
        let bubble = |width: f32, text: &str| {
            let shapes = painted(width, |ui| user(ui, text, None, false, None, &p));
            filled(&shapes, fill)
        };
        let short = bubble(760.0, "Hello");
        assert!(short.width() < 90.0 && (short.right() - 760.0).abs() < 1.5, "{short:?}");
        let words = "many words ".repeat(60);
        let long = bubble(760.0, &words);
        assert!(long.width() <= 608.5 && long.width() > 560.0 && (long.right() - 760.0).abs() < 1.5, "{long:?}");
        assert!(long.height() > short.height(), "long text wraps");
        let narrow = bubble(500.0, &words);
        assert!(narrow.width() > 0.8 * 500.0 && narrow.width() <= 0.92 * 500.0 + 0.5, "{narrow:?}");
    }

    #[test]
    fn a_late_answer_shows_the_questions_over_the_answers() {
        let p = theme::palette(true);
        let shapes =
            painted(760.0, |ui| user(ui, "Reply to 0123456789ab:\nFormat?\nCSV\nName?\na.csv", None, false, None, &p));
        let shown = shapes.iter().find_map(|s| match s {
            egui::Shape::Text(t) => Some(t.galley.clone()),
            _ => None,
        });
        let shown = shown.unwrap();
        assert_eq!(shown.text(), "Format?\nCSV\nName?\na.csv");
        let colors: Vec<Color32> = shown.job.sections.iter().map(|s| s.format.color).collect();
        assert_eq!(colors, [p.muted, p.ink, p.muted, p.ink]);
    }

    #[test]
    fn a_queued_message_has_a_dashed_outline() {
        let p = theme::palette(true);
        let dashes = |tag: Option<&str>| {
            let shapes = painted(760.0, |ui| user(ui, "Hello", tag, false, None, &p));
            shapes.iter().filter(|s| matches!(s, egui::Shape::LineSegment { .. })).count()
        };
        assert_eq!(dashes(None), 0);
        assert!(dashes(Some("Sent while the model worked")) > 10);
    }

    /// The models panel in a closable scope for one frame with *events*: what it asked for, whether it closed, and
    /// the clickable rows the frame laid out (the rows of the model list are 28 points high).
    fn models_frame(ctx: &egui::Context, events: Vec<egui::Event>) -> (Vec<Action>, bool, Vec<Rect>) {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
        let models = ModelList { models: vec!["first-model".into(), "second-model".into()], ..Default::default() };
        let p = theme::palette(true);
        let (mut actions, mut closed) = (vec![], false);
        let mut out = ctx.run_ui(input, |ui| {
            let r = ui.scope_builder(egui::UiBuilder::new().closable(), |ui| {
                models_panel(ui, "first-model", "high", EFFORTS, &models, &mut actions, &p)
            });
            closed = r.response.should_close();
        });
        out.textures_delta.clear(); // no renderer takes the font texture here
        let mut rows: Vec<Rect> = ctx.viewport(|v| {
            let widgets = v.prev_pass.widgets.get_layer(egui::LayerId::background());
            widgets.filter(|w| w.sense.senses_click() && w.rect.height() == 28.0).map(|w| w.rect).collect()
        });
        rows.sort_by(|a, b| a.top().total_cmp(&b.top()));
        (actions, closed, rows)
    }

    #[test]
    fn the_models_panel_warns_about_persistent_where_it_is_offered() {
        let p = theme::palette(true);
        let warns = |efforts: &[&'static str]| {
            let shapes = painted(340.0, |ui| {
                models_panel(ui, "gpt-6.3-astra", "high", efforts, &ModelList::default(), &mut vec![], &p)
            });
            let text = |s: &egui::Shape, start: &str| matches!(s, egui::Shape::Text(t) if t.galley.text() == start);
            let label = shapes.iter().any(|s| text(s, "Persistent"));
            let note = "Persistent can run for up to 24 hours and may cost more.";
            assert_eq!(label, shapes.iter().any(|s| text(s, note)));
            label
        };
        assert!(!warns(EFFORTS));
        assert!(warns(&[EFFORTS, &["persistent"]].concat()));
    }

    #[test]
    fn clicking_a_model_keeps_the_panel_open_for_the_effort() {
        let ctx = egui::Context::default();
        let (_, _, rows) = models_frame(&ctx, vec![]);
        let at = rows[1].center();
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        models_frame(&ctx, vec![egui::Event::PointerMoved(at), button(true)]);
        let (actions, closed, _) = models_frame(&ctx, vec![button(false)]);
        assert_eq!(actions, [Action::Model("second-model".into())]);
        assert!(!closed, "app.js `pick(row)` keeps the picker open so the effort can be set next");
    }
}
