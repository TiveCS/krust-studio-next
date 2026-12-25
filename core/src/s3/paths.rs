//! Object keys as folders and as local file paths.

use std::path::{Path, PathBuf};

/// The last part of a key or prefix: `a/b/c.txt` is `c.txt`, and `a/b/` is
/// `b/`.
pub fn name(key: &str) -> &str {
    let end = key.strip_suffix('/').unwrap_or(key).len();
    match key[..end].rfind('/') {
        Some(slash) => &key[slash + 1..],
        None => key,
    }
}

/// The folder that holds a key or prefix; `""` at the top of the bucket.
pub fn parent(key: &str) -> &str {
    &key[..key.len() - name(key).len()]
}

/// `prefix` and every folder above it, outermost first: `a/b/` gives `a/`
/// and `a/b/`.
pub fn ancestors(prefix: &str) -> impl Iterator<Item = &str> {
    prefix
        .match_indices('/')
        .map(|(slash, _)| &prefix[..slash + 1])
}

/// Where a key below `prefix` goes under a local folder.
///
/// A key is any text, so a hostile one could name a path outside the folder
/// (`../../.bashrc`, `C:\x`) or a name Windows refuses. Each part becomes a
/// plain file name; `None` when nothing is left.
pub fn local_path(prefix: &str, key: &str) -> Option<PathBuf> {
    let below = key.strip_prefix(prefix)?;
    let path: PathBuf = below
        .split('/')
        .filter(|part| !part.is_empty())
        .map(file_name)
        .collect();
    (!path.as_os_str().is_empty()).then_some(path)
}

/// `part` as a file name that every OS takes.
pub fn file_name(part: &str) -> String {
    let mut name: String = part
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            ch if ch.is_control() => '_',
            ch => ch,
        })
        .collect();
    // Windows drops a dot or space at the end; `.` and `..` name folders.
    while name.ends_with(['.', ' ']) {
        name.pop();
        name.push('_');
    }
    let stem = name.split('.').next().unwrap_or_default();
    let reserved = ["CON", "PRN", "AUX", "NUL"]
        .iter()
        .any(|word| stem.eq_ignore_ascii_case(word))
        || (stem.len() == 4
            && stem.is_ascii()
            && ["COM", "LPT"]
                .iter()
                .any(|word| stem[..3].eq_ignore_ascii_case(word))
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        name.insert(0, '_');
    }
    name
}

/// `photo.png` as its `n`th copy: `photo (1).png`.
pub fn numbered(key: &str, n: u32) -> String {
    let folder = parent(key);
    let name = name(key);
    match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{folder}{} ({n}){}", &name[..dot], &name[dot..]),
        _ => format!("{folder}{name} ({n})"),
    }
}

/// The files under `path`, each with the key it gets below `prefix`: a file
/// keeps its name, and a folder keeps its name and the paths inside it.
/// Symbolic links are skipped, so a loop cannot run forever.
pub fn files_under(path: &Path, prefix: &str) -> std::io::Result<Vec<(PathBuf, String)>> {
    let Some(name) = path.file_name() else {
        return Ok(Vec::new());
    };
    let key = format!("{prefix}{}", name.to_string_lossy());
    if std::fs::metadata(path)?.is_file() {
        return Ok(vec![(path.to_owned(), key)]);
    }
    let mut files = Vec::new();
    let mut folders = vec![(path.to_owned(), format!("{key}/"))];
    while let Some((folder, prefix)) = folders.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let key = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if kind.is_dir() {
                folders.push((entry.path(), format!("{key}/")));
            } else if kind.is_file() {
                files.push((entry.path(), key));
            }
        }
    }
    files.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_split_into_folder_and_name() {
        assert_eq!((parent("a/b/c.txt"), name("a/b/c.txt")), ("a/b/", "c.txt"));
        assert_eq!((parent("a/b/"), name("a/b/")), ("a/", "b/"));
        assert_eq!((parent("top"), name("top")), ("", "top"));
        assert_eq!((parent("top/"), name("top/")), ("", "top/"));
        assert_eq!(ancestors("a/b/").collect::<Vec<_>>(), ["a/", "a/b/"]);
        assert_eq!(ancestors("").count(), 0);
    }

    #[test]
    fn a_hostile_key_stays_inside_the_download_folder() {
        let at = |key: &str| {
            local_path("in/", key).map(|path| path.to_str().unwrap().replace('\\', "/"))
        };
        assert_eq!(at("in/a/b.txt").as_deref(), Some("a/b.txt"));
        assert_eq!(at("in/../../.bashrc").as_deref(), Some("._/._/.bashrc"));
        assert_eq!(at("in//etc/passwd").as_deref(), Some("etc/passwd"));
        assert_eq!(at("in/C:\\x").as_deref(), Some("C__x"));
        assert_eq!(at("in/NUL.txt").as_deref(), Some("_NUL.txt"));
        assert_eq!(at("in/com1").as_deref(), Some("_com1"));
        assert_eq!(at("in/"), None);
        assert_eq!(at("other/x"), None);
        for key in ["in/..", "in/../x", "in/. .", "in/..."] {
            let path = local_path("in/", key).unwrap();
            assert!(
                path.components()
                    .all(|part| matches!(part, std::path::Component::Normal(_))),
                "{key} gave {path:?}"
            );
        }
    }

    #[test]
    fn copies_are_numbered_before_the_extension() {
        assert_eq!(numbered("a/photo.png", 1), "a/photo (1).png");
        assert_eq!(numbered("a.b/README", 2), "a.b/README (2)");
        assert_eq!(numbered(".env", 1), ".env (1)");
    }

    #[test]
    fn a_folder_uploads_with_its_name_and_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("site");
        std::fs::create_dir_all(root.join("img")).unwrap();
        std::fs::write(root.join("index.html"), "x").unwrap();
        std::fs::write(root.join("img/a.png"), "x").unwrap();
        let keys: Vec<_> = files_under(&root, "www/")
            .unwrap()
            .into_iter()
            .map(|(_, key)| key)
            .collect();
        assert_eq!(keys, ["www/site/img/a.png", "www/site/index.html"]);
        assert_eq!(
            files_under(&root.join("index.html"), "").unwrap()[0].1,
            "index.html"
        );
    }
}
