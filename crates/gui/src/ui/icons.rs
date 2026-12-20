//! Icons built into the program. They come from Lucide (ISC license, see
//! `assets/icons/LICENSE`) and take the color of the text around them.

use std::borrow::Cow;

use gpui::{AssetSource, Hsla, Pixels, SharedString, Svg, prelude::*, px, svg};

use super::theme;
use quioa_core::format::{FileType, file_type};

pub struct Assets;

macro_rules! icons {
    ($($name:ident $file:literal)*) => {
        #[derive(Clone, Copy, PartialEq)]
        pub enum Icon {
            $($name),*
        }

        impl Icon {
            fn path(self) -> &'static str {
                match self {
                    $(Self::$name => $file),*
                }
            }
        }

        impl AssetSource for Assets {
            fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
                Ok(match path {
                    $($file => Some(Cow::Borrowed(
                        include_bytes!(concat!("../../assets/icons/", $file, ".svg")).as_slice(),
                    )),)*
                    _ => None,
                })
            }

            fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
                Ok(Vec::new())
            }
        }
    };
}

icons! {
    ArrowUp "arrow-up"
    Ban "ban"
    Check "check"
    ChevronDown "chevron-down"
    ChevronRight "chevron-right"
    ChevronUp "chevron-up"
    CircleAlert "circle-alert"
    CircleCheck "circle-check"
    CircleQuestionMark "circle-question-mark"
    Clock "clock"
    Cloud "cloud"
    CloudUpload "cloud-upload"
    Code "code"
    Copy "copy"
    Database "database"
    Download "download"
    EllipsisVertical "ellipsis-vertical"
    Eye "eye"
    File "file"
    FileArchive "file-archive"
    FileCode "file-code"
    FileImage "file-image"
    FileMusic "file-music"
    FileSpreadsheet "file-spreadsheet"
    FileText "file-text"
    FileVideo "file-video"
    Folder "folder"
    FolderInput "folder-input"
    FolderOpen "folder-open"
    FolderPlus "folder-plus"
    FolderUp "folder-up"
    Globe "globe"
    House "house"
    Info "info"
    KeyRound "key-round"
    Lock "lock"
    Pencil "pencil"
    Plus "plus"
    RefreshCw "refresh-cw"
    Search "search"
    SearchX "search-x"
    Server "server"
    Square "square"
    SquareCheck "square-check"
    Trash2 "trash-2"
    TriangleAlert "triangle-alert"
    Upload "upload"
    X "x"
}

impl Icon {
    /// SVGs don't inherit the text color, so it is always given.
    pub fn draw(self, size: Pixels, color: Hsla) -> Svg {
        svg()
            .path(self.path())
            .size(size)
            .flex_none()
            .text_color(color)
    }

    pub fn small(self, color: Hsla) -> Svg {
        self.draw(px(16.), color)
    }
}

/// The icon for a file or folder, with a color per type.
pub fn entry_icon(name: &str, is_dir: bool) -> Svg {
    let (icon, color) = if is_dir {
        (Icon::Folder, theme::yellow())
    } else {
        match file_type(name) {
            FileType::Text => (Icon::FileText, theme::link()),
            FileType::Code => (Icon::FileCode, theme::teal()),
            FileType::Table => (Icon::FileSpreadsheet, theme::green()),
            FileType::Image => (Icon::FileImage, theme::purple()),
            FileType::Audio => (Icon::FileMusic, theme::pink()),
            FileType::Video => (Icon::FileVideo, theme::pink()),
            FileType::Archive => (Icon::FileArchive, theme::yellow()),
            FileType::Other => (Icon::File, theme::muted()),
        }
    };
    icon.draw(px(18.), color)
}
