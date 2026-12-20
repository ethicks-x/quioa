use std::{ops::Range, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, Context, FontStyle, FontWeight, HighlightStyle, ListAlignment,
    ListHorizontalSizingBehavior, ListState, ObjectFit, RenderImage, StrikethroughStyle,
    StyledText, Toggled, UnderlineStyle, Window, div, img, list, prelude::*, px, uniform_list,
};

use super::{
    app::AppView,
    blocking,
    browser::message,
    icons::{Icon, entry_icon},
    theme::{self, Look, button, icon_button},
};
use quioa_core::{
    format::printable,
    preview::{self, Block, Content, Kind, Lines, Rich},
    s3::{self, Cancel},
};

/// The part of the window that the open pane takes.
pub const PREVIEW_SHARE: f32 = 0.42;

pub enum Body {
    Loading,
    /// No preview for this type, but it can be tried as text.
    Unsupported,
    Failed(String),
    Text(Rc<Lines>),
    Document(Rc<Vec<Block>>, ListState),
    Image(Arc<RenderImage>, (u32, u32)),
}

pub enum PreviewState {
    Closed,
    Open {
        key: String,
        body: Body,
        truncated: bool,
    },
}

impl AppView {
    /// Stops any running load and frees the image, on the GPU as well.
    fn release_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preview_cancel.cancel();
        let old = std::mem::replace(&mut self.preview, PreviewState::Closed);
        if let PreviewState::Open {
            body: Body::Image(image, _),
            ..
        } = old
        {
            cx.drop_image(image, Some(window));
        }
    }

    pub fn close_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_preview(window, cx);
        cx.notify();
    }

    /// With the pane open, moving the selection updates it.
    pub fn preview_follows_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let PreviewState::Open { key: current, .. } = &self.preview else {
            return;
        };
        if let Some(entry) = self.browser.single().filter(|e| !e.is_dir) {
            let key = entry.key(self.browser.prefix());
            if key != *current {
                self.show_preview(key, None, window, cx);
            }
        }
    }

    pub fn show_preview(
        &mut self,
        key: String,
        kind: Option<Kind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.release_preview(window, cx);
        cx.notify();
        let Some(client) = self.client.clone() else {
            return;
        };
        let kind = kind.or_else(|| match kind_of(&key)? {
            kind if kind.has_source() && self.show_source => Some(Kind::Text),
            kind => Some(kind),
        });
        self.preview = PreviewState::Open {
            key: key.clone(),
            body: if kind.is_some() {
                Body::Loading
            } else {
                Body::Unsupported
            },
            truncated: false,
        };
        let Some(kind) = kind else { return };

        let cancel = Cancel::default();
        self.preview_cancel = cancel.clone();
        let worker = cancel.clone();
        let result = blocking(move || preview::load(&client, &key, kind, &worker));
        cx.spawn(async move |this, cx| {
            let result = result.await;
            this.update(cx, |this, cx| {
                // Cancelled means another preview owns the pane by now.
                if cancel.is_cancelled() {
                    return;
                }
                let PreviewState::Open {
                    body, truncated, ..
                } = &mut this.preview
                else {
                    return;
                };
                *body = match result {
                    Ok(Ok(preview)) => {
                        *truncated = preview.truncated;
                        into_body(preview.content)
                    }
                    Ok(Err(s3::Error::Cancelled)) => return,
                    Ok(Err(e)) => Body::Failed(e.to_string()),
                    Err(_) => Body::Failed("This file could not be decoded".into()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Switches between the rendered file and its source.
    fn render_source_switch(
        &self,
        key: &str,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        kind_of(key).filter(|kind| kind.has_source())?;
        let side = |id: &'static str, icon: Icon, tip: &'static str, source: bool| {
            let chosen = self.show_source == source;
            let key = key.to_owned();
            icon_button(
                id,
                icon,
                tip,
                true,
                cx.listener(move |this, _, window, cx| {
                    if this.show_source != source {
                        this.show_source = source;
                        this.show_preview(key.clone(), None, window, cx);
                    }
                }),
            )
            .aria_toggled(if chosen {
                Toggled::True
            } else {
                Toggled::False
            })
            .when(chosen, |d| d.bg(theme::accent()))
        };
        Some(
            div()
                .flex()
                .flex_none()
                .rounded_md()
                .bg(theme::raised())
                .child(side("rendered", Icon::Eye, "Show it rendered", false))
                .child(side("source", Icon::Code, "Show its code", true)),
        )
    }

    pub fn render_preview(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let PreviewState::Open {
            key,
            body,
            truncated,
        } = &self.preview
        else {
            return None;
        };
        let name = key.rsplit('/').next().unwrap_or(key);
        let content: AnyElement = match body {
            Body::Loading => message(Icon::Clock, "Loading…", "").into_any_element(),
            Body::Failed(e) => {
                message(Icon::CircleAlert, "Can't show this file", e.clone()).into_any_element()
            }
            Body::Unsupported => {
                let key = key.clone();
                message(
                    Icon::File,
                    "No preview for this file type",
                    "Download it to open it in another app, or try to show it as text.",
                )
                .child(button(
                    "as-text",
                    Icon::FileText,
                    "Show as text",
                    Look::Normal,
                    cx.listener(move |this, _, window, cx| {
                        this.show_preview(key.clone(), Some(Kind::Text), window, cx)
                    }),
                ))
                .into_any_element()
            }
            Body::Text(lines) if lines.rows.is_empty() => {
                message(Icon::File, "This file is empty", "").into_any_element()
            }
            Body::Text(lines) => text_view(lines.clone(), theme::mono(cx)),
            Body::Document(blocks, _) if blocks.is_empty() => {
                message(Icon::File, "This file is empty", "").into_any_element()
            }
            Body::Document(blocks, state) => {
                let blocks = blocks.clone();
                list(state.clone(), move |ix, _, cx| {
                    block(&blocks[ix], theme::mono(cx))
                })
                .size_full()
                .into_any_element()
            }
            Body::Image(image, _) => div()
                .size_full()
                .p_2()
                .child(
                    img(image.clone())
                        .size_full()
                        .object_fit(ObjectFit::ScaleDown),
                )
                .into_any_element(),
        };
        let note = match body {
            Body::Image(_, (w, h)) => Some(format!("{w} × {h}")),
            _ if *truncated => {
                Some("Showing the first 2 MB. Download the file to see all of it.".into())
            }
            _ => None,
        };
        let key = key.clone();
        Some(
            div()
                .w(gpui::relative(PREVIEW_SHARE))
                .flex_none()
                .flex()
                .flex_col()
                .border_l_1()
                .border_color(theme::border())
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .p_2()
                        .bg(theme::panel())
                        .child(entry_icon(name, false))
                        .child(div().flex_1().min_w_0().truncate().child(printable(name)))
                        .children(self.render_source_switch(&key, cx))
                        .child(icon_button(
                            "preview-download",
                            Icon::Download,
                            "Download this file",
                            true,
                            cx.listener(move |this, _, _, cx| this.download_one(key.clone(), cx)),
                        ))
                        .child(icon_button(
                            "preview-close",
                            Icon::X,
                            "Close the preview (Esc)",
                            true,
                            cx.listener(|this, _, window, cx| this.close_preview(window, cx)),
                        )),
                )
                .children(note.map(|note| {
                    div()
                        .flex_none()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(note)
                }))
                .child(div().flex_1().min_h_0().child(content)),
        )
    }
}

fn kind_of(key: &str) -> Option<Kind> {
    preview::kind(key.rsplit('/').next().unwrap_or(key))
}

fn into_body(content: Content) -> Body {
    match content {
        Content::Text(lines) => Body::Text(Rc::new(lines)),
        Content::Document(blocks) => {
            let state = ListState::new(blocks.len(), ListAlignment::Top, px(300.));
            Body::Document(Rc::new(blocks), state)
        }
        Content::Image(p) => match image::RgbaImage::from_raw(p.width, p.height, p.bgra) {
            Some(pixels) => {
                let frame = image::Frame::new(pixels);
                Body::Image(Arc::new(RenderImage::new(vec![frame])), p.original)
            }
            None => Body::Failed("This image could not be decoded".into()),
        },
    }
}

fn text_view(lines: Rc<Lines>, mono: gpui::SharedString) -> AnyElement {
    let longest = lines.longest;
    uniform_list(
        "text",
        lines.rows.len(),
        move |range: Range<usize>, _, _| {
            range
                .map(|ix| {
                    let row = lines
                        .row(ix)
                        .replace('\t', "    ")
                        .replace(char::is_control, "\u{fffd}");
                    div().h(px(18.)).px_2().whitespace_nowrap().child(row)
                })
                .collect::<Vec<_>>()
        },
    )
    .with_width_from_item(Some(longest))
    .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
    .size_full()
    .font_family(mono)
    .text_size(px(12.))
    .into_any_element()
}

fn rich(rich: &Rich) -> StyledText {
    let highlights = rich.spans.iter().map(|(range, style)| {
        let line = |on: bool| {
            on.then(|| UnderlineStyle {
                thickness: px(1.),
                ..Default::default()
            })
        };
        (
            range.clone(),
            HighlightStyle {
                color: style.link.then(theme::link),
                font_weight: style.bold.then_some(FontWeight::BOLD),
                font_style: style.italic.then_some(FontStyle::Italic),
                background_color: style.code.then(theme::raised),
                underline: line(style.link),
                strikethrough: style.strike.then(|| StrikethroughStyle {
                    thickness: px(1.),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
    });
    StyledText::new(rich.text.clone()).with_highlights(highlights)
}

fn block(block: &Block, mono: gpui::SharedString) -> AnyElement {
    let row = div().px_4().py_1();
    match block {
        Block::Heading(level, text) => row
            .pt_3()
            .text_size(px(match level {
                1 => 24.,
                2 => 20.,
                3 => 17.,
                _ => 14.,
            }))
            .font_weight(FontWeight::BOLD)
            .child(rich(text)),
        Block::Paragraph {
            depth,
            quote,
            marker,
            body,
        } => row.child(
            div()
                .flex()
                .gap_2()
                .ml(px(depth.saturating_sub(1) as f32 * 18.))
                .when(*quote, |d| {
                    d.pl_3()
                        .border_l_2()
                        .border_color(theme::border())
                        .text_color(theme::muted())
                })
                .children(marker.clone().map(|m| div().flex_none().child(m)))
                .child(div().flex_1().min_w_0().child(rich(body))),
        ),
        Block::Code(code) => row.child(
            div()
                .p_2()
                .rounded_md()
                .bg(theme::panel())
                .font_family(mono)
                .text_size(px(12.))
                .child(code.clone()),
        ),
        Block::Row { header, cells } => div().px_4().child(
            div()
                .flex()
                .border_b_1()
                .border_color(theme::border())
                .when(*header, |d| d.font_weight(FontWeight::BOLD))
                .children(
                    cells
                        .iter()
                        .map(|cell| div().flex_1().min_w_0().p_1().child(rich(cell))),
                ),
        ),
        Block::Rule => row.child(theme::separator()),
    }
    .into_any_element()
}
