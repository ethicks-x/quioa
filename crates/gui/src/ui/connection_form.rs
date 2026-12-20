use gpui::{
    App, Context, Entity, Focusable as _, Role, SharedString, Toggled, Window, div, prelude::*, px,
};

use super::{
    app::AppView,
    blocking,
    dialog::Dialog,
    icons::Icon,
    text_input::{Changed, TextInput},
    theme::{self, Look, Pressable, button},
};
use quioa_core::{
    config::{Connection, aws_endpoint, follow_region},
    s3::{self, Client},
};

const EXCLOUD: &str = "https://buckets.excloud.dev";

/// Decides which fields are shown first. It is not saved: opening the form
/// again guesses it from the endpoint.
#[derive(Clone, Copy, PartialEq)]
enum Provider {
    Aws,
    Excloud,
    Other,
}

impl Provider {
    fn of(endpoint: &str) -> Self {
        let endpoint = endpoint.trim_end_matches('/');
        if endpoint.ends_with(".amazonaws.com") {
            Self::Aws
        } else if endpoint == EXCLOUD {
            Self::Excloud
        } else {
            Self::Other
        }
    }
}

pub struct ConnectionForm {
    ix: Option<usize>,
    provider: Provider,
    /// Shows the fields that most people can leave alone.
    advanced: bool,
    name: Entity<TextInput>,
    endpoint: Entity<TextInput>,
    region: Entity<TextInput>,
    bucket: Entity<TextInput>,
    access_key: Entity<TextInput>,
    secret_key: Entity<TextInput>,
    session_token: Entity<TextInput>,
    path_style: bool,
    anonymous: bool,
    testing: bool,
    /// Ignores replies to tests of a form that was closed or tested again.
    test_id: u64,
    result: Option<Result<(), s3::Error>>,
}

impl ConnectionForm {
    pub fn new(ix: Option<usize>, connection: Option<Connection>, cx: &mut App) -> Self {
        let c = connection.unwrap_or_else(|| Connection {
            endpoint: "https://s3.us-east-1.amazonaws.com".into(),
            region: "us-east-1".into(),
            ..Default::default()
        });
        let mut input =
            |value: String, hint: &'static str| cx.new(|cx| TextInput::new(value, hint, cx));
        let provider = Provider::of(&c.endpoint);
        let endpoint = input(c.endpoint, "https://s3.example.com");
        let region = input(c.region, "us-east-1");
        // The endpoint field is hidden for AWS, so it has to keep up.
        let follower = endpoint.downgrade();
        cx.subscribe(&region, move |region, _: &Changed, cx| {
            let region = region.read(cx).text().trim().to_owned();
            follower
                .update(cx, |endpoint, cx| {
                    if let Some(new) = follow_region(endpoint.text(), &region) {
                        endpoint.set_text(new, cx);
                    }
                })
                .ok();
        })
        .detach();
        let mut input =
            |value: String, hint: &'static str| cx.new(|cx| TextInput::new(value, hint, cx));
        Self {
            ix,
            provider,
            advanced: !c.session_token.is_empty(),
            name: input(c.name, "Same as the bucket"),
            endpoint,
            region,
            bucket: input(c.bucket, "my-bucket"),
            access_key: input(c.access_key, "Like a user name"),
            secret_key: cx.new(|cx| TextInput::new(c.secret_key, "Like a password", cx).masked()),
            session_token: cx.new(|cx| {
                TextInput::new(c.session_token, "Only for temporary credentials", cx).masked()
            }),
            path_style: c.path_style,
            anonymous: c.anonymous,
            testing: false,
            test_id: 0,
            result: None,
        }
    }

    pub fn title(&self) -> SharedString {
        match self.ix {
            Some(_) => "Edit connection".into(),
            None => "Connect to a bucket".into(),
        }
    }

    pub fn first_field(&self) -> &Entity<TextInput> {
        match self.provider {
            Provider::Other => &self.endpoint,
            _ => &self.bucket,
        }
    }

    fn connection(&self, cx: &App) -> Connection {
        let get = |input: &Entity<TextInput>| input.read(cx).text().trim().to_owned();
        let bucket = get(&self.bucket);
        let name = get(&self.name);
        // Keys typed before switching to anonymous are not stored.
        let secret = |input| {
            if self.anonymous {
                String::new()
            } else {
                get(input)
            }
        };
        Connection {
            name: if name.is_empty() {
                bucket.clone()
            } else {
                name
            },
            endpoint: get(&self.endpoint),
            region: get(&self.region),
            bucket,
            path_style: self.path_style,
            anonymous: self.anonymous,
            access_key: secret(&self.access_key),
            secret_key: secret(&self.secret_key),
            session_token: secret(&self.session_token),
        }
    }

    fn set_endpoint(&mut self, endpoint: &str, region: &str, path_style: bool, cx: &mut App) {
        self.endpoint
            .update(cx, |i, cx| i.set_text(endpoint.to_owned(), cx));
        self.region
            .update(cx, |i, cx| i.set_text(region.to_owned(), cx));
        self.path_style = path_style;
        self.result = None;
    }
}

impl AppView {
    fn form(&mut self) -> Option<&mut ConnectionForm> {
        match &mut self.dialog {
            Some(Dialog::Connection(form)) => Some(form),
            _ => None,
        }
    }

    pub fn save_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.form() else { return };
        let connection = form.connection(cx);
        // Catches missing fields; a server that is down can still be saved.
        match Client::new(&connection) {
            Ok(_) => {
                let ix = form.ix;
                self.save_connection(ix, connection, window, cx);
            }
            Err(e) => {
                form.result = Some(Err(e));
                cx.notify();
            }
        }
    }

    fn test_form(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form() else { return };
        let connection = form.connection(cx);
        form.testing = true;
        form.result = None;
        form.test_id += 1;
        let (id, input) = (form.test_id, form.bucket.entity_id());
        let result = blocking(move || Client::new(&connection)?.test());
        cx.spawn(async move |this, cx| {
            let Ok(result) = result.await else { return };
            this.update(cx, |this, cx| {
                if let Some(form) = this.form()
                    && form.test_id == id
                    && form.bucket.entity_id() == input
                {
                    form.testing = false;
                    form.result = Some(result);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub fn render_form(&self, form: &ConnectionForm, cx: &mut Context<Self>) -> gpui::Div {
        let field = |label: &'static str, input: &Entity<TextInput>| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(110.))
                        .flex_none()
                        .text_color(theme::muted())
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(input.clone()))
        };
        let provider = |id: &'static str,
                        icon: Icon,
                        label: &'static str,
                        provider: Provider,
                        (endpoint, path): (&'static str, bool)| {
            let chosen = form.provider == provider;
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .py_2()
                .rounded_md()
                .border_1()
                .border_color(if chosen {
                    theme::link()
                } else {
                    theme::border()
                })
                .when(chosen, |d| d.bg(theme::selection()))
                .child(icon.draw(px(22.), theme::text()))
                .child(label)
                // Choosing it again would reset what was typed.
                .when(!chosen, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(theme::raised()))
                        .on_press(cx.listener(move |this, _, window, cx| {
                            // Taken out so that its inputs can be updated through `cx`.
                            if let Some(Dialog::Connection(mut form)) = this.dialog.take() {
                                form.provider = provider;
                                form.set_endpoint(endpoint, "us-east-1", path, cx);
                                window.focus(&form.first_field().focus_handle(cx), cx);
                                this.dialog = Some(Dialog::Connection(form));
                            }
                            cx.notify();
                        }))
                })
        };
        let check =
            |id: &'static str, label: &'static str, on: bool, toggle: fn(&mut ConnectionForm)| {
                div()
                    .id(id)
                    .role(Role::CheckBox)
                    .aria_label(label)
                    .aria_toggled(if on { Toggled::True } else { Toggled::False })
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .child(if on {
                        Icon::SquareCheck.small(theme::link())
                    } else {
                        Icon::Square.small(theme::muted())
                    })
                    .child(label)
                    .on_press(cx.listener(move |this, _, _, cx| {
                        if let Some(form) = this.form() {
                            toggle(form);
                            form.result = None;
                        }
                        cx.notify();
                    }))
            };
        let note = |icon: Icon, text: &'static str| {
            div()
                .flex()
                .items_start()
                .gap_2()
                .text_xs()
                .text_color(theme::muted())
                .child(icon.draw(px(14.), theme::muted()).mt(px(2.)))
                .child(div().flex_1().min_w_0().child(text))
        };
        let aws = form.provider == Provider::Aws;
        let other = form.provider == Provider::Other;
        let advanced = form.advanced;
        let result: Option<(SharedString, bool)> = if form.testing {
            Some(("Testing…".into(), true))
        } else {
            form.result.as_ref().map(|r| match r {
                Ok(()) => ("It works. You can save this connection.".into(), true),
                Err(e) => (e.to_string().into(), false),
            })
        };
        let region = match &form.result {
            Some(Err(s3::Error::Status { region, .. })) => region.clone(),
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_color(theme::muted())
                    .child("Where is your bucket?"),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .pb_1()
                    .child(provider(
                        "p-aws",
                        Icon::Cloud,
                        "Amazon S3",
                        Provider::Aws,
                        ("https://s3.us-east-1.amazonaws.com", false),
                    ))
                    .child(provider(
                        "p-excloud",
                        Icon::Database,
                        "Excloud",
                        Provider::Excloud,
                        (EXCLOUD, true),
                    ))
                    .child(provider(
                        "p-other",
                        Icon::Server,
                        "Other server",
                        Provider::Other,
                        ("", true),
                    )),
            )
            .when(other, |d| d.child(field("Server address", &form.endpoint)))
            .child(field("Bucket name", &form.bucket))
            .when(aws, |d| d.child(field("Region", &form.region)))
            .child(check(
                "anonymous",
                "Public bucket: connect without keys (read-only)",
                form.anonymous,
                |f| f.anonymous = !f.anonymous,
            ))
            .when(!form.anonymous, |d| {
                d.child(field("Access key", &form.access_key))
                    .child(field("Secret key", &form.secret_key))
                    .child(note(
                        Icon::KeyRound,
                        "Your storage provider gives you both keys. They are saved \
                         unencrypted, in a file only your user can read.",
                    ))
            })
            .child(
                div()
                    .id("advanced")
                    .role(Role::Button)
                    .aria_label("More options")
                    .aria_expanded(advanced)
                    .flex()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .text_color(theme::link())
                    .child(
                        if advanced {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        }
                        .small(theme::link()),
                    )
                    .child("More options")
                    .on_press(cx.listener(|this, _, _, cx| {
                        if let Some(form) = this.form() {
                            form.advanced = !form.advanced;
                        }
                        cx.notify();
                    })),
            )
            .when(advanced, |d| {
                d.child(field("Display name", &form.name))
                    .when(!other, |d| d.child(field("Server address", &form.endpoint)))
                    .when(!aws, |d| d.child(field("Region", &form.region)))
                    .when(!form.anonymous, |d| {
                        d.child(field("Session token", &form.session_token))
                    })
                    .child(check(
                        "path-style",
                        "Path-style URLs (most non-AWS servers need this)",
                        form.path_style,
                        |f| f.path_style = !f.path_style,
                    ))
            })
            .when_some(result, |d, (text, fine)| {
                d.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(
                            if form.testing {
                                Icon::Clock.small(theme::muted())
                            } else if fine {
                                Icon::CircleCheck.small(theme::green())
                            } else {
                                Icon::CircleAlert.small(theme::danger_text())
                            }
                            .mt(px(2.)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(if fine {
                                    theme::text()
                                } else {
                                    theme::danger_text()
                                })
                                .child(text),
                        ),
                )
            })
            .when_some(region, |d, region| {
                let label = format!("Use {region}");
                d.child(div().flex().child(button(
                    "use-region",
                    Icon::Globe,
                    label,
                    Look::Primary,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(Dialog::Connection(mut form)) = this.dialog.take() {
                            let endpoint = aws_endpoint(form.endpoint.read(cx).text(), &region);
                            let path = form.path_style;
                            form.set_endpoint(&endpoint, &region, path, cx);
                            this.dialog = Some(Dialog::Connection(form));
                        }
                        this.test_form(cx);
                    }),
                )))
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(button(
                        "cancel",
                        None,
                        "Cancel",
                        Look::Normal,
                        cx.listener(|this, _, window, cx| this.close_dialog(window, cx)),
                    ))
                    .child(button(
                        "test",
                        None,
                        "Test connection",
                        if form.testing {
                            Look::Disabled
                        } else {
                            Look::Normal
                        },
                        cx.listener(|this, _, _, cx| this.test_form(cx)),
                    ))
                    .child(button(
                        "save",
                        Icon::Check,
                        "Save and connect",
                        Look::Primary,
                        cx.listener(|this, _, window, cx| this.save_form(window, cx)),
                    )),
            )
    }
}
