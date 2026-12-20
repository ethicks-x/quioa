# Guide for coding agents

quioa is a desktop file browser for S3 buckets, written in Rust with plain
GPUI. Low memory use and near-zero idle CPU are features: weigh every change
against them. `README.md` covers what the app does and its limits.

## Where things are

- `crates/core` (`quioa-core`): everything except the interface.
  - `s3.rs` client, `sign.rs` request signing, `transfer.rs` upload/download
    queue, `preview.rs` file previews, `rst.rs` reStructuredText parser,
    `browser.rs` state of the file list,
    `config.rs` saved connections, `format.rs` text formatting
- `crates/gui` (`quioa`): the GPUI app. `ui/app.rs` holds `AppView`, the
  root view and its operations; the other files in `ui/` draw the parts.

Core must never depend on GPUI or any other interface library. Logic that a
terminal front end would also need belongs in core, with a unit test.

## Commands

    cargo run                                     # debug build
    cargo test                                    # integration tests skip without a server
    cargo clippy --workspace --all-targets        # keep at zero warnings
    cargo fmt

Building GPUI takes a lot of memory. With under 8 GB of RAM, set
`CARGO_BUILD_JOBS=2`. Use release builds only to measure or ship: they take
minutes.

Run all of the above except `cargo run` before calling a change done. For
changes to `s3.rs`, `sign.rs` or `transfer.rs`, also run the integration tests
against the local server described in the README. Without `QUIOA_TEST_*` they
**pass without testing anything**, so say so if you couldn't run them.

## Rules that protect user data

- `config.rs` still names `rusty-buck`, the old name of the app, to move its
  settings folder. Don't rename that.
- Never run tests or experiments against a real bucket, or read
  `~/.config/quioa/connections.toml`, unless the user asks. Use the local
  server, and set `XDG_CONFIG_HOME` to a temporary folder when running the app.
- Never log, print or commit keys. `Connection`'s `Debug` output and config
  parse errors leave secrets out on purpose; keep it that way.
- The config file stays mode 0600 and is replaced atomically. If it can't be
  read, it must not be overwritten.
- Rename is copy, verify, then delete. Nothing is deleted until every copy has
  been checked.
- Pass keys through `check_key` before acting on them: URL parsing collapses
  `..`, so a request could hit a different object.
- Downloads go to a `.part` file first, and local paths come from `safe_path`,
  so a key can't escape the chosen folder.
- Ask before deleting or overwriting anything.

## S3 details that are easy to break

- Requests are signed in the `Authorization` header, not the URL. Excloud
  answers 501 to a presigned PUT, POST or DELETE. `rusty-s3` only builds URLs
  and parses replies; send everything through `Client::send` or `Client::call`.
- Uploads always set `Content-Length`. Many servers reject chunked bodies.
- Redirects stay off: a signature is valid for one host only.
- Copy and multipart-complete can report an error inside a 200 reply. Read such
  replies with `text()`, which checks for it.
- Excloud drops a trailing `/` from object names, so deleting the folder `a/`
  would delete the file `a`. `escape_last_slash` works around it.
- Servers differ. Test a compatibility fix on the local server too, and limit it
  to the affected host if it isn't standard S3 behaviour.

## Interface and performance

- All `Client`, `preview` and planning calls block. In the GUI, run them through
  `blocking()` or `AppView::run`, never on the main thread. There is no async
  runtime; don't add tokio.
- Replies can arrive late. `Browser::finish_page` drops those for an old
  listing; new background work needs a similar check.
- No polling and no animations. Redraw with `cx.notify()` when something
  changes, at most five times a second for progress.
- Keep limits on anything read into memory, and stream the rest.
- Previewed files are not trusted. An SVG must not read files, and must pass
  `check_svg` first: a tiny one can exhaust the stack and end the program.
- Free preview images with `cx.drop_image`, or their GPU memory leaks.
- Use `on_press` rather than `on_click` for controls, so that they don't take
  keyboard focus. Write Ctrl/Cmd shortcuts with the `secondary!` macro.
- Icons are SVGs in `crates/gui/assets/icons`, listed in `ui/icons.rs`. Use
  `icon_button` for buttons without a label: it requires a tooltip.
- Show object names with `format::printable`. They can hold control characters.

## Style

- Prefer the standard library and existing dependencies. Explain any new one,
  and turn off default features you don't need.
- Comments say why, not what. Match the plain, short wording of existing ones.
- Update `README.md` when behaviour, shortcuts or limits change.
- Keep the attribution at the top of `ui/text_input.rs`, which is adapted from
  GPUI (Apache-2.0), and the Lucide `LICENSE` next to the icons.
- Commit or push only when the user asks.
