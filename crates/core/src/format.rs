//! Values as short text, the same in every front end.

/// Object names may hold line breaks, which a single line can't show, or escape
/// codes, which a terminal would obey.
pub fn printable(name: &str) -> String {
    if name.is_empty() {
        "(empty name)".into()
    } else if name.contains(char::is_control) {
        name.replace(char::is_control, "\u{fffd}")
    } else {
        name.to_owned()
    }
}

/// Formats [`Entry::modified`](crate::s3::Entry::modified).
pub fn time(t: u64) -> String {
    if t == 0 {
        return String::new();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        t / 100_000_000,
        t / 1_000_000 % 100,
        t / 10_000 % 100,
        t / 100 % 100,
        t % 100
    )
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024. && unit + 1 < UNITS.len() {
        value /= 1024.;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// What a file seems to be, for picking an icon. A guess from its name only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FileType {
    Text,
    Code,
    Table,
    Image,
    Audio,
    Video,
    Archive,
    Other,
}

pub fn file_type(name: &str) -> FileType {
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    match ext.to_ascii_lowercase().as_str() {
        "txt" | "text" | "md" | "markdown" | "log" | "rst" | "tex" | "pdf" | "doc" | "docx"
        | "odt" | "rtf" | "epub" | "srt" | "vtt" => FileType::Text,
        "json" | "jsonl" | "ndjson" | "xml" | "yaml" | "yml" | "toml" | "ini" | "cfg" | "conf"
        | "env" | "html" | "htm" | "css" | "scss" | "js" | "mjs" | "jsx" | "ts" | "tsx" | "rs"
        | "py" | "go" | "c" | "h" | "cpp" | "hpp" | "java" | "kt" | "rb" | "php" | "sh"
        | "bash" | "fish" | "zsh" | "sql" | "lua" | "swift" | "diff" | "patch" | "lock" => {
            FileType::Code
        }
        "csv" | "tsv" | "xls" | "xlsx" | "ods" | "parquet" => FileType::Table,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "tif" | "tiff"
        | "avif" | "heic" => FileType::Image,
        "mp3" | "wav" | "flac" | "ogg" | "opus" | "m4a" | "aac" => FileType::Audio,
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" => FileType::Video,
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "7z" | "rar" => FileType::Archive,
        _ => FileType::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_types_come_from_the_extension() {
        assert_eq!(file_type("a.tar.GZ"), FileType::Archive);
        assert_eq!(file_type("Photo.JPG"), FileType::Image);
        assert_eq!(file_type("png"), FileType::Other);
        assert_eq!(file_type("odd."), FileType::Other);
    }

    #[test]
    fn values_as_text() {
        assert_eq!(printable("a\n\u{1b}[2Jb"), "a\u{fffd}\u{fffd}[2Jb");
        assert_eq!(printable(""), "(empty name)");
        assert_eq!(time(202612200304), "2026-12-20 03:04");
        assert_eq!(time(0), "");
        assert_eq!((size(1023), size(1536)), ("1023 B".into(), "1.5 KB".into()));
        assert_eq!(
            (plural(1, "file"), plural(0, "file")),
            ("1 file".into(), "0 files".into())
        );
    }
}
