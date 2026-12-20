// No console window next to the app. Debug builds keep it, for messages.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use gpui::{
    App, AppContext, Bounds, QuitMode, TaskExt, TitlebarOptions, WindowBounds, WindowOptions, px,
    size,
};
mod ui;

use ui::{AppView, Assets, bind_keys};

/// Image previews allocate and free buffers of many megabytes on short-lived
/// threads. By default glibc learns to keep such blocks, per thread arena, so
/// memory stayed at its peak. Fixed settings make it return them at once.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn return_freed_memory() {
    // SAFETY: plain tuning calls, made before any other thread exists.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 256 * 1024);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 1024 * 1024);
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
}

fn main() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    return_freed_memory();

    gpui_platform::application()
        .with_assets(Assets)
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            bind_keys(cx);
            let bounds = Bounds::centered(None, size(px(1100.), px(720.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(720.), px(420.))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("quioa".into()),
                        ..Default::default()
                    }),
                    app_id: Some("quioa".into()),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| AppView::new(window, cx)),
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
