//! Where a received file is saved when there is no save dialog (iOS). Its name comes from a
//! peer, so only the last path component is used and nothing existing is overwritten.

use std::path::{Path, PathBuf};

const FALLBACK_NAME: &str = "file";
/// The second file of a name is "name (2)".
const FIRST_COPY_NUMBER: u32 = 2;

pub fn export_path(dir: &Path, untrusted_name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let name = Path::new(untrusted_name)
        .file_name()
        .and_then(|name| name.to_str())
        // Hidden files would not show up in the Files app.
        .map(|name| name.trim_start_matches('.'))
        .filter(|name| !name.is_empty())
        .unwrap_or(FALLBACK_NAME);
    let plain = dir.join(name);
    if !taken(&plain) {
        return plain;
    }
    let name = Path::new(name);
    let stem = name.file_stem().unwrap_or_default().to_string_lossy();
    let extension = name
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    let mut number = FIRST_COPY_NUMBER;
    loop {
        let candidate = dir.join(format!("{stem} ({number}){extension}"));
        if !taken(&candidate) {
            return candidate;
        }
        number += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(name: &str, existing: &[&str]) -> PathBuf {
        export_path(Path::new("/docs"), name, |path| {
            existing.iter().any(|taken| path == Path::new(taken))
        })
    }

    #[test]
    fn a_peer_cannot_leave_the_folder() {
        for name in ["../../brumm.db", "/etc/brumm.db", "a/b/brumm.db"] {
            assert_eq!(saved(name, &[]), Path::new("/docs/brumm.db"), "{name}");
        }
        for name in ["", ".", "..", "/", "..."] {
            assert_eq!(saved(name, &[]), Path::new("/docs/file"), "{name:?}");
        }
        assert_eq!(saved(".hidden", &[]), Path::new("/docs/hidden"));
    }

    #[test]
    fn existing_files_are_kept() {
        let taken = ["/docs/a.txt", "/docs/a (2).txt", "/docs/b"];
        assert_eq!(saved("a.txt", &taken), Path::new("/docs/a (3).txt"));
        assert_eq!(saved("b", &taken), Path::new("/docs/b (2)"));
    }
}
