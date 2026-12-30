//! The model's questions over the message box (`#questions`, app.js `questionForm`): one card for each request, one
//! question at a time, with its options and a field for another answer. Nothing is selected for the person.

use super::button;
use super::icons;
use super::theme::{self, Palette};
use super::view::{icon_button, line, Action};
use crate::chat::Chat;
use crate::questions::{Question, Request};
use eframe::egui;
use egui::{Align, Color32, Frame, Id, Key, Margin, Modifiers, Rect, RichText, Sense, Stroke, Ui};

/// What the person has chosen and typed in a card so far.
#[derive(Clone)]
struct Card {
    open: bool,
    /// The question shown.
    at: usize,
    picks: Vec<Option<usize>>,
    typed: Vec<String>,
}

impl Card {
    fn new(request: &Request, open: bool) -> Card {
        let n = request.questions.len();
        Card { open, at: 0, picks: vec![None; n], typed: vec![String::new(); n] }
    }

    /// The answer to question *i*; empty while there is none.
    fn answer(&self, request: &Request, i: usize) -> String {
        match self.picks[i] {
            Some(k) => request.questions[i].options[k].clone(),
            None => self.typed[i].trim().to_string(),
        }
    }

    fn answers(&self, request: &Request) -> Option<Vec<String>> {
        let all: Vec<String> = (0..request.questions.len()).map(|i| self.answer(request, i)).collect();
        all.iter().all(|a| !a.is_empty()).then_some(all)
    }
}

pub fn cards(ui: &mut Ui, chat: &Chat, actions: &mut Vec<Action>) {
    let requests = chat.questions.pending();
    if requests.is_empty() {
        return;
    }
    let p = theme::pal(ui);
    let held = requests.iter().any(|r| r.wait);
    let max = (ui.ctx().content_rect().height() * 0.46).max(120.0);
    egui::ScrollArea::vertical().id_salt("questions").max_height(max).auto_shrink([false, true]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for (i, request) in requests.iter().enumerate() {
            let note = match request.wait {
                true => "Waiting for your answer.",
                false if held => "Waiting for the answer to another question.",
                false if chat.busy() => "Still working. Answer when you can.",
                false => "Answer to continue from here.",
            };
            let drafted = ui.push_id(&request.id, |ui| card(ui, request, i == 0, note, actions, &p)).inner;
            chat.questions.draft(&request.id, drafted);
            ui.add_space(6.0);
        }
    });
    ui.add_space(2.0);
}

/// One request, with *note* on what the model does meanwhile; true when the person has begun to answer it.
fn card(ui: &mut Ui, request: &Request, first: bool, note: &str, actions: &mut Vec<Action>, p: &Palette) -> bool {
    let id = Id::unique(("question", &request.id));
    let mut state = ui.ctx().data(|d| d.get_temp::<Card>(id)).unwrap_or_else(|| Card::new(request, first));
    let count = request.questions.len();
    // an open card has a line on its left and no ground of its own (`.question-card`)
    let open = state.open;
    let margin = if open { Margin { left: 14, ..Margin::ZERO } } else { Margin::symmetric(8, 0) };
    let shown = Frame::new().inner_margin(margin).show(ui, |ui| {
        ui.set_width(ui.available_width());
        head(ui, request, &mut state, p);
        if !state.open {
            return;
        }
        ui.add_space(4.0);
        let at = state.at;
        let enter = options(ui, &request.questions[at], &mut state, at, id, p);
        ui.add_space(6.0);
        let last = at + 1 == count;
        let ready = if last { state.answers(request).is_some() } else { !state.answer(request, at).is_empty() };
        let size = egui::vec2(ui.available_width(), 32.0);
        ui.allocate_ui_with_layout(size, egui::Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let text = match (last, count) {
                (false, _) => "Next",
                (true, 1) => "Send answer",
                (true, _) => "Send answers",
            };
            let go = ui.add_enabled_ui(ready, |ui| button(ui, text, true, p)).inner || (enter && ready);
            if go && last {
                actions.push(Action::Answer(request.id.clone(), state.answers(request)));
            } else if go {
                state.at += 1;
            }
            if button(ui, if count > 1 { "Skip all" } else { "Skip" }, false, p) {
                actions.push(Action::Answer(request.id.clone(), None));
            }
            ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| {
                ui.add_space(8.0);
                ui.label(RichText::new(note).font(theme::font(theme::S)).color(p.muted));
            });
        });
    });
    if open {
        let rect = shown.response.rect;
        ui.painter().vline(rect.left() + 1.0, rect.y_range(), Stroke::new(2.0, p.hair));
    }
    let drafted = (0..count).any(|i| !state.answer(request, i).is_empty());
    ui.ctx().data_mut(|d| d.insert_temp(id, state));
    drafted
}

/// The question, which folds the card, and "‹ 1 / 2 ›" when there are several.
fn head(ui: &mut Ui, request: &Request, state: &mut Card, p: &Palette) {
    let count = request.questions.len();
    let pager = state.open && count > 1;
    let side = if pager { 96.0 } else { 0.0 };
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let width = ui.available_width() - side;
        let title = &request.questions[state.at].title;
        let (left, right) = (22.0, if pager { 4.0 } else { 26.0 });
        let galley = if state.open {
            ui.fonts_mut(|f| f.layout(title.clone(), theme::font_semibold(theme::XL), p.ink, width - left - right))
        } else {
            let answer = state.answer(request, state.at);
            let text = if answer.is_empty() { title.clone() } else { format!("{title} · {answer}") };
            ui.fonts_mut(|f| f.layout_job(line(&text, theme::font(theme::M), p.muted, width - left - right)))
        };
        let (rect, r) = ui.allocate_exact_size(egui::vec2(width, (galley.size().y + 8.0).max(28.0)), Sense::click());
        if r.hovered() {
            ui.painter().rect_filled(rect, theme::RADIUS_M, p.hover);
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        ui.painter().circle_filled(egui::pos2(rect.left() + 11.0, rect.top() + 14.0), 3.0, p.pink);
        let y = if state.open { rect.top() + 4.0 } else { rect.center().y - galley.size().y / 2.0 };
        ui.painter().galley(egui::pos2(rect.left() + left, y), galley, p.ink);
        if !pager {
            let at = egui::pos2(rect.right() - 13.0, rect.top() + 14.0);
            let icon = if state.open { "down" } else { "chev" };
            icons::paint(ui, Rect::from_center_size(at, egui::vec2(14.0, 14.0)), icon, 14.0, p.muted);
        }
        if r.on_hover_text(if state.open { "Hide question" } else { title }).clicked() {
            state.open = !state.open;
        }
        if pager {
            let at = state.at;
            ui.add_enabled_ui(at > 0, |ui| {
                if icon_button(ui, "back", 14.0, 28.0, p.muted, "Previous question").clicked() {
                    state.at -= 1;
                }
            });
            let place = RichText::new(format!("{} / {count}", at + 1)).font(theme::font(theme::S)).color(p.muted);
            ui.add_sized([36.0, 28.0], egui::Label::new(place));
            ui.add_enabled_ui(at + 1 < count, |ui| {
                if icon_button(ui, "chev", 14.0, 28.0, p.muted, "Go to next question").clicked() {
                    state.at += 1;
                }
            });
        }
    });
}

/// A question's options and the field for another answer; true when Enter was pressed in the field.
fn options(ui: &mut Ui, q: &Question, state: &mut Card, at: usize, id: Id, p: &Palette) -> bool {
    for (k, text) in q.options.iter().enumerate() {
        let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), Sense::click());
        let on = state.picks[at] == Some(k);
        choice(ui, rect, Some(k + 1), on, r.hovered(), p);
        let (font, color) = if on { (theme::font_medium(theme::M), p.ink) } else { (theme::font(theme::M), p.soft) };
        let galley = ui.fonts_mut(|f| f.layout_job(line(text, font, color, rect.width() - 60.0)));
        ui.painter().galley(egui::pos2(rect.left() + 30.0, rect.center().y - galley.size().y / 2.0), galley, color);
        if r.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if r.on_hover_text(text).clicked() {
            state.picks[at] = Some(k);
            state.typed[at].clear();
        }
    }
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), Sense::hover());
    let number = (!q.options.is_empty()).then_some(q.options.len() + 1);
    choice(ui, rect, number, !state.typed[at].trim().is_empty(), false, p);
    let hint = if q.options.is_empty() { "Type your answer…" } else { "Something else…" };
    let field = Rect::from_min_max(rect.min + egui::vec2(30.0, 6.0), rect.max - egui::vec2(30.0, 4.0));
    let r = ui.put(
        field,
        egui::TextEdit::singleline(&mut state.typed[at])
            .id(id.with(("other", at)))
            .hint_text(RichText::new(hint).color(p.faint))
            .font(theme::font(theme::M))
            .text_color(p.ink)
            .frame(Frame::new())
            .margin(Margin::ZERO)
            .desired_width(field.width()),
    );
    if r.changed() {
        state.picks[at] = None;
    }
    // Esc folds the card; the message box must not take it as "stop the model"
    if r.lost_focus() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        state.open = false;
    }
    r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
}

/// The ground of an answer's row (`.answer-choice`): its number, and a check when it is the answer.
fn choice(ui: &Ui, rect: Rect, number: Option<usize>, on: bool, hot: bool, p: &Palette) {
    if on || hot {
        ui.painter().rect_filled(rect, theme::RADIUS_M, if on { p.press } else { p.hover });
    }
    if let Some(n) = number {
        let color: Color32 = if on { p.muted } else { p.faint };
        let at = egui::pos2(rect.left() + 15.0, rect.center().y);
        ui.painter().text(at, egui::Align2::CENTER_CENTER, n.to_string(), theme::font(theme::S), color);
    }
    if on {
        let at = egui::pos2(rect.right() - 15.0, rect.center().y);
        icons::paint(ui, Rect::from_center_size(at, egui::vec2(14.0, 14.0)), "check", 14.0, p.ink);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cards of a conversation, drawn without a window; what they show is read from the text they paint.
    struct Screen {
        ctx: egui::Context,
        chat: Chat,
        texts: Vec<(String, egui::Pos2)>,
        actions: Vec<Action>,
        /// Esc reached what is drawn after the cards.
        escape: bool,
    }

    impl Screen {
        fn new(requests: Vec<Request>) -> Screen {
            let ctx = egui::Context::default();
            theme::install_fonts(&ctx);
            egui_extras::install_image_loaders(&ctx);
            let chat = crate::session::tests::with_home(|home| Chat::new_in(home, true));
            requests.into_iter().for_each(|r| chat.questions.restore(r));
            let mut s = Screen { ctx, chat, texts: vec![], actions: vec![], escape: false };
            s.frame(vec![]);
            s.frame(vec![]);
            s
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(700.0, 900.0));
            let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let (chat, actions) = (&self.chat, &mut self.actions);
            let mut escape = false;
            let mut out = self.ctx.run_ui(input, |ui| {
                cards(ui, chat, actions);
                escape |= ui.input(|i| i.key_pressed(Key::Escape));
            });
            self.escape = escape;
            out.textures_delta.clear(); // no renderer takes the font texture here
            self.texts.clear();
            for s in &out.shapes {
                if let egui::Shape::Text(t) = &s.shape {
                    self.texts.push((t.galley.text().to_string(), t.visual_bounding_rect().center()));
                }
            }
        }

        fn click(&mut self, text: &str) {
            let pos = self.texts.iter().find(|t| t.0 == text).unwrap_or_else(|| panic!("{text}: {:?}", self.texts)).1;
            let (button, modifiers) = (egui::PointerButton::Primary, Modifiers::NONE);
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            self.frame(vec![egui::Event::PointerButton { pos, button, pressed: true, modifiers }]);
            self.frame(vec![egui::Event::PointerButton { pos, button, pressed: false, modifiers }]);
            self.frame(vec![egui::Event::PointerGone]);
        }

        fn key(&mut self, key: Key) {
            let (physical_key, repeat, modifiers) = (None, false, Modifiers::NONE);
            self.frame(vec![egui::Event::Key { key, physical_key, pressed: true, repeat, modifiers }]);
        }

        fn shows(&self, text: &str) -> bool {
            self.texts.iter().any(|t| t.0 == text)
        }
    }

    fn request(id: &str, wait: bool, questions: &[(&str, &[&str])]) -> Request {
        let question = |(title, options): &(&str, &[&str])| Question {
            title: title.to_string(),
            options: options.iter().map(|o| o.to_string()).collect(),
        };
        Request { id: id.into(), wait, questions: questions.iter().map(question).collect() }
    }

    #[test]
    fn questions_are_answered_one_after_another_and_sent_together() {
        let mut s = Screen::new(vec![request("a", true, &[("Format?", &["CSV", "JSON"]), ("File name?", &[])])]);
        assert!(s.shows("Format?") && s.shows("1 / 2") && !s.shows("File name?"), "{:?}", s.texts);
        s.click("Next");
        assert!(s.shows("Format?"), "nothing is selected for the person");
        s.click("JSON");
        s.click("Next");
        assert!(s.shows("File name?") && s.shows("2 / 2"), "{:?}", s.texts);
        s.click("Send answers");
        assert!(s.actions.is_empty(), "the second question has no answer yet");
        s.click("Type your answer…");
        s.frame(vec![egui::Event::Text(" demo.json ".into())]);
        s.key(Key::Enter);
        assert_eq!(s.actions, [Action::Answer("a".into(), Some(vec!["JSON".into(), "demo.json".into()]))]);
    }

    #[test]
    fn every_card_says_whether_the_model_waits_for_it() {
        let two: &[(&str, &[&str])] = &[("Format?", &["CSV"]), ("File name?", &[])];
        assert!(Screen::new(vec![request("a", true, two)]).shows("Waiting for your answer."));
        assert!(Screen::new(vec![request("a", false, two)]).shows("Answer to continue from here."));
        // the model is held up by the other card, so this one neither continues nor lets it work
        let mut s = Screen::new(vec![request("a", false, two), request("b", true, &[("B?", &[])])]);
        if !s.shows("Next") {
            s.click("Format?"); // folded: the question the model waits for comes first
        }
        assert!(s.shows("Next") && !s.shows("Answer to continue from here."), "{:?}", s.texts);
        assert!(s.shows("Waiting for the answer to another question."), "{:?}", s.texts);
    }

    #[test]
    fn a_card_with_an_answer_begun_outlives_the_turn() {
        // Upstream #1156: only what the person has begun to answer is kept when the model goes on without them.
        let shared = crate::runtime::agent::Shared::default();
        let mut s = Screen::new(vec![]);
        let ask = |s: &Screen| {
            let args = serde_json::json!({"questions": [{"title": "Format?", "options": ["CSV"]}]});
            crate::runtime::agent::UserInput::call(&*s.chat.questions, &args, &shared).unwrap();
        };
        ask(&s);
        s.frame(vec![]);
        s.frame(vec![]);
        s.click("CSV");
        s.chat.questions.finish_turn(true);
        s.frame(vec![]);
        assert!(s.shows("Format?"), "{:?}", s.texts);
        s.chat.questions.clear();
        ask(&s);
        s.frame(vec![]);
        s.frame(vec![]);
        assert!(s.shows("Format?"));
        s.chat.questions.finish_turn(true);
        s.frame(vec![]);
        assert!(!s.shows("Format?"), "{:?}", s.texts);
    }

    #[test]
    fn a_typed_answer_replaces_the_option_and_escape_only_folds_the_card() {
        let mut s =
            Screen::new(vec![request("a", false, &[("Format?", &["CSV"])]), request("b", false, &[("B?", &[])])]);
        assert!(s.shows("Send answer") && s.shows("Answer to continue from here.") && s.shows("B?"));
        assert!(!s.shows("Type your answer…"), "only the first card is open");
        s.click("CSV");
        s.click("Something else…");
        s.frame(vec![egui::Event::Text("XML".into())]);
        s.key(Key::Escape);
        assert!(!s.escape, "the message box would stop the model");
        s.frame(vec![]);
        assert!(s.shows("Format? · XML") && !s.shows("CSV"), "{:?}", s.texts);
        s.click("Format? · XML");
        s.click("Skip");
        assert_eq!(s.actions, [Action::Answer("a".into(), None)]);
    }
}
