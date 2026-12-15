//! "Keep running in the background" (#19), on by default: closing the window leaves brumm in
//! the tray, receiving and notifying. Off: the daemon quits when the window goes. Kept as a
//! tiny file in the profile dir (`background`, holding `off`), written only by the daemon.

use std::{fs, io, path::Path};

const FILE: &str = "background";
const OFF: &str = "off";
const ON: &str = "on";

pub fn load(data_dir: &Path) -> bool {
    fs::read_to_string(data_dir.join(FILE)).map_or(true, |text| parse(&text))
}

pub fn save(data_dir: &Path, enabled: bool) -> io::Result<()> {
    fs::write(data_dir.join(FILE), if enabled { ON } else { OFF })
}

fn parse(text: &str) -> bool {
    text.trim() != OFF
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_off_disables() {
        assert!(parse(""));
        assert!(parse("on\n"));
        assert!(parse("garbage"));
        assert!(!parse("off\n"));
    }

    #[test]
    fn saved_value_loads_back() {
        let dir = std::env::temp_dir().join(format!("brumm-background-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(load(&dir));
        save(&dir, false).unwrap();
        assert!(!load(&dir));
        save(&dir, true).unwrap();
        assert!(load(&dir));
        fs::remove_dir_all(&dir).unwrap();
    }
}
