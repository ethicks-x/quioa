mod app;
mod browser;
mod connection_form;
mod dialog;
mod icons;
mod preview_pane;
mod text_input;
mod theme;
mod transfers;

pub use app::{AppView, bind_keys};
pub use icons::Assets;

use futures::channel::oneshot;

/// Runs blocking work on its own short-lived thread, so a slow server never
/// occupies GPUI's shared executor.
fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> oneshot::Receiver<T> {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx
}
