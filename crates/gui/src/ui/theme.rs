use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering::Relaxed},
};

use gpui::{
    ClickEvent, Context, Div, ElementId, Hsla, MouseButton, Role, SharedString, Stateful, Window,
    div, prelude::*, px, rgb, rgba,
};

use super::icons::Icon;

pub fn bg() -> Hsla {
    rgb(0x1b1d22).into()
}
pub fn panel() -> Hsla {
    rgb(0x23262d).into()
}
pub fn raised() -> Hsla {
    rgb(0x2e323b).into()
}
pub fn border() -> Hsla {
    rgb(0x3a3f4a).into()
}
pub fn text() -> Hsla {
    rgb(0xe3e5ea).into()
}
pub fn muted() -> Hsla {
    rgb(0x9aa1af).into()
}
pub fn accent() -> Hsla {
    rgb(0x2b66c9).into()
}
pub fn selection() -> Hsla {
    rgba(0x3d7be055).into()
}
pub fn danger() -> Hsla {
    rgb(0xb83c3c).into()
}
/// `danger` is a fill; as text it would be too dark to read.
pub fn danger_text() -> Hsla {
    rgb(0xf28b82).into()
}
pub fn link() -> Hsla {
    rgb(0x7fb0ff).into()
}
pub fn yellow() -> Hsla {
    rgb(0xe8b84f).into()
}
pub fn green() -> Hsla {
    rgb(0x6cc788).into()
}
pub fn teal() -> Hsla {
    rgb(0x5cc5c0).into()
}
pub fn purple() -> Hsla {
    rgb(0xb794f4).into()
}
pub fn pink() -> Hsla {
    rgb(0xf08fb5).into()
}
/// `secondary!("a")` is cmd-a on macOS and ctrl-a elsewhere.
#[cfg(target_os = "macos")]
macro_rules! secondary {
    ($key:literal) => {
        concat!("cmd-", $key)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! secondary {
    ($key:literal) => {
        concat!("ctrl-", $key)
    };
}
pub(super) use secondary;

/// The same shortcut as shown to people: `shortcut!("A")` is "Ctrl+A" or "⌘A".
#[cfg(target_os = "macos")]
macro_rules! shortcut {
    ($key:literal) => {
        concat!("⌘", $key)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! shortcut {
    ($key:literal) => {
        concat!("Ctrl+", $key)
    };
}
pub(super) use shortcut;

fn installed(cx: &gpui::App, names: &[&'static str], fallback: &'static str) -> SharedString {
    let fonts = cx.text_system().all_font_names();
    names
        .iter()
        .copied()
        .find(|name| fonts.iter().any(|f| f == name))
        .unwrap_or(fallback)
        .into()
}

/// GPUI has no generic "monospace" family, so pick one that is installed.
pub fn mono(cx: &gpui::App) -> SharedString {
    static FONT: OnceLock<SharedString> = OnceLock::new();
    const NAMES: [&str; 7] = [
        "JetBrains Mono",
        "Noto Sans Mono",
        "DejaVu Sans Mono",
        "Liberation Mono",
        "Ubuntu Mono",
        "Menlo",
        "Consolas",
    ];
    FONT.get_or_init(|| installed(cx, &NAMES, "Courier New"))
        .clone()
}

/// GPUI's default UI font on Linux shows no bold or italic.
pub fn sans(cx: &gpui::App) -> SharedString {
    static FONT: OnceLock<SharedString> = OnceLock::new();
    const NAMES: [&str; 5] = [
        "Noto Sans",
        "DejaVu Sans",
        "Liberation Sans",
        "Ubuntu",
        "Cantarell",
    ];
    if cfg!(target_os = "linux") {
        FONT.get_or_init(|| installed(cx, &NAMES, ".SystemUIFont"))
            .clone()
    } else {
        ".SystemUIFont".into()
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Look {
    Normal,
    Primary,
    Danger,
    Disabled,
}

/// Click handling that leaves keyboard focus where it is. A control that took
/// focus and then got disabled or removed would leave the keyboard dead.
pub trait Pressable: StatefulInteractiveElement + Sized {
    fn on_press(self, f: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static) -> Self {
        self.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(f)
    }
}
impl Pressable for Stateful<Div> {}

static TIPS_HIDDEN: AtomicBool = AtomicBool::new(false);

/// A tip would cover the menu or dialog that its own button just opened.
pub fn hide_tips(hidden: bool) {
    TIPS_HIDDEN.store(hidden, Relaxed);
}

/// Small text shown while the pointer rests on a control.
struct Tooltip(SharedString);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if TIPS_HIDDEN.load(Relaxed) {
            return div();
        }
        div()
            .px_2()
            .py_1()
            .max_w(px(320.))
            .rounded_md()
            .border_1()
            .border_color(border())
            .bg(raised())
            .shadow_md()
            .font_family(sans(cx))
            .text_size(px(12.))
            .text_color(text())
            .child(self.0.clone())
    }
}

pub trait Tip: StatefulInteractiveElement + Sized {
    fn tip(self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        self.tooltip(move |_, cx| cx.new(|_| Tooltip(text.clone())).into())
    }
}
impl Tip for Stateful<Div> {}

pub fn button(
    id: impl Into<ElementId>,
    icon: impl Into<Option<Icon>>,
    label: impl Into<SharedString>,
    look: Look,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let fill = match look {
        Look::Primary => accent(),
        Look::Danger => danger(),
        _ => raised(),
    };
    let label = label.into();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .h(px(30.))
        .px_2p5()
        .rounded_md()
        .bg(fill)
        .text_color(text())
        .whitespace_nowrap()
        .children(icon.into().map(|icon| icon.small(text())))
        .child(label)
        .map(|b| {
            if look == Look::Disabled {
                b.opacity(0.4)
            } else {
                b.cursor_pointer()
                    .hover(|s| s.opacity(0.85))
                    .on_press(on_click)
            }
        })
}

/// A button without a label. `tip` names it, for the pointer and for screen
/// readers, so it is not optional.
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: Icon,
    tip: impl Into<SharedString>,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let tip = tip.into();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(tip.clone())
        .tip(tip)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(26.))
        .rounded_md()
        .child(icon.small(text()))
        .map(|b| {
            if enabled {
                b.cursor_pointer()
                    .hover(|s| s.bg(border()))
                    .on_press(on_click)
            } else {
                b.opacity(0.35)
            }
        })
}

pub fn separator() -> Div {
    div().h(px(1.)).w_full().flex_none().bg(border())
}
