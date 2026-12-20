use std::sync::Arc;

use gpui::{Context, div, prelude::*, px, relative, uniform_list};

use super::{
    app::AppView,
    browser::small,
    icons::Icon,
    theme::{self, icon_button},
};
use quioa_core::{
    format::{plural, printable, size},
    transfer::{Job, State},
};

const ROW: f32 = 30.;

impl AppView {
    pub fn render_transfers(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.jobs.is_empty() {
            return None;
        }
        let active = self.jobs.iter().filter(|j| j.is_active()).count();
        let failed = self
            .jobs
            .iter()
            .filter(|j| matches!(j.state(), State::Failed(_)))
            .count();
        let mut title = if active > 0 {
            format!("{} remaining", plural(active, "transfer"))
        } else {
            "Transfers finished".into()
        };
        if failed > 0 {
            title += &format!(" · {failed} failed");
        }
        let height = ROW * self.jobs.len().min(5) as f32;
        Some(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .bg(theme::panel())
                .border_t_1()
                .border_color(theme::border())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_3()
                        .py_1()
                        .child(div().flex_1().text_color(theme::muted()).child(title))
                        .when(active > 0, |d| {
                            d.child(small(
                                "cancel-all",
                                Icon::X,
                                "Cancel all",
                                cx.listener(|this, _, _, cx| {
                                    for job in this.jobs.iter().filter(|j| j.is_active()) {
                                        this.manager.cancel(job);
                                    }
                                    cx.notify();
                                }),
                            ))
                        })
                        .when(active < self.jobs.len(), |d| {
                            d.child(small(
                                "clear",
                                Icon::Check,
                                "Clear finished",
                                cx.listener(|this, _, _, cx| {
                                    this.jobs.retain(|j| j.is_active());
                                    cx.notify();
                                }),
                            ))
                        }),
                )
                .child(
                    uniform_list(
                        "transfers",
                        self.jobs.len(),
                        cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                            // Newest first.
                            let last = this.jobs.len() - 1;
                            range
                                .map(|ix| row(this.jobs[last - ix].clone(), cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .h(px(height)),
                ),
        )
    }
}

fn row(job: Arc<Job>, cx: &mut Context<AppView>) -> impl IntoElement + use<> {
    let (done, total) = job.progress();
    let fraction = if total == 0 {
        0.
    } else {
        (done as f32 / total as f32).min(1.)
    };
    let state = job.state();
    let status = match &state {
        State::Queued => "Waiting for its turn".into(),
        State::Running => format!("{} of {}", size(done), size(total)),
        State::Done if job.is_upload() => "Uploaded".into(),
        State::Done => "Downloaded".into(),
        State::Cancelled => "Cancelled".into(),
        State::Failed(e) => e.clone(),
    };
    let active = job.is_active();
    let icon = match &state {
        State::Queued => Icon::Clock.small(theme::muted()),
        State::Running if job.is_upload() => Icon::Upload.small(theme::link()),
        State::Running => Icon::Download.small(theme::link()),
        State::Done => Icon::CircleCheck.small(theme::green()),
        State::Cancelled => Icon::Ban.small(theme::muted()),
        State::Failed(_) => Icon::CircleAlert.small(theme::danger_text()),
    };
    div()
        .w_full()
        .flex()
        .items_center()
        .gap_2()
        .h(px(ROW))
        .px_3()
        .child(icon)
        .child(
            div()
                .w(px(220.))
                .flex_none()
                .truncate()
                .child(printable(&job.name)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(if matches!(state, State::Failed(_)) {
                    theme::danger_text()
                } else {
                    theme::muted()
                })
                .child(printable(&status)),
        )
        .when(active, |d| {
            d.child(
                div()
                    .w(px(160.))
                    .h(px(4.))
                    .flex_none()
                    .rounded_sm()
                    .bg(theme::raised())
                    .child(
                        div()
                            .h_full()
                            .w(relative(fraction))
                            .rounded_sm()
                            .bg(theme::accent()),
                    ),
            )
            .child(icon_button(
                ("cancel-job", job.id as usize),
                Icon::X,
                "Cancel this transfer",
                true,
                cx.listener(move |this, _, _, cx| {
                    this.manager.cancel(&job);
                    cx.notify();
                }),
            ))
        })
}
