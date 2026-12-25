//! S3 in the app: the sidebar's bucket tree and the folder tab. See "P9: S3
//! browser" in `docs/plan.md`.

mod browser;
mod dialogs;
mod preview;
mod tree;

use gpui_kit::{App, KeyBinding};

pub use self::{
    browser::{S3Browser, S3BrowserEvent},
    tree::{Place, S3Tree, S3TreeEvent},
};

pub fn init(cx: &mut App) {
    use browser::{
        CONTEXT, CopyUri, DeletePicked, OpenParent, OpenPicked, PickAll, PickDown, PickFirst,
        PickLast, PickUp, StretchDown, StretchUp,
    };
    cx.bind_keys([
        KeyBinding::new("up", PickUp, Some(CONTEXT)),
        KeyBinding::new("down", PickDown, Some(CONTEXT)),
        KeyBinding::new("shift-up", StretchUp, Some(CONTEXT)),
        KeyBinding::new("shift-down", StretchDown, Some(CONTEXT)),
        KeyBinding::new("home", PickFirst, Some(CONTEXT)),
        KeyBinding::new("end", PickLast, Some(CONTEXT)),
        KeyBinding::new("enter", OpenPicked, Some(CONTEXT)),
        KeyBinding::new("backspace", OpenParent, Some(CONTEXT)),
        KeyBinding::new("delete", DeletePicked, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-a", PickAll, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-a", PickAll, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", CopyUri, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-c", CopyUri, Some(CONTEXT)),
    ]);
}

/// `2.4 MB`. Sizes count in 1024s, as S3 consoles do.
pub(crate) fn byte_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64 / 1024.;
    let mut unit = 0;
    // 1023.95 would print as `1024.0`.
    while size >= 1023.95 && unit + 1 < UNITS.len() {
        size /= 1024.;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

/// `1,234,567`.
pub(crate) fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `1 object`, `1,284 objects`.
pub(crate) fn objects(n: usize) -> String {
    format!(
        "{} {}",
        grouped(n as u64),
        if n == 1 { "object" } else { "objects" }
    )
}

/// `s3://bucket/key`.
pub(crate) fn uri(bucket: &str, key: &str) -> String {
    format!("s3://{bucket}/{key}")
}

/// A lucide icon name for an object, by its extension.
pub(crate) fn icon(key: &str) -> &'static str {
    let extension = key
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "tif" | "tiff"
        | "avif" | "heic" => "file-image",
        "mp4" | "mov" | "webm" | "mkv" | "avi" | "mp3" | "wav" | "flac" | "ogg" => "file-play",
        "zip" | "gz" | "tgz" | "tar" | "bz2" | "xz" | "zst" | "7z" | "rar" => "file-archive",
        "json" | "ndjson" | "jsonl" => "braces",
        "js" | "ts" | "rs" | "py" | "go" | "java" | "css" | "html" | "sql" | "sh" | "xml"
        | "yaml" | "yml" | "toml" => "file-code",
        "txt" | "md" | "log" | "csv" | "tsv" | "pdf" | "doc" | "docx" | "xls" | "xlsx" => {
            "file-text"
        }
        _ => "file",
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AssetSource as _, assets::AllAssets};

    use super::{byte_size, grouped, icon, objects};

    #[test]
    fn sizes_and_counts_read_short() {
        assert_eq!(byte_size(0), "0 B");
        assert_eq!(byte_size(1023), "1023 B");
        assert_eq!(byte_size(1024), "1.0 KB");
        assert_eq!(byte_size(1024 * 1024 - 1), "1.0 MB");
        assert_eq!(byte_size(2_481_904), "2.4 MB");
        assert_eq!(byte_size(5 * 1024 * 1024 * 1024), "5.0 GB");
        assert_eq!(grouped(2_481_904), "2,481,904");
        assert_eq!(objects(1), "1 object");
        assert_eq!(objects(1284), "1,284 objects");
    }

    #[test]
    fn bundled_icons_used_by_s3_and_activity_exist() {
        let by_name = [
            "a.PNG", "a.mp4", "a.tar.gz", "a.json", "a.sql", "a.log", "a",
        ]
        .map(icon);
        assert_eq!(by_name[0], "file-image");
        for name in by_name.into_iter().chain([
            "cloud",
            "package",
            "copy",
            "folder-plus",
            "upload",
            "download",
            "link",
            "expand",
            "loader",
            "arrow-up",
            "arrow-down",
        ]) {
            let path = format!("icons/{name}.svg");
            assert!(
                AllAssets.load(&path).unwrap().is_some(),
                "missing bundled icon {path}"
            );
        }
    }
}
