//! Drawing the window.

use gpui_kit::component::TitleBar;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClickEvent, Context, Div, ElementId, FontWeight, Hsla, SharedString, Stateful,
    Window, div, px, svg,
};
use switchyard_core::agent::StepKind;
use switchyard_core::store::{Chat, now};
use switchyard_core::transcript::Block;

use crate::app::App;
use crate::palette as color;

fn icon(name: &str, size: f32, tint: Hsla) -> impl IntoElement + use<> {
    svg()
        .path(SharedString::from(format!("switchyard/{name}.svg")))
        .size(px(size))
        .flex_none()
        .text_color(tint)
}

/// Something that can be clicked, with a hover fill.
fn button(
    id: impl Into<ElementId>,
    cx: &mut Context<App>,
    click: impl Fn(&mut App, &mut Window, &mut Context<App>) + 'static,
) -> Stateful<Div> {
    clickable(id, cx, click).hover(|style| style.bg(color::sel()))
}

/// Something that can be clicked. GPUI allows one hover style, so filled
/// buttons start here and set their own.
fn clickable(
    id: impl Into<ElementId>,
    cx: &mut Context<App>,
    click: impl Fn(&mut App, &mut Window, &mut Context<App>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .flex()
        .items_center()
        .gap_2()
        .rounded(px(8.))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            click(this, window, cx);
        }))
}

fn age(then: i64) -> String {
    match (now() - then).max(0) {
        0..60 => "now".into(),
        seconds @ 60..3600 => format!("{}m", seconds / 60),
        seconds @ 3600..86400 => format!("{}h", seconds / 3600),
        seconds => format!("{}d", seconds / 86400),
    }
}

impl Render for App {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let toggle = button("toggle-sidebar", cx, |this, _, cx| {
            this.sidebar = !this.sidebar;
            cx.notify();
        })
        .p_1()
        .child(icon("sidebar-simple", 18., color::soft()));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(color::bg())
            .text_color(color::ink())
            .font_family(color::SANS)
            .text_size(px(14.))
            .child(
                TitleBar::new()
                    .h(px(44.))
                    .bg(color::bg())
                    .border_color(color::bg())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(toggle)
                            .child(div().font_weight(FontWeight::MEDIUM).child("Switchyard")),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(self.sidebar, |row| row.child(self.sidebar_view(cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .m_2()
                            .mt_0()
                            .when(!self.sidebar, |panel| panel.ml_2())
                            .rounded(px(14.))
                            .border_1()
                            .border_color(color::line())
                            .bg(color::panel())
                            .overflow_hidden()
                            .child(self.chat_view(cx))
                            .when(self.changes_open, |panel| {
                                panel.child(self.changes_view(cx))
                            }),
                    ),
            )
    }
}

impl App {
    fn sidebar_view(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut list = div()
            .id("projects")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_px();
        for project in &self.projects {
            let id = project.id;
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(32.))
                    .px_2()
                    .mt_2()
                    .child(icon("folder-open", 16., color::soft()))
                    .child(div().flex_1().min_w_0().truncate().child(project.name()))
                    .child(
                        button(("new-in", id as u64), cx, move |this, window, cx| {
                            this.new_chat(Some(id), window, cx)
                        })
                        .p_1()
                        .child(icon("plus", 14., color::faint())),
                    ),
            );
            for chat in self.chats.iter().filter(|chat| chat.project_id == id) {
                list = list.child(self.chat_row(chat, cx));
            }
        }
        if self.projects.is_empty() {
            list = list.child(
                div()
                    .px_2()
                    .py_2()
                    .text_color(color::faint())
                    .child("Add a folder to start a chat in it."),
            );
        }
        div()
            .w(px(272.))
            .flex_none()
            .min_h_0()
            .flex()
            .flex_col()
            .px_2()
            .pb_2()
            .child(
                button("new-chat", cx, |this, window, cx| {
                    this.new_chat(None, window, cx)
                })
                .h(px(34.))
                .px_2()
                .child(icon("note-pencil", 17., color::ink()))
                .child("New chat"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .mt_4()
                    .text_color(color::faint())
                    .child("Projects")
                    .child(
                        button("add-folder", cx, |this, window, cx| {
                            this.add_folder(window, cx)
                        })
                        .p_1()
                        .child(icon("folder-plus", 16., color::faint())),
                    ),
            )
            .child(list)
    }

    fn chat_row(&self, chat: &Chat, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = chat.id;
        let waiting = self
            .running
            .as_ref()
            .is_some_and(|run| run.chat == id && !run.approvals.is_empty());
        let working = self.running.as_ref().is_some_and(|run| run.chat == id);
        button(("chat", id as u64), cx, move |this, _, cx| {
            this.open_chat(id, cx)
        })
        .h(px(32.))
        .flex_none()
        .pl(px(32.))
        .pr_2()
        .when(self.current == Some(id), |row| row.bg(color::sel()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(chat.title.clone()),
        )
        .child(if waiting {
            icon("circle-fill", 8., color::wait()).into_any_element()
        } else {
            div()
                .text_size(px(12.))
                .text_color(color::faint())
                .child(if working {
                    "working".to_owned()
                } else {
                    age(chat.updated_at)
                })
                .into_any_element()
        })
    }

    fn chat_view(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let column = || div().w_full().max_w(px(736.)).mx_auto().px_4();
        let view = div().flex_1().min_w_0().flex().flex_col();
        let error = self.error.clone().map(|error| {
            column().pb_2().child(
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .p_3()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(color::del())
                    .child(div().flex_1().min_w_0().child(error))
                    .child(
                        button("dismiss", cx, |this, _, cx| {
                            this.error = None;
                            cx.notify();
                        })
                        .p_1()
                        .child(icon("x", 14., color::soft())),
                    ),
            )
        });
        let Some(chat) = self.chat() else {
            let heading = match self.project_of(self.project) {
                Some(project) => format!("What should change in {}?", project.name()),
                None => "Add a project folder to start".to_owned(),
            };
            return view
                .justify_center()
                .child(
                    column()
                        .pb_6()
                        .text_center()
                        .text_size(px(28.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(heading),
                )
                .children(error)
                .child(column().child(self.composer(cx)))
                .into_any_element();
        };
        let changed = self.changes.get(&chat.id).map(Vec::len);
        let header = div()
            .h(px(52.))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px_4()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(chat.title.clone()),
            )
            .child(
                button("toggle-changes", cx, |this, _, cx| {
                    this.changes_open = !this.changes_open;
                    cx.notify();
                })
                .h(px(30.))
                .px_2()
                .when(self.changes_open, |toggle| toggle.bg(color::sel()))
                .child(icon("git-diff", 16., color::soft()))
                .child("Changes"),
            );
        let mut thread = column().flex().flex_col().gap_3().py_4().text_size(px(15.));
        for (index, block) in self.blocks.iter().enumerate() {
            thread = thread.child(block_view(index, block, self.running_here().is_some()));
        }
        if let Some(count) = changed {
            thread = thread.child(self.changes_card(count, cx));
        }
        view.child(header)
            .child(
                div()
                    .id("thread")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(thread),
            )
            .children(error)
            .child(column().pb_3().child(self.composer(cx)))
            .into_any_element()
    }

    fn composer(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let approval = self
            .running_here()
            .and_then(|running| running.approvals.first())
            .map(|request| (request.verb.clone(), request.subject.clone()));
        let project = self
            .project_of(self.project)
            .map_or_else(|| "No folder".to_owned(), |project| project.name());
        let busy_here = self.running_here().is_some();
        let busy_elsewhere = self.running.is_some() && !busy_here;
        let send = if busy_here {
            clickable("stop", cx, |this, _, cx| this.cancel(cx)).child(icon(
                "stop-fill",
                14.,
                color::panel(),
            ))
        } else {
            clickable("send", cx, |this, window, cx| this.send(window, cx)).child(icon(
                "arrow-up",
                17.,
                color::panel(),
            ))
        }
        .size(px(32.))
        .flex_none()
        .justify_center()
        .rounded_full()
        .bg(color::ink())
        .hover(|style| style.bg(color::soft()))
        .when(busy_elsewhere, |send| send.opacity(0.4));

        div()
            .flex()
            .flex_col()
            .when_some(approval, |stack, (verb, subject)| {
                stack.child(self.approval_bar(verb, subject, project.clone(), cx))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded(px(22.))
                    .bg(color::raised())
                    .border_1()
                    .border_color(color::line())
                    .child(
                        Textarea::new(&self.input)
                            .appearance(false)
                            .bordered(false)
                            .aria_label("Task"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_color(color::soft())
                            .child(div().px_2().child(project))
                            .child(
                                button("approvals", cx, |this, _, cx| this.cycle_approvals(cx))
                                    .h(px(30.))
                                    .px_2()
                                    .child(icon("shield-check", 16., color::soft()))
                                    .child(self.approval_mode.name()),
                            )
                            .child(div().flex_1())
                            .child(icon("circle-fill", 9., color::claude()))
                            .child(div().pr_1().child(if busy_elsewhere {
                                "Busy in another chat"
                            } else {
                                "Claude Code"
                            }))
                            .child(send),
                    ),
            )
    }

    fn approval_bar(
        &self,
        verb: String,
        subject: String,
        project: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .mx_4()
            .p_3()
            .flex()
            .items_center()
            .gap_3()
            .rounded_t(px(16.))
            .bg(color::pop())
            .border_1()
            .border_color(color::wait())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(format!("{verb} this in {project}?"))
                    // The whole command, wrapped: it is what is being approved.
                    .child(
                        div()
                            .id("subject")
                            .max_h(px(160.))
                            .overflow_y_scroll()
                            .font_family(color::MONO)
                            .text_size(px(13.))
                            .child(subject),
                    ),
            )
            .child(
                button("deny", cx, |this, _, cx| this.answer(false, cx))
                    .h(px(32.))
                    .px_3()
                    .border_1()
                    .border_color(color::line())
                    .child("Deny"),
            )
            .child(
                clickable("allow", cx, |this, _, cx| this.answer(true, cx))
                    .h(px(32.))
                    .px_3()
                    .bg(color::ink())
                    .text_color(color::panel())
                    .hover(|style| style.bg(color::soft()))
                    .child("Allow once"),
            )
    }

    fn changes_card(&self, count: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let files = if count == 1 { "file" } else { "files" };
        div()
            .flex()
            .items_center()
            .gap_2()
            .p_3()
            .rounded(px(12.))
            .border_1()
            .border_color(color::line())
            .text_size(px(14.))
            .child(icon("file-code", 18., color::soft()))
            .child(div().flex_1().child(format!("Changed {count} {files}")))
            .child(
                button("undo", cx, |this, _, cx| this.undo(cx))
                    .h(px(30.))
                    .px_2()
                    .child("Undo"),
            )
            .child(
                button("view-changes", cx, |this, _, cx| {
                    this.changes_open = true;
                    cx.notify();
                })
                .h(px(30.))
                .px_2()
                .child("View changes"),
            )
    }

    fn changes_view(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut body = div()
            .id("diffs")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .flex()
            .flex_col()
            .gap_3();
        let changes = self.current.and_then(|id| self.changes.get(&id));
        match changes {
            Some(changes) => {
                for change in changes {
                    let mut file = div()
                        .flex()
                        .flex_col()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(color::line())
                        .overflow_hidden()
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .p_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(change.path.clone()),
                                )
                                .when_some(change.added, |row, n| {
                                    row.child(div().text_color(color::add()).child(format!("+{n}")))
                                })
                                .when_some(change.removed, |row, n| {
                                    row.child(div().text_color(color::del()).child(format!("-{n}")))
                                }),
                        );
                    // Skip the headers git puts before the first hunk.
                    let lines = change
                        .patch
                        .lines()
                        .skip_while(|line| !line.starts_with("@@"));
                    for line in lines.take(400) {
                        let tint = match line.as_bytes().first() {
                            Some(b'+') => color::add(),
                            Some(b'-') => color::del(),
                            Some(b'@') => color::faint(),
                            _ => color::soft(),
                        };
                        file = file.child(
                            div()
                                .px_2()
                                .font_family(color::MONO)
                                .text_size(px(12.))
                                .text_color(tint)
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(line.to_owned()),
                        );
                    }
                    body = body.child(file);
                }
            }
            None => {
                body = body.child(
                    div()
                        .text_color(color::faint())
                        .child("No changes from the last run."),
                )
            }
        }
        div()
            .w(px(440.))
            .flex_none()
            .min_h_0()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(color::line())
            .child(
                div()
                    .h(px(52.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .child(div().font_weight(FontWeight::MEDIUM).child("Changes"))
                    .child(
                        button("close-changes", cx, |this, _, cx| {
                            this.changes_open = false;
                            cx.notify();
                        })
                        .p_1()
                        .child(icon("x", 16., color::soft())),
                    ),
            )
            .child(body)
    }
}

fn block_view(index: usize, block: &Block, live: bool) -> AnyElement {
    match block {
        Block::User { text } => div()
            .flex()
            .justify_end()
            .child(
                div()
                    .max_w(px(560.))
                    .px_4()
                    .py_2()
                    .rounded(px(20.))
                    .bg(color::raised())
                    .child(text.clone()),
            )
            .into_any_element(),
        Block::Text { text, .. } => {
            TextView::markdown(("reply", index), text.clone()).into_any_element()
        }
        Block::Step {
            kind, label, ok, ..
        } => {
            let symbol = match kind {
                StepKind::Command => "terminal-window",
                StepKind::Read | StepKind::Edit => "file-code",
                StepKind::Search => "magnifying-glass",
                StepKind::Web | StepKind::Browser => "browser",
                StepKind::Agent | StepKind::Other => "check",
            };
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(13.))
                .text_color(color::soft())
                .child(icon(symbol, 15., color::faint()))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(color::MONO)
                        .child(label.lines().next().unwrap_or_default().to_owned()),
                )
                .child(match ok {
                    None => div().text_color(color::faint()).child(if live {
                        "running"
                    } else {
                        "stopped"
                    }),
                    Some(true) => div(),
                    Some(false) => div().text_color(color::del()).child("failed"),
                })
                .into_any_element()
        }
        Block::Note { text, error } => div()
            .text_size(px(13.))
            .text_color(if *error { color::del() } else { color::faint() })
            .child(text.clone())
            .into_any_element(),
    }
}
