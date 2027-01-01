//! Drawing the window.

use gpui_kit::component::TitleBar;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, ClickEvent, Context, Div, ElementId, FontWeight, Hsla, SharedString, Stateful,
    Window, div, px, svg,
};
use multiharness_core::activity::Task;
use multiharness_core::agent::StepKind;
use multiharness_core::agent::{Access, Approvals};
use multiharness_core::guard::STALE;
use multiharness_core::store::{Chat, now};
use multiharness_core::transcript::Block;

use crate::anim;
use chrono::{DateTime, Local};
use multiharness_core::agent::AgentKind;

use crate::app::{App, Confirm, Menu, Panel, SwarmMode, duration, installed, is_workspace};
use crate::palette as color;

type Click = Box<dyn Fn(&mut App, &mut Window, &mut Context<App>)>;

fn icon(name: &str, size: f32, tint: Hsla) -> impl IntoElement + use<> {
    svg()
        .path(SharedString::from(format!("multiharness/{name}.svg")))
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
        // Dims while held, so a press is felt before anything happens.
        .active(|style| style.opacity(0.65))
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            click(this, window, cx);
        }))
}

/// A filled button, for the answer a card expects.
fn primary(
    id: &'static str,
    label: &'static str,
    cx: &mut Context<App>,
    click: impl Fn(&mut App, &mut Window, &mut Context<App>) + 'static,
) -> Stateful<Div> {
    clickable(id, cx, click)
        .min_h(px(32.))
        .px_3()
        .bg(color::ink())
        .text_color(color::panel())
        .hover(|style| style.bg(color::soft()))
        .child(label)
}

/// An outlined button, for the other answers.
fn secondary(
    id: &'static str,
    label: &'static str,
    cx: &mut Context<App>,
    click: impl Fn(&mut App, &mut Window, &mut Context<App>) + 'static,
) -> Stateful<Div> {
    button(id, cx, click)
        .min_h(px(32.))
        .px_3()
        .border_1()
        .border_color(color::line())
        .child(label)
}

/// A card that sits on top of the message box.
fn card(edge: Hsla) -> Div {
    div()
        .mx_4()
        .mb_1()
        .p_3()
        .flex()
        .flex_col()
        .gap_2()
        .rounded(px(12.))
        .bg(color::pop())
        .border_1()
        .border_color(edge)
}

/// A row of a card's buttons, which wraps on a narrow window.
fn actions() -> Div {
    div()
        .flex()
        .flex_wrap()
        .justify_end()
        .items_center()
        .gap_2()
}

/// Dims the window behind a dialog. Stops short of the title bar, so the
/// window can still be moved and closed.
fn modal(shade: &'static str, appear: &'static str, dialog: Div) -> Div {
    div()
        .absolute()
        .top(px(44.))
        .left_0()
        .right_0()
        .bottom_0()
        .occlude()
        .child(anim::fade(
            shade,
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui_kit::rgba(0x0000_0099))
                .child(anim::appear(appear, dialog)),
        ))
}

/// The box a dialog is written in, with its title and words.
fn dialog(title: String, words: String) -> Div {
    div()
        .w(px(380.))
        .max_w_full()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded(px(16.))
        .bg(color::pop())
        .border_1()
        .border_color(color::line())
        .child(
            div()
                .text_size(px(18.))
                .font_weight(FontWeight::MEDIUM)
                .child(title),
        )
        .child(div().text_color(color::soft()).child(words))
}

/// The colour that marks a mode.
fn mode_tint(mode: Approvals) -> Hsla {
    match mode {
        Approvals::Plan => color::plan(),
        Approvals::FullAccess => color::del(),
        _ => color::wait(),
    }
}

/// The small tag on a step that says how it was let through, or not.
fn access_tag(access: Access) -> impl IntoElement {
    let (words, tint) = match access {
        Access::PendingApproval => ("waiting for approval", color::wait()),
        Access::Approved => ("approved", color::add()),
        Access::Denied => ("denied", color::del()),
        Access::Auto => ("ran without asking", color::soft()),
        Access::Blocked => ("blocked", color::del()),
    };
    div()
        .flex_none()
        .px_1()
        .rounded(px(4.))
        .border_1()
        .border_color(tint.opacity(0.4))
        .font_family(color::SANS)
        .text_size(px(11.))
        .text_color(tint)
        .child(words)
}

/// "Today", "Yesterday" or the date, in local time.
fn day_name(then: i64) -> String {
    let Some(date) = DateTime::from_timestamp(then, 0) else {
        return "Earlier".to_owned();
    };
    let date = date.with_timezone(&Local).date_naive();
    match (Local::now().date_naive() - date).num_days() {
        0 => "Today".to_owned(),
        1 => "Yesterday".to_owned(),
        _ => date.format("%e %B %Y").to_string().trim().to_owned(),
    }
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = f32::from(window.viewport_size().width);
        self.sidebar_width = (width * 0.22).clamp(200., 272.);
        self.panel_width = (width * 0.36).clamp(280., 440.);
        // On a narrow window an open panel takes the sidebar's place.
        let show_sidebar = self.sidebar && (width >= 1000. || self.panel.is_none());
        let toggle = button("toggle-sidebar", cx, |this, _, cx| {
            this.sidebar = !this.sidebar;
            cx.notify();
        })
        .occlude()
        .p_1()
        .child(icon("sidebar-simple", 18., color::soft()));
        div()
            .relative()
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
                            .child(div().font_weight(FontWeight::MEDIUM).child("MultiHarness"))
                            .when_some(self.update.as_ref(), |bar, update| {
                                let words = self
                                    .update_note
                                    .clone()
                                    .unwrap_or_else(|| format!("Update to {}", update.version));
                                bar.child(
                                    button("update", cx, |this, _, cx| {
                                        this.update_popup = true;
                                        cx.notify();
                                    })
                                    .occlude()
                                    .px_2()
                                    .text_color(color::claude())
                                    .child(words),
                                )
                            })
                            .when_some(
                                self.update_note.clone().filter(|_| self.update.is_none()),
                                |bar, note| bar.child(div().text_color(color::soft()).child(note)),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(anim::slide(
                        "sidebar",
                        show_sidebar,
                        self.sidebar_width,
                        self.sidebar_view(cx),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .m_2()
                            .mt_0()
                            .when(!show_sidebar, |panel| panel.ml_2())
                            .rounded(px(14.))
                            .border_1()
                            .border_color(color::line())
                            .bg(color::panel())
                            .overflow_hidden()
                            .child(self.chat_view(cx))
                            .when_some(self.panel, |row, panel| match panel {
                                Panel::Changes => row.child(anim::slide(
                                    "changes",
                                    true,
                                    self.panel_width,
                                    self.changes_view(cx),
                                )),
                                Panel::Activity => row.child(anim::slide(
                                    "activity",
                                    true,
                                    self.panel_width,
                                    self.activity_view(cx),
                                )),
                            }),
                    ),
            )
            .children(self.update_popup_view(cx))
            .children(self.confirm_view(cx))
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
        let (made, opened): (Vec<_>, Vec<_>) =
            self.projects.iter().partition(|p| is_workspace(&p.path));
        let mut place = 0;
        for project in opened {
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
                let row = self.chat_row(chat, cx);
                list = list.child(anim::cascade(format!("row-{}", chat.id), place, row));
                place += 1;
            }
        }
        // Chats in made folders are listed by day. They are already newest first.
        let mut day = String::new();
        for chat in &self.chats {
            if !made.iter().any(|p| p.id == chat.project_id) {
                continue;
            }
            let heading = day_name(chat.updated_at);
            if heading != day {
                day.clone_from(&heading);
                list = list.child(
                    div()
                        .flex_none()
                        .px_2()
                        .mt_3()
                        .mb_1()
                        .text_size(px(12.))
                        .text_color(color::faint())
                        .child(heading),
                );
            }
            let row = self.chat_row(chat, cx);
            list = list.child(anim::cascade(format!("made-{}", chat.id), place, row));
            place += 1;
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
            .w(px(self.sidebar_width))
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
            if working {
                anim::spinner(format!("chat-busy-{id}"), 13., color::claude()).into_any_element()
            } else {
                div()
                    .text_size(px(12.))
                    .text_color(color::faint())
                    .child(age(chat.updated_at))
                    .into_any_element()
            }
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
                None => "What are we working on?".to_owned(),
            };
            return view
                .justify_center()
                .child(anim::appear(
                    format!("heading-{heading}"),
                    column()
                        .pb_6()
                        .text_center()
                        .text_size(px(28.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(heading.clone()),
                ))
                .children(error)
                .child(anim::appear(
                    "first-composer",
                    column().child(self.composer(cx)),
                ))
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
            .child(self.header_tools(cx));
        let mut thread = column().flex().flex_col().gap_3().py_4().text_size(px(15.));
        for (index, block) in self.blocks.iter().enumerate() {
            thread = thread.child(anim::appear(
                format!("block-{}-{index}", chat.id),
                self.block_view(index, block, cx),
            ));
        }
        thread = thread.children(self.status_view());
        if let Some(count) = changed {
            thread = thread.child(anim::appear(
                format!("changed-{}", chat.id),
                self.changes_card(count, cx),
            ));
        }
        // A card above the message box shortens the thread. If its end was in
        // view, keep it there.
        let end = self.scroll.max_offset().y;
        if self.scroll.offset().y <= px(1.) - end {
            self.scroll.scroll_to_bottom();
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
            .map(|request| ApprovalCard {
                id: request.id.clone(),
                verb: request.verb.clone(),
                subject: request.subject.clone(),
                detail: request.detail.clone(),
            });
        let project = self
            .project_of(self.project)
            .map_or_else(|| "New folder".to_owned(), |project| project.name());
        let model = self
            .model
            .as_ref()
            .and_then(|value| self.models.iter().find(|m| &m.value == value))
            .map_or_else(|| "Default model".to_owned(), |m| m.name.clone());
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
            .children(
                self.menus(cx)
                    .map(|menu| anim::appear(format!("menu-{}", self.menu_key()), menu)),
            )
            .when_some(self.worktree_bar(cx), |stack, bar| stack.child(bar))
            .when_some(self.stale_card(cx), |stack, stale| {
                stack.child(anim::appear("stale", stale))
            })
            .when_some(self.plan_bar(cx), |stack, bar| {
                stack.child(anim::appear("plan-ready", bar))
            })
            .when_some(approval, |stack, request| {
                stack.child(anim::appear(
                    format!("approval-{}", request.id),
                    self.approval_bar(request, &project, cx),
                ))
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
                    .border_color(mode_tint(self.approval_mode).opacity(0.35))
                    .child(
                        Textarea::new(&self.input)
                            .appearance(false)
                            .bordered(false)
                            .aria_label("Task"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .text_color(color::soft())
                            .child(
                                button("folder", cx, |this, _, cx| {
                                    this.toggle_menu(Menu::Folders, cx)
                                })
                                .h(px(30.))
                                .px_1()
                                .gap_1()
                                .child(icon("folder", 16., color::soft()))
                                .child(div().max_w(px(110.)).truncate().child(project.clone())),
                            )
                            .child(self.mode_control(cx))
                            .child(
                                button("commands", cx, |this, _, cx| {
                                    this.toggle_menu(Menu::Commands, cx)
                                })
                                .h(px(30.))
                                .px_1()
                                .gap_1()
                                .child(icon("command", 16., color::soft()))
                                .child("Commands"),
                            )
                            .child(
                                button("swarm", cx, |this, _, cx| {
                                    this.toggle_menu(Menu::Swarm, cx)
                                })
                                .h(px(30.))
                                .px_1()
                                .gap_1()
                                .when(self.swarm != SwarmMode::Off, |b| b.bg(color::sel()))
                                .child(icon("robot", 16., color::soft()))
                                .child(self.swarm.name()),
                            )
                            // One group, so that Send never wraps away from the model.
                            .child(
                                div()
                                    .ml_auto()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        button("agent", cx, |this, _, cx| {
                                            this.toggle_menu(Menu::Agents, cx)
                                        })
                                        .h(px(30.))
                                        .px_1()
                                        .gap_1()
                                        .child(icon("circle-fill", 9., color::claude()))
                                        .child(self.agent.name()),
                                    )
                                    .child(if busy_elsewhere {
                                        div()
                                            .pr_1()
                                            .child("Busy in another chat")
                                            .into_any_element()
                                    } else {
                                        button("model", cx, |this, _, cx| {
                                            this.toggle_menu(Menu::Models, cx)
                                        })
                                        .h(px(30.))
                                        .px_1()
                                        .gap_1()
                                        .child(icon("cpu", 16., color::soft()))
                                        .child(model)
                                        .into_any_element()
                                    })
                                    .child(send),
                            ),
                    ),
            )
    }

    /// The three modes side by side, with the one in use filled.
    fn mode_control(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut control = div()
            .flex()
            .flex_none()
            .items_center()
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(10.))
            .border_1()
            .border_color(color::line());
        for (mode, id, label) in [
            (Approvals::Plan, "mode-plan", "Plan"),
            (Approvals::AskFirst, "mode-limited", "Limited"),
            (Approvals::FullAccess, "mode-full", "Full"),
        ] {
            let chosen = self.approval_mode == mode;
            let click = move |this: &mut App, _: &mut Window, cx: &mut Context<App>| {
                this.choose_mode(mode, cx)
            };
            let segment = if chosen {
                let tint = mode_tint(mode);
                clickable(id, cx, click)
                    .bg(tint.opacity(0.2))
                    .text_color(tint)
            } else {
                button(id, cx, click)
            };
            control = control.child(segment.h(px(24.)).px_2().text_size(px(13.)).child(label));
        }
        control
    }

    /// Offers to carry out the plan just made.
    fn plan_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.plan_ready() {
            return None;
        }
        let mut buttons = actions()
            .child(secondary(
                "plan-limited",
                "Limited access",
                cx,
                |this, window, cx| this.approve_plan(Approvals::AskFirst, window, cx),
            ))
            .child(secondary(
                "plan-full",
                "Full access",
                cx,
                |this, window, cx| this.approve_plan(Approvals::FullAccess, window, cx),
            ));
        let mut bar = card(color::plan()).child("Plan ready. Approve and run it with:");
        if let Some(file) = self.plan_file() {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            bar = bar.child(
                div()
                    .text_size(px(13.))
                    .text_color(color::soft())
                    .child(format!("Saved to plans/{name}")),
            );
            buttons = buttons.child(secondary("plan-open", "Open plan", cx, |this, _, cx| {
                this.open_plan(cx)
            }));
        }
        Some(bar.child(buttons))
    }

    /// Says a write was blocked because the files moved on, and what can be done.
    fn stale_card(&self, cx: &mut Context<Self>) -> Option<Div> {
        let stale = self.stale_here()?;
        let mut changed = div()
            .id("stale-files")
            .max_h(px(140.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .font_family(color::MONO)
            .text_size(px(12.))
            .text_color(color::soft());
        for file in &stale.files {
            changed = changed.child(
                div()
                    .flex_none()
                    .child(format!("{} {}", file.status, file.path)),
            );
        }
        if !stale.commits.is_empty() {
            changed = changed.child(
                div()
                    .flex_none()
                    .mt_1()
                    .text_color(color::faint())
                    .child("Commits"),
            );
            for commit in &stale.commits {
                changed = changed.child(div().flex_none().child(commit.clone()));
            }
        }
        let buttons = actions()
            .child(primary(
                "stale-reanalyze",
                "Re-analyze & refresh plan (recommended)",
                cx,
                |this, window, cx| this.reanalyze(window, cx),
            ))
            .child(secondary(
                "stale-worktree",
                "Run in separate worktree",
                cx,
                |this, window, cx| this.run_in_worktree(window, cx),
            ))
            .child(secondary(
                "stale-force",
                "Force apply",
                cx,
                |this, _, cx| this.force_apply(cx),
            ))
            .child(
                button("stale-dismiss", cx, |this, _, cx| this.dismiss_stale(cx))
                    .min_h(px(32.))
                    .px_2()
                    .text_color(color::faint())
                    .child("Dismiss"),
            );
        Some(
            card(color::wait())
                .child("The files changed after the plan was made, so the write was blocked.")
                .child(
                    div()
                        .font_family(color::MONO)
                        .text_size(px(11.))
                        .text_color(color::wait())
                        .child(STALE),
                )
                .child(changed)
                .child(buttons),
        )
    }

    /// While a chat works in its own copy, says where and how to bring it back.
    fn worktree_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let path = self.worktree_here()?;
        if self.running_here().is_some() {
            return None;
        }
        let buttons = actions()
            .child(secondary(
                "worktree-apply",
                "Apply to project",
                cx,
                |this, _, cx| this.apply_worktree(cx),
            ))
            .child(secondary(
                "worktree-discard",
                "Discard",
                cx,
                |this, _, cx| this.discard_worktree(cx),
            ));
        Some(
            card(color::line())
                .child(
                    div()
                        .text_size(px(13.))
                        .child(format!("Working in a separate copy: {}", path.display())),
                )
                .child(buttons),
        )
    }

    /// Asks before something that is hard to take back.
    fn confirm_view(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (title, words, yes) = match self.confirm? {
            Confirm::FullAccess { .. } => (
                "Enable Full access?",
                "Commands, edits and outside calls will run without asking for your approval. \
                 Each one is listed in the chat, and Stop interrupts the run.",
                "Confirm & Enable Full Access",
            ),
            Confirm::ForceApply => (
                "Apply over the changed files?",
                "The edits will be applied against the files as they are now, including what \
                 changed after the plan was made.",
                "Force apply",
            ),
            Confirm::Discard => (
                "Discard the separate copy?",
                "Changes in the copy that were not applied to the project will be lost.",
                "Discard",
            ),
        };
        let buttons = actions()
            .child(secondary("confirm-no", "Cancel", cx, |this, _, cx| {
                this.confirm_no(cx)
            }))
            .child(primary("confirm-yes", yes, cx, |this, window, cx| {
                this.confirm_yes(window, cx)
            }));
        let dialog = dialog(title.to_owned(), words.to_owned()).child(buttons);
        Some(modal("confirm-shade", "confirm-card", dialog))
    }

    /// Changes when another menu opens, so that it animates in too.
    fn menu_key(&self) -> u8 {
        match self.menu {
            Some(Menu::Folders) => 1,
            Some(Menu::Models) => 2,
            Some(Menu::Agents) => 3,
            Some(Menu::Swarm) => 4,
            _ => 0,
        }
    }

    fn update_popup_view(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.update_popup {
            return None;
        }
        let note = self.update_note.clone();
        let (title, words) = match (&self.update, &note) {
            (Some(found), None) => (
                format!("MultiHarness {} is out", found.version),
                format!("You have {}.", env!("CARGO_PKG_VERSION")),
            ),
            (Some(found), Some(note)) => (format!("Updating to {}", found.version), note.clone()),
            (None, Some(note)) => ("Update ready".to_owned(), note.clone()),
            (None, None) => return None,
        };
        let later = |label: &'static str, cx: &mut Context<App>| {
            button("update-later", cx, |this, _, cx| {
                this.update_popup = false;
                cx.notify();
            })
            .h(px(34.))
            .px_3()
            .text_color(color::soft())
            .child(label)
        };
        let main =
            |label: &'static str, cx: &mut Context<App>, click: fn(&mut App, &mut Context<App>)| {
                clickable("update-main", cx, move |this, _, cx| click(this, cx))
                    .h(px(34.))
                    .px_3()
                    .bg(color::ink())
                    .text_color(color::bg())
                    .hover(|style| style.opacity(0.85))
                    .child(label)
            };
        let mut buttons = div().flex().justify_end().items_center().gap_2();
        buttons = match (&self.update, &note) {
            (Some(_), None) => {
                buttons
                    .child(later("Later", cx))
                    .child(main("Update now", cx, App::install_update))
            }
            (Some(_), Some(_)) => buttons
                .child(anim::spinner("update-spinner", 18., color::claude()))
                .child(later("Hide", cx)),
            _ if self.restart.is_some() => {
                buttons
                    .child(later("Later", cx))
                    .child(main("Restart now", cx, App::restart_app))
            }
            _ => buttons.child(later("Close", cx)),
        };
        let dialog = dialog(title, words).child(buttons);
        Some(modal("update-shade", "update-card", dialog))
    }

    fn header_tools(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let busy = self
            .current
            .and_then(|chat| self.tasks.get(&chat))
            .map_or(0, |tasks| tasks.iter().filter(|t| t.ok.is_none()).count());
        let tool = |id: &'static str,
                    name: &'static str,
                    cx: &mut Context<App>,
                    click: fn(&mut App, &mut Context<App>)| {
            button(id, cx, move |this, _, cx| click(this, cx))
                .size(px(30.))
                .justify_center()
                .child(icon(name, 16., color::soft()))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .child(tool("open-folder", "folder-open", cx, App::open_folder))
            .child(tool("terminal", "terminal-window", cx, App::open_terminal))
            .child(tool("copy", "copy", cx, App::copy_reply))
            .child(
                button("toggle-activity", cx, |this, _, cx| {
                    this.toggle_panel(Panel::Activity, cx)
                })
                .h(px(30.))
                .px_2()
                .when(self.panel == Some(Panel::Activity), |b| b.bg(color::sel()))
                .child(icon("pulse", 16., color::soft()))
                .child(if busy > 0 {
                    format!("{busy} running")
                } else {
                    "Activity".to_owned()
                }),
            )
            .child(
                button("toggle-changes", cx, |this, _, cx| {
                    this.toggle_panel(Panel::Changes, cx)
                })
                .h(px(30.))
                .px_2()
                .when(self.panel == Some(Panel::Changes), |b| b.bg(color::sel()))
                .child(icon("git-diff", 16., color::soft()))
                .child("Changes"),
            )
    }

    /// The list above the message box: commands, folders or models.
    fn menus(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = |id: (&'static str, usize), cx: &mut Context<App>, click: Click| {
            button(id, cx, move |this, window, cx| click(this, window, cx))
                .flex_none()
                .min_h(px(30.))
                .px_2()
        };
        let mut rows: Vec<AnyElement> = Vec::new();
        let commands = self.suggestions(cx);
        if !commands.is_empty() {
            for (index, command) in commands.into_iter().enumerate() {
                let name = command.name.clone();
                rows.push(
                    row(
                        ("command", index),
                        cx,
                        Box::new(move |this, window, cx| this.pick_command(&name, window, cx)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(color::MONO)
                            .text_size(px(13.))
                            .child(format!("/{} {}", command.name, command.hint)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(color::faint())
                            .child(command.description),
                    )
                    .into_any_element(),
                );
            }
        } else {
            match self.menu? {
                Menu::Commands => rows.push(
                    div()
                        .p_2()
                        .text_color(color::faint())
                        .child("Commands appear once Claude Code has started in a folder. Other CLIs list none.")
                        .into_any_element(),
                ),
                Menu::Folders => {
                    rows.push(
                        row(
                            ("folder-new", 0),
                            cx,
                            Box::new(|this, _, cx| this.choose_project(None, cx)),
                        )
                        .child(icon("plus", 14., color::soft()))
                        .child("New folder in MultiHarness")
                        .into_any_element(),
                    );
                    let opened = self.projects.iter().filter(|p| !is_workspace(&p.path));
                    for (index, project) in opened.enumerate() {
                        let id = project.id;
                        rows.push(
                            row(
                                ("folder-pick", index),
                                cx,
                                Box::new(move |this, _, cx| this.choose_project(Some(id), cx)),
                            )
                            .child(icon("folder", 14., color::soft()))
                            .child(project.name())
                            .into_any_element(),
                        );
                    }
                    rows.push(
                        row(
                            ("folder-open-other", 0),
                            cx,
                            Box::new(|this, window, cx| {
                                this.menu = None;
                                this.add_folder(window, cx)
                            }),
                        )
                        .child(icon("folder-plus", 14., color::soft()))
                        .child("Open a folder…")
                        .into_any_element(),
                    );
                }
                Menu::Agents => {
                    for (index, kind) in AgentKind::ALL.into_iter().enumerate() {
                        let note = match installed(kind) {
                            Some(_) if kind == self.agent => "in use",
                            Some(_) => "",
                            None => "not installed",
                        };
                        rows.push(
                            row(
                                ("agent-pick", index),
                                cx,
                                Box::new(move |this, _, cx| this.choose_agent(kind, cx)),
                            )
                            .child(div().flex_1().child(kind.name()))
                            .child(div().text_color(color::faint()).child(note))
                            .into_any_element(),
                        );
                    }
                }
                Menu::Swarm => {
                    let modes = [SwarmMode::Off, SwarmMode::Auto, SwarmMode::All]
                        .into_iter()
                        .chain(AgentKind::ALL.map(SwarmMode::Only));
                    for (index, mode) in modes.enumerate() {
                        let absent = matches!(mode, SwarmMode::Only(k) if installed(k).is_none());
                        rows.push(
                            row(
                                ("swarm-pick", index),
                                cx,
                                Box::new(move |this, _, cx| this.choose_swarm(mode, cx)),
                            )
                            .child(div().flex_1().child(mode.name()))
                            .child(div().text_color(color::faint()).child(if absent {
                                "not installed"
                            } else if mode == self.swarm {
                                "on"
                            } else {
                                ""
                            }))
                            .into_any_element(),
                        );
                    }
                    rows.push(
                        row(
                            ("swarm-isolate", 0),
                            cx,
                            Box::new(|this, _, cx| this.toggle_isolation(cx)),
                        )
                        .child(div().flex_1().child("Separate worktree for swarm runs"))
                        .child(
                            div()
                                .text_color(color::faint())
                                .child(if self.isolate_swarm { "on" } else { "off" }),
                        )
                        .into_any_element(),
                    );
                }
                Menu::Models => {
                    let choices = std::iter::once((None, "Default model".to_owned())).chain(
                        self.models
                            .iter()
                            .filter(|m| m.value != "default")
                            .map(|m| (Some(m.value.clone()), m.name.clone())),
                    );
                    for (index, (value, name)) in choices.enumerate() {
                        let chosen = value == self.model;
                        rows.push(
                            row(
                                ("model-pick", index),
                                cx,
                                Box::new(move |this, _, cx| this.choose_model(value.clone(), cx)),
                            )
                            .child(div().flex_1().child(name))
                            .when(chosen, |r| r.child(icon("check", 14., color::soft())))
                            .into_any_element(),
                        );
                    }
                }
            }
        }
        Some(
            div()
                .id("menu")
                .mb_2()
                .p_1()
                .max_h(px(280.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .rounded(px(12.))
                .bg(color::pop())
                .border_1()
                .border_color(color::line())
                .children(rows)
                .into_any_element(),
        )
    }

    fn activity_view(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tasks: &[Task] = self
            .current
            .and_then(|chat| self.tasks.get(&chat))
            .map_or(&[], Vec::as_slice);
        let mut body = div()
            .id("tasks")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .pb_3()
            .flex()
            .flex_col()
            .gap_1();
        type Wanted = fn(&Task) -> bool;
        let sections: [(&str, Wanted); 3] = [
            ("Running", |t| t.ok.is_none()),
            ("Subagents", |t| t.ok.is_some() && t.agent.is_some()),
            ("Commands", |t| t.ok.is_some() && t.agent.is_none()),
        ];
        for (title, wanted) in sections {
            let mut found = tasks.iter().filter(|t| wanted(t)).rev().peekable();
            if found.peek().is_none() {
                continue;
            }
            body = body.child(div().mt_2().text_color(color::faint()).child(title));
            for task in found.take(50) {
                body = body.child(anim::appear(
                    format!("task-{title}-{}", task.id),
                    self.task_view(task, cx),
                ));
            }
        }
        if tasks.is_empty() {
            body = body.child(
                div()
                    .text_color(color::faint())
                    .child("Commands and subagents show here as Claude runs them."),
            );
        }
        side_panel("Activity", self.panel_width, cx).child(body)
    }

    fn task_view(&self, task: &Task, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = task.id.clone();
        let open = self.expanded.contains(&task.id);
        let state = match task.ok {
            None if task.background => ("in background", color::wait()),
            None => ("running", color::wait()),
            Some(true) => ("done", color::add()),
            Some(false) => ("stopped", color::del()),
        };
        let symbol = if task.agent.is_some() {
            "robot"
        } else {
            "terminal-window"
        };
        let now = task
            .ok
            .is_none()
            .then(|| task.notes.last().cloned())
            .flatten();
        let mut card = div()
            .flex()
            .flex_col()
            .rounded(px(10.))
            .border_1()
            .border_color(color::line())
            .child(
                button(
                    SharedString::from(format!("task-{}", task.id)),
                    cx,
                    move |this, _, cx| this.toggle_expanded(&id, cx),
                )
                .p_2()
                .child(icon(symbol, 15., color::soft()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.))
                        .child(task.label.lines().next().unwrap_or_default().to_owned()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(state.1)
                        .child(format!("{} {}", state.0, duration(task.elapsed()))),
                ),
            )
            .children(now.map(|line| {
                div()
                    .px_2()
                    .pb_2()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(color::faint())
                    .child(line)
            }));
        if open {
            let mut detail = task.label.clone();
            if let Some(agent) = &task.agent {
                detail = format!("{agent}: {detail}");
            }
            for note in &task.notes {
                detail.push_str("\n· ");
                detail.push_str(note);
            }
            if !task.output.is_empty() {
                detail.push_str("\n\n");
                detail.push_str(&task.output);
            }
            card = card.child(details(format!("task-detail-{}", task.id), detail));
        }
        card
    }

    /// What Claude is doing right now, with anything it has running.
    fn status_view(&self) -> Option<AnyElement> {
        let running = self.running_here()?;
        let tasks: Vec<&Task> = self
            .tasks
            .get(&running.chat)
            .into_iter()
            .flatten()
            .filter(|t| t.ok.is_none())
            .collect();
        let writing = matches!(self.blocks.last(), Some(Block::Text { open: true, .. }));
        let doing = self.blocks.iter().rev().find_map(|block| match block {
            Block::Step {
                kind,
                label,
                ok: None,
                ..
            } => Some(format!("{} {}", verb(*kind), first_line(label, 60))),
            _ => None,
        });
        let words = if !running.approvals.is_empty() {
            "Waiting for your approval".to_owned()
        } else if let Some(doing) = doing {
            doing
        } else if writing {
            "Writing".to_owned()
        } else {
            "Thinking".to_owned()
        };
        let agents = tasks.iter().filter(|t| t.agent.is_some()).count();
        let mut counts = duration(running.started.elapsed());
        for (count, one, many) in [
            (agents, "subagent", "subagents"),
            (tasks.len() - agents, "command", "commands"),
        ] {
            if count > 0 {
                let name = if count == 1 { one } else { many };
                counts.push_str(&format!(" \u{b7} {count} {name}"));
            }
        }
        let mut status = div().flex().flex_col().gap_1().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(13.))
                .child(anim::spinner("status-spinner", 16., color::claude()))
                .child(anim::shimmer(
                    "status-words",
                    format!("{words}\u{2026}"),
                    color::claude(),
                ))
                .child(
                    div()
                        .flex_none()
                        .text_color(color::faint())
                        .child(format!("({counts})")),
                ),
        );
        for (index, task) in tasks.iter().enumerate() {
            let now = task.notes.last().map_or_else(String::new, |note| {
                format!(" \u{b7} {}", first_line(note, 50))
            });
            status = status.child(anim::appear(
                format!("live-{}", task.id),
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl_6()
                    .text_size(px(12.))
                    .font_family(color::MONO)
                    .text_color(color::soft())
                    .child(anim::breathing(format!("live-dot-{index}"), color::wait()))
                    .child(div().min_w_0().truncate().child(format!(
                        "{}({}){now}",
                        task.agent.as_deref().unwrap_or("Bash"),
                        first_line(&task.label, 50),
                    )))
                    .child(
                        div()
                            .flex_none()
                            .text_color(color::faint())
                            .child(duration(task.elapsed())),
                    ),
            ));
        }
        // Until the reply starts, and while it is being written.
        if running.approvals.is_empty() {
            status = status.child(anim::dots("generating", color::claude()));
        }
        Some(status.into_any_element())
    }

    fn block_view(&self, index: usize, block: &Block, cx: &mut Context<Self>) -> AnyElement {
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
                id,
                kind,
                label,
                ok,
                output,
                access,
            } => {
                let step = StepBlock {
                    index,
                    id,
                    kind: *kind,
                    label,
                    ok: *ok,
                    output,
                    access: *access,
                };
                self.step_view(step, cx)
            }
            Block::Note { text, error } => div()
                .text_size(px(13.))
                .text_color(if *error { color::del() } else { color::faint() })
                .child(text.clone())
                .into_any_element(),
        }
    }

    /// A tool call as Claude Code prints it: a dot, the call, then its result.
    fn step_view(&self, block: StepBlock, cx: &mut Context<Self>) -> AnyElement {
        let StepBlock {
            index,
            id,
            kind,
            label,
            ok,
            output,
            access,
        } = block;
        let live = ok.is_none() && self.running_here().is_some();
        let dot = if live {
            anim::breathing(format!("dot-{index}"), color::wait()).into_any_element()
        } else {
            div()
                .size(px(8.))
                .flex_none()
                .rounded_full()
                .bg(match ok {
                    Some(true) => color::add(),
                    Some(false) => color::del(),
                    None => color::faint(),
                })
                .into_any_element()
        };
        let open = self.expanded.contains(id);
        let key = id.to_owned();
        let call = button(
            SharedString::from(format!("step-{index}")),
            cx,
            move |this, _, cx| this.toggle_expanded(&key, cx),
        )
        .px_1()
        .py_1()
        .text_size(px(13.))
        .font_family(color::MONO)
        .child(dot)
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::SEMIBOLD)
                .child(tool_name(kind)),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(color::soft())
                .child(format!("({})", first_line(label, 90))),
        )
        .children(access.map(access_tag));
        // A running subagent shows what it is doing under its own call.
        let notes: Vec<String> = self
            .current
            .and_then(|chat| self.tasks.get(&chat))
            .into_iter()
            .flatten()
            .find(|t| t.id == id && t.agent.is_some() && t.ok.is_none())
            .map(|t| t.notes[t.notes.len().saturating_sub(3)..].to_vec())
            .unwrap_or_default();
        let lines = output.lines().count();
        let summary = if !notes.is_empty() {
            notes.join("\n")
        } else if access == Some(Access::PendingApproval) {
            "Waiting".to_owned()
        } else if access == Some(Access::Blocked) && output.contains(STALE) {
            "Not run: files changed since analysis".to_owned()
        } else if ok.is_none() {
            if live { "Running\u{2026}" } else { "Stopped" }.to_owned()
        } else if lines == 0 {
            "(no output)".to_owned()
        } else {
            let mut shown = output
                .lines()
                .take(3)
                .map(|line| first_line(line, 100))
                .collect::<Vec<_>>()
                .join("\n");
            if lines > 3 {
                shown.push_str(&format!("\n\u{2026} +{} lines", lines - 3));
            }
            shown
        };
        let step = div().flex().flex_col().child(call);
        if open {
            let full = if output.is_empty() {
                label.to_owned()
            } else {
                format!("{label}\n\n{output}")
            };
            step.child(anim::appear(
                format!("open-{id}"),
                details(format!("step-detail-{index}"), full),
            ))
        } else {
            step.child(
                div()
                    .flex()
                    .gap_2()
                    .pl_4()
                    .text_size(px(12.))
                    .font_family(color::MONO)
                    .text_color(color::faint())
                    .child(div().flex_none().child("\u{23bf}"))
                    .child(div().min_w_0().overflow_hidden().child(summary)),
            )
        }
        .into_any_element()
    }

    /// The call waiting for an answer, shown in full.
    fn approval_bar(
        &self,
        request: ApprovalCard,
        project: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let ApprovalCard {
            id,
            verb,
            subject,
            detail,
        } = request;
        let mut exact = div()
            .id("detail")
            .max_h(px(200.))
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .bg(color::bg())
            .font_family(color::MONO)
            .text_size(px(12.));
        for line in detail.lines() {
            let tint = match line.as_bytes().first() {
                Some(b'+') => color::add(),
                Some(b'-') => color::del(),
                _ => color::soft(),
            };
            // A space keeps an empty line's height.
            let shown = if line.is_empty() { " " } else { line };
            exact = exact.child(div().flex_none().text_color(tint).child(shown.to_owned()));
        }
        let deny = id.clone();
        let buttons = actions()
            .child(secondary("deny", "Deny", cx, move |this, window, cx| {
                this.answer(&deny, false, window, cx)
            }))
            .child(primary("allow", "Approve", cx, move |this, window, cx| {
                this.answer(&id, true, window, cx)
            }));
        card(color::wait())
            .child(if self.worktree_here().is_some() {
                format!("{verb} this in the separate copy of {project}?")
            } else {
                format!("{verb} this in {project}?")
            })
            // The whole command, wrapped: it is what is being approved.
            .child(
                div()
                    .id("subject")
                    .max_h(px(100.))
                    .overflow_y_scroll()
                    .font_family(color::MONO)
                    .text_size(px(13.))
                    .child(subject),
            )
            .when(!detail.is_empty(), |card| card.child(exact))
            .child(Textarea::new(&self.feedback).aria_label("Feedback"))
            .child(buttons)
    }

    fn changes_card(&self, count: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let files = if count == 1 { "file" } else { "files" };
        let changes = self
            .current
            .and_then(|id| self.changes.get(&id))
            .map_or(&[][..], Vec::as_slice);
        let added: u64 = changes.iter().filter_map(|c| c.added).sum();
        let removed: u64 = changes.iter().filter_map(|c| c.removed).sum();
        let all = self.expanded.contains("changed-files");
        let shown = if all { changes.len() } else { 3 };
        let counts = |added: Option<u64>, removed: Option<u64>| {
            div()
                .flex()
                .flex_none()
                .gap_2()
                .font_family(color::MONO)
                .text_size(px(12.))
                .children(
                    added
                        .filter(|n| *n > 0)
                        .map(|n| div().text_color(color::add()).child(format!("+{n}"))),
                )
                .children(
                    removed
                        .filter(|n| *n > 0)
                        .map(|n| div().text_color(color::del()).child(format!("\u{2212}{n}"))),
                )
        };
        let mut card = div()
            .flex()
            .flex_col()
            .p_1()
            .rounded(px(12.))
            .border_1()
            .border_color(color::line())
            .text_size(px(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .child(format!("Changed {count} {files}"))
                    .child(counts(Some(added), Some(removed)))
                    .child(div().flex_1())
                    .child(
                        button("undo", cx, |this, _, cx| this.undo(cx))
                            .px_2()
                            .text_color(color::soft())
                            .child("Undo"),
                    ),
            );
        for (index, change) in changes.iter().take(shown).enumerate() {
            let name = change.path.rsplit('/').next().unwrap_or(&change.path);
            card = card.child(anim::cascade(
                format!("changed-row-{index}"),
                index,
                button(("changed", index), cx, |this, _, cx| {
                    this.panel = Some(Panel::Changes);
                    cx.notify();
                })
                .px_2()
                .py_1()
                .child(icon("code", 14., color::faint()))
                .child(div().flex_1().min_w_0().truncate().child(name.to_owned()))
                .child(counts(change.added, change.removed)),
            ));
        }
        if changes.len() > 3 {
            let more = if all {
                "Show less".to_owned()
            } else {
                format!("Show {} more", changes.len() - 3)
            };
            card = card.child(
                button("more-changes", cx, |this, _, cx| {
                    this.toggle_expanded("changed-files", cx)
                })
                .px_2()
                .py_1()
                .pl(px(30.))
                .text_color(color::faint())
                .child(more),
            );
        }
        card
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
        side_panel("Changes", self.panel_width, cx).child(body)
    }
}

/// What the approval card shows of the request it answers.
struct ApprovalCard {
    id: String,
    verb: String,
    subject: String,
    detail: String,
}

/// The parts of a `Block::Step`.
struct StepBlock<'a> {
    index: usize,
    id: &'a str,
    kind: StepKind,
    label: &'a str,
    ok: Option<bool>,
    output: &'a str,
    access: Option<Access>,
}

fn tool_name(kind: StepKind) -> &'static str {
    match kind {
        StepKind::Command => "Bash",
        StepKind::Read => "Read",
        StepKind::Edit => "Update",
        StepKind::Search => "Search",
        StepKind::Web => "Web",
        StepKind::Browser => "Browser",
        StepKind::Agent => "Task",
        StepKind::Other => "Tool",
    }
}

fn verb(kind: StepKind) -> &'static str {
    match kind {
        StepKind::Command => "Running",
        StepKind::Read => "Reading",
        StepKind::Edit => "Editing",
        StepKind::Search => "Searching",
        StepKind::Web | StepKind::Browser => "Browsing",
        StepKind::Agent => "Delegating",
        StepKind::Other => "Using",
    }
}

/// The first line of `text`, cut to `limit` characters.
fn first_line(text: &str, limit: usize) -> String {
    let line = text.lines().next().unwrap_or_default();
    match line.char_indices().nth(limit) {
        Some((end, _)) => format!("{}\u{2026}", &line[..end]),
        None => line.to_owned(),
    }
}

fn details(id: String, text: String) -> impl IntoElement {
    div()
        .id(SharedString::from(id))
        .m_1()
        .p_2()
        .max_h(px(240.))
        .overflow_y_scroll()
        .rounded(px(8.))
        .bg(color::bg())
        .font_family(color::MONO)
        .text_size(px(12.))
        .text_color(color::soft())
        .child(text)
}

/// The column on the right, with its title and close button.
fn side_panel(title: &'static str, width: f32, cx: &mut Context<App>) -> Div {
    div()
        .w(px(width))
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
                .child(div().font_weight(FontWeight::MEDIUM).child(title))
                .child(
                    button("close-panel", cx, |this, _, cx| {
                        this.panel = None;
                        cx.notify();
                    })
                    .p_1()
                    .child(icon("x", 16., color::soft())),
                ),
        )
}
