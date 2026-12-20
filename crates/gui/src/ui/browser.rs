use std::ops::Range;

use gpui::{
    AnyElement, ClickEvent, Context, MouseButton, MouseDownEvent, Pixels, Point, Role,
    SharedString, Window, anchored, deferred, div, prelude::*, px, uniform_list,
};

use super::{
    app::AppView,
    dialog::Choice,
    icons::{Icon, entry_icon},
    preview_pane::PreviewState,
    theme::{self, Look, Pressable, Tip, button, icon_button, shortcut},
};
use quioa_core::{
    browser::SortBy,
    config::aws_endpoint,
    format::{plural, printable, size, time},
    s3,
};

pub const SIDEBAR_WIDTH: f32 = 210.;
const SIZE_WIDTH: f32 = 90.;
const TIME_WIDTH: f32 = 130.;
const MENU_WIDTH: f32 = 26.;

impl AppView {
    pub fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let connections = self.config.connections.iter().enumerate().map(|(ix, c)| {
            let active = self.active == Some(ix);
            div()
                .id(("connection", ix))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1p5()
                .rounded_md()
                .cursor_pointer()
                .when(active, |d| d.bg(theme::selection()))
                .hover(|s| s.bg(theme::raised()))
                .on_press(cx.listener(move |this, _, window, cx| this.connect(ix, window, cx)))
                .child(
                    if c.anonymous {
                        Icon::Globe
                    } else {
                        Icon::Database
                    }
                    .draw(px(18.), theme::link()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(printable(&c.name)))
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(theme::muted())
                                .child(if c.anonymous {
                                    format!("{} · read-only", c.bucket)
                                } else {
                                    c.bucket.clone()
                                }),
                        ),
                )
                .when(active, |d| {
                    d.child(icon_button(
                        ("edit", ix),
                        Icon::Pencil,
                        "Edit this connection",
                        true,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.edit_connection(Some(ix), window, cx)
                        }),
                    ))
                    .child(icon_button(
                        ("remove", ix),
                        Icon::Trash2,
                        "Remove from this list",
                        true,
                        cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        let name = &this.config.connections[ix].name;
                        let body = format!("\"{name}\" and its saved keys will be removed from this computer. The bucket is not touched.");
                        this.confirm(
                            "Remove connection",
                            body,
                            vec![("Remove".into(), Look::Danger, Choice::RemoveConnection(ix))],
                            window,
                            cx,
                        );
                        }),
                    ))
                })
        });
        div()
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .border_r_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .p_2()
                    .child(div().text_color(theme::muted()).child("My buckets"))
                    .child(icon_button(
                        "help",
                        Icon::CircleQuestionMark,
                        "Tips and shortcuts (F1)",
                        true,
                        cx.listener(|this, _, window, cx| this.show_help(window, cx)),
                    )),
            )
            .child(
                div()
                    .id("connections")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_1()
                    .children(connections),
            )
            .child(
                div().p_2().child(
                    button(
                        "add",
                        Icon::Plus,
                        "Add a bucket",
                        Look::Normal,
                        cx.listener(|this, _, window, cx| this.edit_connection(None, window, cx)),
                    )
                    .justify_center(),
                ),
            )
    }

    /// Names matter most, so the other columns go when space is short.
    fn shows_time(&self) -> bool {
        self.list_width >= px(420.)
    }
    fn shows_size(&self) -> bool {
        self.list_width >= px(300.)
    }

    pub fn render_browser(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.active.is_none() {
            if !self.config.connections.is_empty() {
                return message(Icon::Database, "Choose a bucket", "Pick one from the list.")
                    .into_any_element();
            }
            return message(
                Icon::CloudUpload,
                "Welcome to quioa",
                "Browse, upload and download files in an S3 bucket, just like in a folder. \
                 You need the bucket's name and, unless it is public, its access keys.",
            )
            .child(button(
                "first",
                Icon::Plus,
                "Add a bucket",
                Look::Primary,
                cx.listener(|this, _, window, cx| this.edit_connection(None, window, cx)),
            ))
            .into_any_element();
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_location(cx))
            .child(self.render_actions(cx))
            .child(theme::separator())
            .child(self.render_header(cx))
            .child(theme::separator())
            .child(self.render_rows(cx))
            .child(theme::separator())
            .child(self.render_status(cx))
            .into_any_element()
    }

    /// Where you are: up, refresh, path and filter.
    fn render_location(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let filtered = self.browser.is_filtered();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .px_2()
            .pt_2()
            .child(icon_button(
                "up",
                Icon::ArrowUp,
                "Up to the parent folder (Backspace)",
                !self.browser.prefix().is_empty(),
                cx.listener(|this, _, w, cx| this.go_up(w, cx)),
            ))
            .child(icon_button(
                "refresh",
                Icon::RefreshCw,
                "Refresh the list (F5)",
                self.client.is_some(),
                cx.listener(|this, _, _, cx| this.refresh(cx)),
            ))
            .child(self.render_breadcrumbs(cx))
            .child(
                div()
                    .w(px(if self.shows_time() { 170. } else { 100. }))
                    .flex_none()
                    .child(self.filter.clone()),
            )
            .when(filtered, |d| {
                d.child(icon_button(
                    "clear-filter",
                    Icon::X,
                    "Clear the filter",
                    true,
                    cx.listener(|this, _, _, cx| this.clear_filter(cx)),
                ))
            })
    }

    fn clear_filter(&mut self, cx: &mut Context<Self>) {
        self.filter.update(cx, |f, cx| f.set_text("", cx));
    }

    /// What you can do: add things, or act on the selection. The height is
    /// fixed, so that the rows don't move between the clicks of a double-click.
    fn render_actions(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        type Action = fn(&mut AppView, &mut Window, &mut Context<AppView>);
        // The open preview leaves no room for labels.
        let compact = !matches!(self.preview, PreviewState::Closed);
        let action = |id: &'static str,
                      icon: Icon,
                      label: &'static str,
                      tip: &'static str,
                      look: Look,
                      f: Action| {
            let press = cx.listener(move |this, _: &ClickEvent, w, cx| f(this, w, cx));
            if compact && look != Look::Primary {
                icon_button(id, icon, tip, true, press)
            } else {
                button(id, icon, label, look, press).tip(tip)
            }
        };
        let selected = self.browser.selected().len();
        let write = self.can_write();
        let row = div()
            .id("actions")
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .h(px(46.))
            .px_2()
            .overflow_x_scroll();
        if selected > 0 {
            return row
                .child(action(
                    "download",
                    Icon::Download,
                    "Download",
                    concat!("Save to your computer (", shortcut!("S"), ")"),
                    Look::Primary,
                    |t, w, cx| t.download_selected(w, cx),
                ))
                .when(write && selected == 1, |d| {
                    d.child(action(
                        "rename",
                        Icon::Pencil,
                        "Rename",
                        "Rename (F2)",
                        Look::Normal,
                        |t, w, cx| t.ask_rename(w, cx),
                    ))
                })
                .when(write, |d| {
                    d.child(action(
                        "move",
                        Icon::FolderInput,
                        "Move",
                        "Move to another folder",
                        Look::Normal,
                        |t, w, cx| t.ask_move(w, cx),
                    ))
                    .child(action(
                        "delete",
                        Icon::Trash2,
                        "Delete",
                        "Delete from the bucket (Delete)",
                        Look::Normal,
                        |t, w, cx| t.ask_delete(w, cx),
                    ))
                })
                .child(div().flex_1())
                // The status line says it too.
                .when(self.shows_size(), |d| {
                    d.child(
                        div()
                            .flex_none()
                            .text_color(theme::muted())
                            .child(format!("{selected} selected")),
                    )
                })
                .child(icon_button(
                    "select-none",
                    Icon::X,
                    "Clear the selection (Esc)",
                    true,
                    cx.listener(|this, _, _, cx| {
                        this.browser.select_none();
                        cx.notify();
                    }),
                ));
        }
        if !write {
            return row.when(self.client.is_some(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .text_color(theme::muted())
                        .child(Icon::Lock.small(theme::muted()))
                        .child("Read-only: you can look and download"),
                )
            });
        }
        row.child(action(
            "upload",
            Icon::Upload,
            "Upload files",
            concat!("Add files from your computer (", shortcut!("U"), ")"),
            Look::Primary,
            |t, w, cx| t.pick_uploads(false, w, cx),
        ))
        .child(action(
            "upload-dir",
            Icon::FolderUp,
            "Upload folder",
            "Add a folder and everything in it",
            Look::Normal,
            |t, w, cx| t.pick_uploads(true, w, cx),
        ))
        .child(action(
            "new-folder",
            Icon::FolderPlus,
            "New folder",
            concat!("New folder (", shortcut!("Shift+N"), ")"),
            Look::Normal,
            |t, w, cx| t.ask_new_folder(w, cx),
        ))
    }

    fn render_breadcrumbs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let bucket = self
            .active
            .map(|ix| self.config.connections[ix].bucket.clone());
        let mut crumbs = vec![(printable(&bucket.unwrap_or_default()), String::new())];
        let mut end = 0;
        for part in self.browser.prefix().split_inclusive('/') {
            end += part.len();
            crumbs.push((
                printable(part.trim_end_matches('/')),
                self.browser.prefix()[..end].to_owned(),
            ));
        }
        div()
            .id("breadcrumbs")
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .overflow_x_scroll()
            .px_1()
            .children(crumbs.into_iter().enumerate().map(|(ix, (label, prefix))| {
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .when(ix > 0, |d| {
                        d.child(Icon::ChevronRight.draw(px(14.), theme::muted()))
                    })
                    .child(
                        div()
                            .id(("crumb", ix))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .px_1()
                            .py_0p5()
                            .rounded_md()
                            .cursor_pointer()
                            .text_color(theme::link())
                            .hover(|s| s.bg(theme::raised()))
                            .when(ix == 0, |d| d.child(Icon::House.small(theme::link())))
                            .child(label)
                            .on_press(cx.listener(move |this, _, window, cx| {
                                this.navigate(prefix.clone(), window, cx)
                            })),
                    )
            }))
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let column = |id: &'static str, label: &'static str, by: SortBy| {
            let arrow = match self.browser.sort() {
                (current, up) if current == by => Some(if up {
                    Icon::ChevronUp
                } else {
                    Icon::ChevronDown
                }),
                _ => None,
            };
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .text_color(theme::muted())
                .hover(|s| s.text_color(theme::text()))
                .tip("Click to sort")
                .child(SharedString::from(label))
                .children(arrow.map(|icon| icon.draw(px(14.), theme::muted())))
                .on_press(cx.listener(move |this, _, _, cx| this.sort_by(by, cx)))
        };
        div()
            .flex()
            .flex_none()
            .px_3()
            .py_1()
            .gap_2()
            .child(column("by-name", "Name", SortBy::Name).flex_1())
            .when(self.shows_size(), |d| {
                d.child(column("by-size", "Size", SortBy::Size).w(px(SIZE_WIDTH)))
            })
            .when(self.shows_time(), |d| {
                d.child(column("by-time", "Modified (UTC)", SortBy::Modified).w(px(TIME_WIDTH)))
            })
            // Above the menu button of the rows.
            .child(div().w(px(MENU_WIDTH)).flex_none())
    }

    fn render_rows(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.browser.loaded() == 0 {
            if let Some(error) = self.browser.error() {
                return self.render_list_error(error, cx);
            }
            return if self.browser.is_loading() {
                message(Icon::Clock, "Loading…", "")
            } else if self.can_write() {
                message(
                    Icon::FolderOpen,
                    "This folder is empty",
                    "Drag files here from your computer, or choose Upload files above.",
                )
            } else {
                message(Icon::FolderOpen, "This folder is empty", "")
            }
            .into_any_element();
        }
        if self.browser.is_empty() {
            return message(
                Icon::SearchX,
                "No matches",
                if self.browser.has_more() {
                    "Only loaded items are searched, and this folder has more."
                } else {
                    "No name in this folder contains that text."
                },
            )
            .child(button(
                "show-all",
                None,
                "Clear the filter",
                Look::Normal,
                cx.listener(|this, _, _, cx| this.clear_filter(cx)),
            ))
            .into_any_element();
        }
        uniform_list(
            "objects",
            self.browser.len(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                if this.browser.wants_more(range.end) {
                    this.load_page(cx);
                }
                range
                    .filter_map(|row| this.render_row(row, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .min_h_0()
        .into_any_element()
    }

    fn render_row(&self, row: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let entry = self.browser.entry(row)?;
        let selected = self.browser.is_selected(row);
        let element = div()
            .id(row)
            .group("row")
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .h(px(34.))
            .px_3()
            .map(|d| {
                if selected {
                    d.bg(theme::selection())
                } else {
                    d.hover(|s| s.bg(theme::panel()))
                }
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(entry_icon(&entry.name, entry.is_dir))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(printable(&entry.name)),
                    ),
            )
            .when(self.shows_size(), |d| {
                d.child(
                    div()
                        .w(px(SIZE_WIDTH))
                        .flex_none()
                        .text_color(theme::muted())
                        .child(if entry.is_dir {
                            String::new()
                        } else {
                            size(entry.size)
                        }),
                )
            })
            .when(self.shows_time(), |d| {
                d.child(
                    div()
                        .w(px(TIME_WIDTH))
                        .flex_none()
                        .text_color(theme::muted())
                        .child(time(entry.modified)),
                )
            })
            .child(
                div()
                    .w(px(MENU_WIDTH))
                    .flex_none()
                    .when(!selected, |d| {
                        d.invisible().group_hover("row", |s| s.visible())
                    })
                    .child(icon_button(
                        ("row-menu", row),
                        Icon::EllipsisVertical,
                        "More actions",
                        true,
                        cx.listener(move |this, event: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_menu(row, event.position(), window, cx);
                        }),
                    )),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                let modifiers = event.modifiers();
                window.focus(&this.focus, cx);
                this.select_row(row, modifiers.secondary(cx), modifiers.shift, cx);
                if event.click_count() == 2 {
                    this.open_selected(window, cx);
                } else {
                    this.preview_follows_selection(window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.open_menu(row, event.position, window, cx);
                }),
            )
            .into_any_element();
        Some(element)
    }

    fn open_menu(
        &mut self,
        row: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        if !self.browser.is_selected(row) {
            self.select_row(row, false, false, cx);
        }
        self.menu = Some(position);
        cx.notify();
    }

    fn render_list_error(&self, error: &s3::Error, cx: &mut Context<Self>) -> AnyElement {
        let region = match error {
            s3::Error::Status { region, .. } => region.clone(),
            _ => None,
        };
        let hint = match error.status() {
            _ if region.is_some() => "",
            Some(401 | 403) if self.can_write() => {
                "Check the access key and secret key, and that they may list this bucket."
            }
            Some(401 | 403) => {
                "This bucket doesn't let everyone list it. Add keys to see its files."
            }
            Some(404) => "Check the spelling of the bucket name.",
            Some(_) => "",
            None if self.client.is_some() => {
                "Check your internet connection and the server address."
            }
            None => "",
        };
        message(Icon::CircleAlert, "Can't open this", error.to_string())
            .when(!hint.is_empty(), |d| d.child(hint))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .when_some(region, |d, region| {
                        let label = format!("Switch to {region}");
                        d.child(button(
                            "region",
                            Icon::Globe,
                            label,
                            Look::Primary,
                            cx.listener(move |this, _, window, cx| {
                                if let Some(ix) = this.active {
                                    let mut connection = this.config.connections[ix].clone();
                                    connection.region = region.clone();
                                    connection.endpoint =
                                        aws_endpoint(&connection.endpoint, &region);
                                    this.save_connection(Some(ix), connection, window, cx);
                                }
                            }),
                        ))
                    })
                    .child(button(
                        "retry",
                        Icon::RefreshCw,
                        "Retry",
                        Look::Normal,
                        cx.listener(|this, _, _, cx| this.refresh(cx)),
                    ))
                    .child(button(
                        "edit",
                        Icon::Pencil,
                        "Edit connection",
                        Look::Normal,
                        cx.listener(|this, _, window, cx| {
                            this.edit_connection(this.active, window, cx)
                        }),
                    ))
                    .when(
                        // Some servers refuse an anonymous listing with 400 or
                        // 404 (Excloud's public address does) but serve files.
                        self.client.as_ref().is_some_and(|c| match error.status() {
                            Some(401 | 403) => true,
                            Some(400 | 404) => !c.can_write(),
                            _ => false,
                        }),
                        |d| {
                            d.child(button(
                                "open-key",
                                Icon::Eye,
                                "Open by key…",
                                Look::Normal,
                                cx.listener(|this, _, window, cx| this.ask_open_key(window, cx)),
                            ))
                        },
                    ),
            )
            .into_any_element()
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut text = plural(self.browser.len(), "item");
        if self.browser.is_filtered() {
            text += &format!(" of {}", self.browser.loaded());
        }
        let selected = self.browser.selected();
        if selected.len() > 0 {
            text += &format!(" · {} selected", selected.len());
            let files = selected.filter(|e| !e.is_dir).map(|e| e.size);
            if files.clone().count() > 0 {
                text += &format!(" ({})", size(files.sum()));
            }
        }
        if self.browser.is_loading() {
            text += " · Loading…";
        } else if self.browser.has_more() {
            text += " · more on the server; sorting and filtering cover loaded items only";
        }
        let hint = !self.browser.is_empty()
            && !self.browser.has_more()
            && matches!(self.preview, PreviewState::Closed);
        let failed = self.browser.error().filter(|_| self.browser.loaded() > 0);
        if let Some(error) = failed {
            text += &format!(" · {error}");
        }
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .text_xs()
            .text_color(theme::muted())
            .child(div().flex_1().min_w_0().truncate().child(text))
            // A hint for newcomers, where it is in nobody's way.
            .when(hint, |d| {
                d.child("Double-click to open · Right-click for more")
            })
            .when(self.browser.has_more() && !self.browser.is_loading(), |d| {
                d.child(small(
                    "more",
                    Icon::ChevronDown,
                    "Load more",
                    cx.listener(|this, _, _, cx| this.load_page(cx)),
                ))
            })
    }

    pub fn render_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let position = self.menu?;
        let single = self.browser.single();
        let item = |id: &'static str,
                    icon: Icon,
                    label: &'static str,
                    keys: &'static str,
                    on: bool,
                    f: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            div()
                .id(id)
                .role(Role::MenuItem)
                .aria_label(label)
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .map(|d| {
                    if on {
                        d.cursor_pointer()
                            .hover(|s| s.bg(theme::accent()))
                            .on_press(cx.listener(move |this, _, window, cx| {
                                this.menu = None;
                                f(this, window, cx);
                                cx.notify();
                            }))
                    } else {
                        d.opacity(0.4)
                    }
                })
                .child(icon.small(theme::text()))
                .child(div().flex_1().child(label))
                .child(div().text_xs().text_color(theme::muted()).child(keys))
        };
        let write = self.can_write();
        let open = match single {
            Some(entry) if entry.is_dir => (Icon::FolderOpen, "Open"),
            _ => (Icon::Eye, "Preview"),
        };
        Some(deferred(
            anchored().position(position).snap_to_window().child(
                div()
                    .occlude()
                    .w(px(210.))
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::raised())
                    .shadow_lg()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.menu = None;
                        cx.notify();
                    }))
                    .child(item(
                        "m-open",
                        open.0,
                        open.1,
                        "Enter",
                        single.is_some(),
                        |t, w, cx| t.open_selected(w, cx),
                    ))
                    .child(item(
                        "m-download",
                        Icon::Download,
                        "Download…",
                        shortcut!("S"),
                        true,
                        |t, w, cx| t.download_selected(w, cx),
                    ))
                    .child(item(
                        "m-copy",
                        Icon::Copy,
                        "Copy path",
                        "",
                        true,
                        |t, _, cx| {
                            let keys = t.browser.selected_keys().join("\n");
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(keys));
                        },
                    ))
                    .child(theme::separator().my_1())
                    .child(item(
                        "m-rename",
                        Icon::Pencil,
                        "Rename…",
                        "F2",
                        write && single.is_some(),
                        |t, w, cx| t.ask_rename(w, cx),
                    ))
                    .child(item(
                        "m-move",
                        Icon::FolderInput,
                        "Move to…",
                        "",
                        write,
                        |t, w, cx| t.ask_move(w, cx),
                    ))
                    .child(item(
                        "m-delete",
                        Icon::Trash2,
                        "Delete…",
                        "Del",
                        write,
                        |t, w, cx| t.ask_delete(w, cx),
                    )),
            ),
        ))
    }
}

/// A quiet button for secondary places, such as the status line.
pub fn small(
    id: impl Into<gpui::ElementId>,
    icon: Icon,
    label: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .px_1()
        .rounded_sm()
        .text_xs()
        .text_color(theme::muted())
        .cursor_pointer()
        .hover(|s| s.bg(theme::raised()).text_color(theme::text()))
        .child(icon.draw(px(14.), theme::muted()))
        .child(label)
        .on_press(on_click)
}

/// Fills an empty area: an icon, what is going on and what to do about it.
pub fn message(
    icon: Icon,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
) -> gpui::Div {
    let detail = detail.into();
    div()
        .size_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_3()
        .p_4()
        .text_color(theme::muted())
        .child(icon.draw(px(48.), theme::border().blend(theme::muted().opacity(0.4))))
        .child(
            div()
                .text_size(px(16.))
                .text_color(theme::text())
                .text_center()
                .child(title.into()),
        )
        .when(!detail.is_empty(), |d| {
            d.child(div().max_w(px(420.)).text_center().child(detail))
        })
}
