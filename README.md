# quioa

> Don't call me out pls, I couldn't think of any good name. 

A lightweight desktop file browser for S3 buckets, built with [GPUI](https://gpui.rs). Works with AWS and S3-compatible servers, with access keys or anonymously for public buckets.

- Browse, sort and filter; pages load as you scroll
- Preview text, Markdown, reStructuredText and images (PNG, JPEG, GIF, WebP, BMP, SVG) without saving them
- Switch Markdown, reStructuredText and SVG files between rendered and code
- Upload and download files and folders, with progress and cancel; drag and drop to upload
- New folder, rename, move, delete
- Icons per file type, a tooltip on every icon button, and tips under **?**

## Install

Each release has these files:

| System | File |
|---|---|
| Debian 12+, Ubuntu 22.04+ | `.deb` |
| Fedora, openSUSE | `.rpm` |
| Arch Linux | `.pkg.tar.zst` |
| Other Linux with glibc 2.35+ | `.tar.gz` |
| Alpine 3.22+ | `.apk` |
| Other Linux with musl | `linux-musl` `.tar.gz` |
| macOS 11+, Intel and Apple silicon | `macos-universal.zip` |
| Windows | `.zip` |

Linux and Windows files come for `x86_64` (Intel and AMD) and `arm64`. On Linux,
a Vulkan driver is needed. The `.tar.gz` also needs a common font such as DejaVu
Sans or Noto Sans, or the app stops at startup; the packages install one.
Install the `.apk` with `apk add --allow-untrusted`, as it is not signed.

The macOS and Windows builds are not signed by a known developer, so the system
warns the first time. On macOS, allow the app under **System Settings > Privacy
& Security**. On Windows, choose **More info**, then **Run anyway**.

## Build

    cargo run --release

Linux needs a Vulkan driver, plus the development files for `wayland`, `xcb`,
`xkbcommon` and `fontconfig`. File dialogs use `xdg-desktop-portal`.

## Connecting

Choose **Add a bucket**, pick where the bucket is and enter its name and keys.

Less common settings (display name, session token, path-style URLs) are under **More options**. Most non-AWS servers need path-style URLs, so the Excloud and **Other server** choices turn them on.

> A public Excloud bucket can't be listed without keys. To open its files by name, choose **Other server** and use the first part of its public URL as the address (`https://<org id>.objects.excloud.dev/public`), tick **Public bucket**, then choose **Open by key**.

Connections are saved in `~/.config/quioa/connections.toml`. **Keys in that file are not encrypted.** It is created with mode 0600, so only your user can read it.

On macOS the folder is `~/Library/Application Support/quioa`, and on Windows `%APPDATA%\quioa`. Windows has no file modes: the file gets the permissions of that folder.

## Keys

| Key | Action |
|---|---|
| Enter / double-click | Open folder or preview file |
| Backspace, Alt+Up | Parent folder |
| F2 / Delete / F5 | Rename / delete / refresh |
| Ctrl+A, Shift+↑↓ | Select |
| Ctrl+S / Ctrl+U | Download / upload |
| Ctrl+Shift+N | New folder |
| F1 | Tips and shortcuts |
| Escape | Close dialog or preview, then clear the selection |

## Limits

- S3 has no rename: objects are copied, checked, then the originals deleted. Objects over 5 GiB can't be renamed.
- Text previews stop at 2 MB; images over 25 MB are not previewed; GIFs show their first frame.
- SVGs are drawn on white. Those over 2 MB, or nested very deeply, are only shown as code. Files and web addresses they refer to are not loaded.
- reStructuredText covers the common markup. The rest, such as Sphinx `toctree` or tables with merged cells, is shown as written.
- Keys containing a `.` or `..` path segment are listed but can't be opened or changed, because URLs can't address them safely.
- Cancelled or interrupted transfers start over.

## Layout

- `crates/core` (`quioa-core`): connections, S3, transfers, previews and
  the state of the file list. No user interface.
- `crates/gui` (`quioa`): the GPUI app.

Another front end, such as a terminal one, would be a new crate that depends on
`quioa-core`:

1. Load a connection with `Config::load` and open it with `Client::new`.
2. Keep a `Browser`. Call `begin_page`, run the request on a worker thread, and
   pass the reply to `finish_page`. Draw `entry(row)` for each visible row.
3. Use `preview::load` for previews, and `plan_upload` or `plan_download` with
   `Manager::add` for transfers. `Manager::new` also returns a channel that
   signals when to redraw.

Show names with `format::printable`: they can contain terminal escape codes.

## Tests

`cargo test` runs the unit tests. The integration tests also need a server:

    podman run --rm -p 127.0.0.1:9000:7070 versity/versitygw:v1.9.0 \
      --access testadmin --secret testsecret --region us-east-1 --port :7070 posix /tmp/vgw

    QUIOA_TEST_ENDPOINT=http://127.0.0.1:9000 QUIOA_TEST_BUCKET=test \
    QUIOA_TEST_KEY=testadmin QUIOA_TEST_SECRET=testsecret cargo test

Create the bucket first. Tests only touch `quioa-test/` in it.
`QUIOA_TEST_MANY=1` adds a paging test that writes 1,005 objects, and
`QUIOA_TEST_PUBLIC_BUCKET` names a public bucket for the anonymous test.

## Releases

Raise `version` in `Cargo.toml`, push, then run the **Release** workflow under
**Actions** on GitHub. It tests, builds for every system above and leaves a
draft release to check and publish. The packages are described in `packaging`.

## License

[Apache-2.0](LICENSE). `crates/gui/src/ui/text_input.rs` is adapted from a GPUI
example, Copyright Zed Industries, under the same license. The icons come from
[Lucide](https://lucide.dev), under the [ISC license](crates/gui/assets/icons/LICENSE).
