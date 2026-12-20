use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};

use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    App, Context, Entity, ExternalPaths, FocusHandle, Focusable, KeyBinding, PathPromptOptions,
    Pixels, Point, SharedString, UniformListScrollHandle, Window, actions, div, prelude::*, px,
};

use super::{
    blocking,
    browser::SIDEBAR_WIDTH,
    connection_form::ConnectionForm,
    dialog::{Choice, Dialog, PromptAction},
    icons::Icon,
    preview_pane::{PREVIEW_SHARE, PreviewState},
    text_input::{self, Changed, TextInput},
    theme::{self, Look, icon_button, secondary},
};
use quioa_core::{
    browser::{self, Browser, SortBy},
    config::{Config, Connection},
    format::plural,
    s3::{self, Cancel, Client},
    transfer::{self, Job, Manager, Plan, State, Work},
};

actions!(
    quioa,
    [
        Open,
        GoUp,
        Rename,
        MoveTo,
        DeleteSelected,
        Refresh,
        SelectAll,
        SelectNext,
        SelectPrev,
        ExtendNext,
        ExtendPrev,
        Dismiss,
        Submit,
        NextField,
        PrevField,
        Download,
        Upload,
        NewFolder,
        Help,
    ]
);

pub fn bind_keys(cx: &mut App) {
    let browser = Some("Browser");
    cx.bind_keys([
        KeyBinding::new("enter", Open, browser),
        KeyBinding::new("backspace", GoUp, browser),
        KeyBinding::new("alt-up", GoUp, browser),
        KeyBinding::new("f2", Rename, browser),
        KeyBinding::new("delete", DeleteSelected, browser),
        KeyBinding::new("f5", Refresh, browser),
        KeyBinding::new(secondary!("a"), SelectAll, browser),
        KeyBinding::new(secondary!("s"), Download, browser),
        KeyBinding::new(secondary!("u"), Upload, browser),
        KeyBinding::new(secondary!("shift-n"), NewFolder, browser),
        KeyBinding::new("down", SelectNext, browser),
        KeyBinding::new("up", SelectPrev, browser),
        KeyBinding::new("shift-down", ExtendNext, browser),
        KeyBinding::new("shift-up", ExtendPrev, browser),
        KeyBinding::new("escape", Dismiss, None),
        KeyBinding::new("f1", Help, None),
        KeyBinding::new("enter", Submit, Some("Dialog")),
        KeyBinding::new("tab", NextField, Some("Dialog")),
        KeyBinding::new("shift-tab", PrevField, Some("Dialog")),
    ]);
    text_input::bind_keys(cx);
}

pub struct AppView {
    pub config: Config,
    config_path: PathBuf,

    pub active: Option<usize>,
    pub client: Option<Client>,
    pub browser: Browser,
    pub filter: Entity<TextInput>,
    pub scroll: UniformListScrollHandle,
    pub focus: FocusHandle,

    pub preview: PreviewState,
    pub preview_cancel: Cancel,
    /// Show Markdown, reStructuredText and SVG files as written. Stays on for
    /// the next file, so that the arrow keys can go through several.
    pub show_source: bool,

    pub manager: Manager,
    pub jobs: Vec<Arc<Job>>,
    uploads_pending: bool,
    quitting: bool,

    pub dialog: Option<Dialog>,
    pub dialog_focus: FocusHandle,
    pub menu: Option<Point<Pixels>>,
    pub notice: Option<(bool, SharedString)>,
    /// Width of the file list, to leave out what doesn't fit. Set by `render`.
    pub list_width: Pixels,
}

impl Focusable for AppView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl AppView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (config_path, config, notice) = match Config::default_path() {
            Ok(path) => match Config::load(&path) {
                Ok(config) => (path, config, None),
                Err(e) => (
                    path,
                    Config::default(),
                    Some((true, format!("{e:#}").into())),
                ),
            },
            Err(e) => (
                PathBuf::new(),
                Config::default(),
                Some((true, format!("{e:#}").into())),
            ),
        };
        // Never overwrite a file that could not be read.
        let config_path = if notice.is_some() {
            PathBuf::new()
        } else {
            config_path
        };

        let filter = cx.new(|cx| {
            TextInput::new("", "Filter this folder", cx)
                .icon(Icon::Search)
                .no_tab_stop()
        });
        cx.subscribe(&filter, |this, _, _: &Changed, cx| {
            let text = this.filter.read(cx).text().to_owned();
            this.browser.set_filter(&text);
            cx.notify();
        })
        .detach();

        let (manager, mut wake) = Manager::new();
        cx.spawn(async move |this, cx| {
            while wake.next().await.is_some() {
                if this
                    .update(cx, |this, cx| this.transfers_changed(cx))
                    .is_err()
                {
                    break;
                }
                // At most five redraws a second while transferring.
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
            }
        })
        .detach();

        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.may_close(window, cx))
                .unwrap_or(true)
        });

        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            config,
            config_path,
            active: None,
            client: None,
            browser: Browser::default(),
            filter,
            scroll: UniformListScrollHandle::new(),
            focus,
            preview: PreviewState::Closed,
            preview_cancel: Cancel::default(),
            show_source: false,
            manager,
            jobs: Vec::new(),
            uploads_pending: false,
            quitting: false,
            dialog: None,
            dialog_focus: cx.focus_handle(),
            menu: None,
            notice,
            list_width: px(0.),
        }
    }

    pub fn error(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some((true, message.into()));
        cx.notify();
    }

    // ---- connections ----

    pub fn connect(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.close_preview(window, cx);
        self.active = Some(ix);
        self.notice = None;
        match Client::new(&self.config.connections[ix]) {
            Ok(client) => {
                self.client = Some(client);
                self.navigate(String::new(), window, cx);
            }
            Err(e) => {
                self.client = None;
                self.menu = None;
                self.browser.fail(e);
            }
        }
        cx.notify();
    }

    pub fn save_connection(
        &mut self,
        ix: Option<usize>,
        connection: Connection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ix = match ix {
            Some(ix) => {
                self.config.connections[ix] = connection;
                ix
            }
            None => {
                self.config.connections.push(connection);
                self.config.connections.len() - 1
            }
        };
        self.close_dialog(window, cx);
        self.connect(ix, window, cx);
        self.save_config(cx);
    }

    fn save_config(&mut self, cx: &mut Context<Self>) {
        if self.config_path.as_os_str().is_empty() {
            self.error("The connections file could not be read at startup, so changes are kept for this session only.", cx);
        } else if let Err(e) = self.config.save(&self.config_path) {
            self.error(format!("{e:#}"), cx);
        }
    }

    pub fn edit_connection(
        &mut self,
        ix: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let connection = ix.map(|ix| self.config.connections[ix].clone());
        let form = ConnectionForm::new(ix, connection, cx);
        window.focus(&form.first_field().focus_handle(cx), cx);
        self.dialog = Some(Dialog::Connection(Box::new(form)));
        cx.notify();
    }

    // ---- listing ----

    pub fn navigate(&mut self, prefix: String, window: &mut Window, cx: &mut Context<Self>) {
        self.browser.navigate(prefix);
        self.filter.update(cx, |f, cx| f.set_text("", cx));
        self.refresh(cx);
        self.scroll = UniformListScrollHandle::new();
        window.focus(&self.focus, cx);
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.browser.clear();
        self.menu = None;
        self.load_page(cx);
        cx.notify();
    }

    pub fn load_page(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(request) = self.browser.begin_page() else {
            return;
        };
        let listing = request.listing;
        let page = blocking(move || request.run(&client));
        cx.spawn(async move |this, cx| {
            let Ok(page) = page.await else { return };
            this.update(cx, |this, cx| {
                if this.browser.finish_page(listing, page) {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub fn sort_by(&mut self, by: SortBy, cx: &mut Context<Self>) {
        self.browser.sort_by(by);
        cx.notify();
    }

    // ---- selection ----

    pub fn select_row(&mut self, row: usize, toggle: bool, extend: bool, cx: &mut Context<Self>) {
        self.browser.select_row(row, toggle, extend);
        cx.notify();
    }

    fn step(&mut self, by: isize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.browser.step(by, extend) else {
            return;
        };
        cx.notify();
        self.scroll
            .scroll_to_item(row, gpui::ScrollStrategy::Nearest);
        self.preview_follows_selection(window, cx);
    }

    pub fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(entry) = self.browser.single().cloned() else {
            return;
        };
        let key = entry.key(self.browser.prefix());
        if entry.is_dir {
            self.navigate(key, window, cx);
        } else {
            self.show_preview(key, None, window, cx);
        }
    }

    pub fn go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.client.is_some()
            && let Some(parent) = self.browser.parent()
        {
            self.navigate(parent, window, cx);
        }
    }

    // ---- changes ----

    pub fn can_write(&self) -> bool {
        self.client.as_ref().is_some_and(Client::can_write)
    }

    /// Runs a long operation behind a cancellable dialog, then shows `then`.
    pub fn run<T: Send + 'static>(
        &mut self,
        label: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Client, &Cancel, &dyn Fn(usize, usize)) -> s3::Result<T> + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.menu = None;
        self.notice = None;
        let cancel = Cancel::default();
        let progress = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)));
        self.dialog = Some(Dialog::Busy {
            label: label.into(),
            progress: progress.clone(),
            cancel: cancel.clone(),
        });
        window.focus(&self.dialog_focus, cx);
        let listing = self.browser.listing();

        let (wake, mut woken) = mpsc::channel::<()>(0);
        let result = blocking(move || {
            work(&client, &cancel, &|done, total| {
                progress.0.store(done, Relaxed);
                progress.1.store(total, Relaxed);
                let _ = wake.clone().try_send(());
            })
        });
        // Ends by itself when the worker drops its sender.
        cx.spawn(async move |this, cx| {
            while woken.next().await.is_some() {
                this.update(cx, |_, cx| cx.notify()).ok();
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            let result = result.await;
            this.update_in(cx, |this, window, cx| {
                this.close_dialog(window, cx);
                match result {
                    Ok(Ok(value)) => then(this, value, window, cx),
                    Ok(Err(s3::Error::Cancelled)) => {}
                    Ok(Err(e)) => {
                        // Part of the work may have happened.
                        if this.browser.listing() == listing {
                            this.refresh(cx);
                        }
                        this.error(e.to_string(), cx);
                    }
                    Err(_) => this.error("The operation stopped unexpectedly", cx),
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub fn ask_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keys = self.browser.selected_keys();
        if keys.is_empty() || !self.can_write() {
            return;
        }
        let label = match self.browser.single() {
            Some(entry) => format!("\"{}\"", entry.name),
            None => plural(keys.len(), "selected item"),
        };
        self.run(
            "Counting objects…",
            window,
            cx,
            move |client, cancel, _| client.expand(&keys, cancel),
            move |this, objects, window, cx| {
                if objects.is_empty() {
                    return this.refresh(cx);
                }
                let body = format!(
                    "{} will be deleted ({}). This can't be undone.",
                    label,
                    plural(objects.len(), "object")
                );
                this.confirm(
                    "Delete",
                    body,
                    vec![("Delete".into(), Look::Danger, Choice::Delete(objects))],
                    window,
                    cx,
                );
            },
        );
    }

    pub fn confirm(
        &mut self,
        title: impl Into<SharedString>,
        body: impl Into<SharedString>,
        choices: Vec<(SharedString, Look, Choice)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dialog = Some(Dialog::Confirm {
            title: title.into(),
            body: body.into(),
            choices,
        });
        window.focus(&self.dialog_focus, cx);
        cx.notify();
    }

    pub fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        self.close_dialog(window, cx);
        match choice {
            Choice::Delete(keys) => {
                self.close_preview(window, cx);
                self.run(
                    "Deleting…",
                    window,
                    cx,
                    move |client, cancel, progress| client.delete_many(&keys, cancel, progress),
                    |this, (), _, cx| this.refresh(cx),
                );
            }
            Choice::RemoveConnection(ix) => {
                self.config.connections.remove(ix);
                if self.active == Some(ix) {
                    self.close_preview(window, cx);
                    self.active = None;
                    self.client = None;
                    self.menu = None;
                    self.browser.navigate(String::new());
                } else if let Some(active) = &mut self.active
                    && *active > ix
                {
                    *active -= 1;
                }
                self.save_config(cx);
            }
            Choice::Start {
                client,
                plan,
                replace,
            } => self.start(client, plan, replace, cx),
            Choice::Quit => {
                self.quitting = true;
                for job in &self.jobs {
                    if job.is_active() {
                        self.manager.cancel(job);
                    }
                }
                // A stalled connection must not hold the window open.
                cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let active = self.jobs.iter().filter(|j| j.is_active()).count();
        if active == 0 {
            return true;
        }
        if !self.quitting {
            self.confirm(
                "Quit quioa?",
                format!(
                    "{} still running. Quitting cancels them.",
                    plural(active, "transfer")
                ),
                vec![(
                    "Cancel transfers and quit".into(),
                    Look::Danger,
                    Choice::Quit,
                )],
                window,
                cx,
            );
        }
        false
    }

    pub fn submit_prompt(
        &mut self,
        action: PromptAction,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let moved = |this: &mut Self, (), window: &mut Window, cx: &mut Context<Self>| {
            this.close_preview(window, cx);
            this.refresh(cx);
        };
        match action {
            PromptAction::NewFolder => {
                let key = browser::child_key(self.browser.prefix(), &value);
                let key = key.map_err(|e| e.to_string())? + "/";
                self.run(
                    "Creating folder…",
                    window,
                    cx,
                    move |client, _, _| client.new_folder(&key),
                    |this, (), _, cx| this.refresh(cx),
                );
            }
            PromptAction::Rename(from) => {
                let slash = if from.ends_with('/') { "/" } else { "" };
                let to = browser::child_key(self.browser.prefix(), &value);
                let to = to.map_err(|e| e.to_string())? + slash;
                self.run(
                    "Renaming…",
                    window,
                    cx,
                    move |client, cancel, progress| client.rename(&[(from, to)], cancel, progress),
                    moved,
                );
            }
            PromptAction::Move(keys) => {
                let moves = browser::move_targets(self.browser.prefix(), keys, &value)
                    .map_err(|e| e.to_string())?;
                self.run(
                    "Moving…",
                    window,
                    cx,
                    move |client, cancel, progress| client.rename(&moves, cancel, progress),
                    moved,
                );
            }
            PromptAction::OpenKey => {
                let key = value.trim_start_matches('/').to_owned();
                s3::check_key(&key).map_err(|e| e.to_string())?;
                self.close_dialog(window, cx);
                self.show_preview(key, None, window, cx);
            }
        }
        Ok(())
    }

    pub fn prompt(
        &mut self,
        title: &'static str,
        hint: &'static str,
        input: TextInput,
        action: PromptAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        let input = cx.new(|_| input);
        window.focus(&input.focus_handle(cx), cx);
        self.dialog = Some(Dialog::Prompt {
            title,
            hint,
            input,
            error: None,
            action,
        });
        cx.notify();
    }

    pub fn ask_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_write() {
            let input = TextInput::new("", "Folder name", cx);
            self.prompt("New folder", "", input, PromptAction::NewFolder, window, cx);
        }
    }

    pub fn ask_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.browser.single().cloned().filter(|_| self.can_write()) else {
            return;
        };
        let stem = match entry.name.rfind('.') {
            Some(dot) if dot > 0 && !entry.is_dir => dot,
            _ => entry.name.len(),
        };
        let input = TextInput::new(entry.name.to_string(), "New name", cx).select(0..stem);
        let hint = if entry.is_dir {
            "S3 has no real rename: every object inside is copied, then the originals are deleted."
        } else {
            ""
        };
        let action = PromptAction::Rename(entry.key(self.browser.prefix()));
        self.prompt("Rename", hint, input, action, window, cx);
    }

    pub fn ask_move(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keys = self.browser.selected_keys();
        if !keys.is_empty() && self.can_write() {
            let input = TextInput::new(self.browser.prefix().to_owned(), "folder/subfolder", cx);
            let hint = "Destination folder in this bucket. Leave empty for the top level.";
            self.prompt("Move to", hint, input, PromptAction::Move(keys), window, cx);
        }
    }

    pub fn ask_open_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = TextInput::new("", "path/to/file.txt", cx);
        let hint = "The exact key of an object in this bucket.";
        self.prompt(
            "Open by key",
            hint,
            input,
            PromptAction::OpenKey,
            window,
            cx,
        );
    }

    pub fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
        } else if let Some(dialog) = &self.dialog {
            if let Dialog::Busy { cancel, .. } = dialog {
                cancel.cancel();
            } else {
                self.close_dialog(window, cx);
            }
        } else if !self.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        } else if !matches!(self.preview, PreviewState::Closed) {
            self.close_preview(window, cx);
        } else {
            self.browser.select_none();
        }
        cx.notify();
    }

    pub fn show_help(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Another dialog may hold typed text or a running operation.
        if self.dialog.is_none() {
            self.menu = None;
            self.dialog = Some(Dialog::Help);
            window.focus(&self.dialog_focus, cx);
            cx.notify();
        }
    }

    // ---- transfers ----

    pub fn download_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        match self.browser.single() {
            Some(entry) if !entry.is_dir => {
                let key = entry.key(self.browser.prefix());
                self.download_one(key, cx);
            }
            _ => self.download_many(window, cx),
        }
    }

    pub fn download_one(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let name = transfer::safe_path(key.rsplit('/').next().unwrap_or(&key));
        let folder = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let path = cx.prompt_for_new_path(&folder, name.to_str());
        cx.spawn(async move |this, cx| {
            let path = path.await;
            this.update(cx, |this, cx| match path {
                Ok(Ok(Some(dest))) => {
                    // The save dialog already asked about replacing.
                    let work = Work::Download {
                        key,
                        dest,
                        replace: true,
                    };
                    this.start(
                        client,
                        Plan {
                            items: vec![(work, false)],
                        },
                        true,
                        cx,
                    );
                }
                Ok(Err(e)) => this.error(format!("No file dialog: {e}"), cx),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    fn download_many(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keys = self.browser.selected_keys();
        if keys.is_empty() {
            return;
        }
        let client = self.client.clone();
        let prefix = self.browser.prefix().to_owned();
        let folder = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Download here".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let folder = folder.await;
            this.update_in(cx, |this, window, cx| match folder {
                Ok(Ok(Some(paths))) => {
                    let (Some(dir), Some(client)) = (paths.into_iter().next(), client) else {
                        return;
                    };
                    let worker = client.clone();
                    this.run(
                        "Preparing download…",
                        window,
                        cx,
                        move |_, cancel, _| {
                            transfer::plan_download(&worker, &prefix, &keys, &dir, cancel)
                        },
                        move |this, plan, window, cx| this.start_or_ask(client, plan, window, cx),
                    );
                }
                Ok(Err(e)) => this.error(format!("No file dialog: {e}"), cx),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    pub fn pick_uploads(&mut self, folders: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if !self.can_write() {
            return;
        }
        // Linux file dialogs pick either files or folders, not both.
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: !folders,
            directories: folders,
            multiple: true,
            prompt: Some("Upload".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let paths = paths.await;
            this.update_in(cx, |this, window, cx| match paths {
                Ok(Ok(Some(paths))) => this.upload(paths, window, cx),
                Ok(Err(e)) => this.error(format!("No file dialog: {e}"), cx),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    pub fn upload(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.dialog.is_some() || paths.is_empty() {
            return;
        }
        if !self.can_write() {
            return self.error("This connection is anonymous, so it is read-only.", cx);
        }
        let prefix = self.browser.prefix().to_owned();
        self.run(
            "Preparing upload…",
            window,
            cx,
            move |client, cancel, _| transfer::plan_upload(client, &prefix, &paths, cancel),
            move |this, plan, window, cx| this.start_or_ask(client, plan, window, cx),
        );
    }

    fn start_or_ask(
        &mut self,
        client: Client,
        plan: Plan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let conflicts = plan.conflicts();
        if conflicts == 0 {
            return self.start(client, plan, true, cx);
        }
        let mut choices = Vec::new();
        let start = |plan, replace| Choice::Start {
            client: client.clone(),
            plan,
            replace,
        };
        if conflicts < plan.items.len() {
            let items = plan.items.iter().filter(|(_, c)| !c).cloned().collect();
            choices.push((
                "Skip existing".into(),
                Look::Normal,
                start(Plan { items }, false),
            ));
        }
        let body = format!(
            "{} of {} already exist at the destination.",
            conflicts,
            plural(plan.items.len(), "file")
        );
        choices.push(("Replace".into(), Look::Danger, start(plan, true)));
        self.confirm("Replace files?", body, choices, window, cx);
    }

    fn start(&mut self, client: Client, plan: Plan, replace: bool, cx: &mut Context<Self>) {
        for (work, exists) in plan.items {
            if exists && !replace {
                continue;
            }
            self.uploads_pending |= matches!(work, Work::Upload { .. });
            self.jobs.push(self.manager.add(&client, work));
        }
        cx.notify();
    }

    fn transfers_changed(&mut self, cx: &mut Context<Self>) {
        if !self.jobs.iter().any(|j| j.is_active()) {
            if self.quitting {
                cx.quit();
            }
            if std::mem::take(&mut self.uploads_pending)
                && self
                    .jobs
                    .iter()
                    .any(|j| j.is_upload() && j.state() == State::Done)
            {
                self.refresh(cx);
            }
        }
        cx.notify();
    }

    fn submit(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<Self>) {
        self.submit_dialog(window, cx);
    }
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = match self.preview {
            PreviewState::Closed => 0.,
            PreviewState::Open { .. } => PREVIEW_SHARE,
        };
        self.list_width = window.viewport_size().width * (1. - preview) - px(SIDEBAR_WIDTH);
        theme::hide_tips(self.menu.is_some() || self.dialog.is_some());
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme::bg())
            .text_color(theme::text())
            .text_size(px(13.))
            .font_family(theme::sans(cx))
            .on_action(cx.listener(Self::dismiss))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(|this, _: &Help, w, cx| this.show_help(w, cx)))
            .on_action(cx.listener(|_, _: &NextField, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &PrevField, window, cx| window.focus_prev(cx)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.render_sidebar(cx))
                    .child(
                        div()
                            .key_context("Browser")
                            .track_focus(&self.focus)
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .on_action(
                                cx.listener(|this, _: &Open, w, cx| this.open_selected(w, cx)),
                            )
                            .on_action(cx.listener(|this, _: &GoUp, w, cx| this.go_up(w, cx)))
                            .on_action(
                                cx.listener(|this, _: &Rename, w, cx| this.ask_rename(w, cx)),
                            )
                            .on_action(cx.listener(|this, _: &MoveTo, w, cx| this.ask_move(w, cx)))
                            .on_action(
                                cx.listener(|this, _: &DeleteSelected, w, cx| {
                                    this.ask_delete(w, cx)
                                }),
                            )
                            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.refresh(cx)))
                            .on_action(cx.listener(|this, _: &Download, w, cx| {
                                this.download_selected(w, cx)
                            }))
                            .on_action(cx.listener(|this, _: &Upload, w, cx| {
                                this.pick_uploads(false, w, cx)
                            }))
                            .on_action(
                                cx.listener(|this, _: &NewFolder, w, cx| {
                                    this.ask_new_folder(w, cx)
                                }),
                            )
                            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                                this.browser.select_all();
                                cx.notify();
                            }))
                            .on_action(
                                cx.listener(|this, _: &SelectNext, w, cx| {
                                    this.step(1, false, w, cx)
                                }),
                            )
                            .on_action(cx.listener(|this, _: &SelectPrev, w, cx| {
                                this.step(-1, false, w, cx)
                            }))
                            .on_action(
                                cx.listener(|this, _: &ExtendNext, w, cx| {
                                    this.step(1, true, w, cx)
                                }),
                            )
                            .on_action(
                                cx.listener(|this, _: &ExtendPrev, w, cx| {
                                    this.step(-1, true, w, cx)
                                }),
                            )
                            .drag_over::<ExternalPaths>(|style, _, _, _| {
                                style.bg(theme::selection())
                            })
                            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                                this.upload(paths.paths().to_vec(), window, cx)
                            }))
                            .child(self.render_browser(cx)),
                    )
                    .children(self.render_preview(cx)),
            )
            .children(self.notice.clone().map(|(is_error, message)| {
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .bg(if is_error {
                        theme::danger()
                    } else {
                        theme::raised()
                    })
                    .child(
                        if is_error {
                            Icon::CircleAlert
                        } else {
                            Icon::Info
                        }
                        .small(theme::text()),
                    )
                    .child(div().flex_1().min_w_0().child(message))
                    .child(icon_button(
                        "notice-close",
                        Icon::X,
                        "Dismiss",
                        true,
                        cx.listener(|this, _, _, cx| {
                            this.notice = None;
                            cx.notify();
                        }),
                    ))
            }))
            .children(self.render_transfers(cx))
            .children(self.render_menu(cx))
            .children(self.render_dialog(window, cx))
    }
}
