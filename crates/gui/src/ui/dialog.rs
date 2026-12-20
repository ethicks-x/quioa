use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering::Relaxed},
};

use gpui::{Context, Entity, SharedString, Svg, Window, div, prelude::*, px, relative, rgba};

use super::{
    app::AppView,
    connection_form::ConnectionForm,
    icons::Icon,
    text_input::TextInput,
    theme::{self, Look, button, shortcut},
};
use quioa_core::{
    s3::{Cancel, Client},
    transfer::Plan,
};

#[derive(Clone)]
pub enum PromptAction {
    NewFolder,
    Rename(String),
    Move(Vec<String>),
    OpenKey,
}

impl PromptAction {
    /// The icon, and the verb for the button.
    fn look(&self) -> (Icon, &'static str) {
        match self {
            Self::NewFolder => (Icon::FolderPlus, "Create"),
            Self::Rename(_) => (Icon::Pencil, "Rename"),
            Self::Move(_) => (Icon::FolderInput, "Move"),
            Self::OpenKey => (Icon::Eye, "Open"),
        }
    }
}

pub enum Choice {
    Delete(Vec<String>),
    RemoveConnection(usize),
    Start {
        client: Client,
        plan: Plan,
        replace: bool,
    },
    Quit,
}

pub enum Dialog {
    Connection(Box<ConnectionForm>),
    Prompt {
        title: &'static str,
        hint: &'static str,
        input: Entity<TextInput>,
        error: Option<String>,
        action: PromptAction,
    },
    Confirm {
        title: SharedString,
        body: SharedString,
        choices: Vec<(SharedString, Look, Choice)>,
    },
    Busy {
        label: SharedString,
        progress: Arc<(AtomicUsize, AtomicUsize)>,
        cancel: Cancel,
    },
    Help,
}

const HELP: [(&str, &str); 12] = [
    ("Double-click, Enter", "Open a folder or preview a file"),
    ("Right-click", "Everything you can do with an item"),
    (
        shortcut!("click"),
        "Add an item to the selection, or remove it",
    ),
    ("Shift+click", "Select everything in between"),
    (shortcut!("A"), "Select all loaded items"),
    ("Backspace", "Go to the parent folder"),
    (shortcut!("U"), "Upload files"),
    (shortcut!("S"), "Download the selected items"),
    (shortcut!("Shift+N"), "New folder"),
    ("F2 / Delete", "Rename / delete"),
    ("F5", "Refresh the list"),
    ("Escape", "Close, or clear the selection"),
];

impl AppView {
    /// Enter. Confirmations need a deliberate click instead.
    pub fn submit_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.dialog {
            Some(Dialog::Connection(_)) => self.save_form(window, cx),
            Some(Dialog::Prompt { input, action, .. }) => {
                let (value, action) = (input.read(cx).text().to_owned(), action.clone());
                if let Err(message) = self.submit_prompt(action, value, window, cx)
                    && let Some(Dialog::Prompt { error, .. }) = &mut self.dialog
                {
                    *error = Some(message);
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    pub fn render_dialog(
        &self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let dialog = self.dialog.as_ref()?;
        let cancel = |cx: &mut Context<Self>| {
            button(
                "cancel",
                None,
                "Cancel",
                Look::Normal,
                cx.listener(|this, _, window, cx| this.close_dialog(window, cx)),
            )
        };
        let buttons = || div().flex().justify_end().gap_2();
        let muted = |text: SharedString| div().text_color(theme::muted()).child(text);
        let (icon, title, body): (Svg, SharedString, gpui::Div) =
            match dialog {
                Dialog::Connection(form) => (
                    Icon::Cloud.draw(px(20.), theme::link()),
                    form.title(),
                    self.render_form(form, cx),
                ),
                Dialog::Prompt {
                    title,
                    hint,
                    input,
                    error,
                    action,
                } => (
                    action.look().0.draw(px(20.), theme::link()),
                    (*title).into(),
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .when(!hint.is_empty(), |d| d.child(muted((*hint).into())))
                        .child(input.clone())
                        .when_some(error.clone(), |d, e| {
                            d.child(div().text_color(theme::danger_text()).child(e))
                        })
                        .child(buttons().child(cancel(cx)).child(button(
                            "ok",
                            action.look().0,
                            action.look().1,
                            Look::Primary,
                            cx.listener(|this, _, window, cx| this.submit_dialog(window, cx)),
                        ))),
                ),
                Dialog::Confirm {
                    title,
                    body,
                    choices,
                } => (
                    Icon::TriangleAlert.draw(px(20.), theme::yellow()),
                    title.clone(),
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(muted(body.clone()))
                        .child(buttons().child(cancel(cx)).children(
                            choices.iter().enumerate().map(|(ix, (label, look, _))| {
                                button(
                                    ("choice", ix),
                                    None,
                                    label.clone(),
                                    *look,
                                    cx.listener(move |this, _, window, cx| {
                                        if let Some(Dialog::Confirm { mut choices, .. }) =
                                            this.dialog.take()
                                        {
                                            this.choose(choices.swap_remove(ix).2, window, cx);
                                        }
                                    }),
                                )
                            }),
                        )),
                ),
                Dialog::Busy {
                    label,
                    progress,
                    cancel,
                } => {
                    let (done, total) = (progress.0.load(Relaxed), progress.1.load(Relaxed));
                    let cancelled = cancel.is_cancelled();
                    let cancel = cancel.clone();
                    let status = match (cancelled, total) {
                        (true, _) => "Stopping after the current step…".into(),
                        (_, 0) => "Please wait".into(),
                        _ => format!("{done} of {total}"),
                    };
                    (
                        Icon::Clock.draw(px(20.), theme::link()),
                        label.clone(),
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .child(muted(status.into()))
                            .child(buttons().child(button(
                                "stop",
                                None,
                                "Cancel",
                                if cancelled {
                                    Look::Disabled
                                } else {
                                    Look::Normal
                                },
                                cx.listener(move |_, _, _, cx| {
                                    cancel.cancel();
                                    cx.notify();
                                }),
                            ))),
                    )
                }
                Dialog::Help => (
                    Icon::CircleQuestionMark.draw(px(20.), theme::link()),
                    "Tips and shortcuts".into(),
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .children(HELP.iter().map(|(keys, what)| {
                            div()
                                .flex()
                                .gap_3()
                                .child(div().w(px(150.)).flex_none().child(*keys))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_color(theme::muted())
                                        .child(*what),
                                )
                        }))
                        .child(div().pt_2().text_color(theme::muted()).child(
                            "A bucket is online storage, like a drive. You can also drag files \
                             from your computer into the list to upload them.",
                        ))
                        .child(buttons().child(button(
                            "close-help",
                            None,
                            "Close",
                            Look::Primary,
                            cx.listener(|this, _, window, cx| this.close_dialog(window, cx)),
                        ))),
                ),
            };
        Some(
            div()
                .key_context("Dialog")
                .track_focus(&self.dialog_focus)
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x00000088))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(480.))
                        .max_w_full()
                        .max_h(relative(0.96))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_4()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme::border())
                        .bg(theme::panel())
                        .shadow_lg()
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap_2()
                                .text_size(px(16.))
                                .child(icon)
                                .child(div().flex_1().min_w_0().child(title)),
                        )
                        // Scrolls when the window is too low for the form.
                        .child(
                            div()
                                .id("dialog-body")
                                .min_h_0()
                                .overflow_y_scroll()
                                .child(body),
                        ),
                ),
        )
    }
}
