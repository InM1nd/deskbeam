//! `SHA256SUMS.txt` (`<hex>  <file>` or `<hex> *<file>`, LF or CRLF) parsing and hashing.

use sha2::{Digest, Sha256};

/// `(file name, lowercase hash)` pairs; directories are stripped from file names.
pub fn parse(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw in text.split('\n') {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(space) = line.find([' ', '\t']) else { continue };
        if space != 64 {
            continue;
        }
        let hash = line[..64].to_ascii_lowercase();
        if !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let mut file = line[space..].trim();
        file = file.strip_prefix('*').unwrap_or(file);
        let file = file.replace('\\', "/");
        let name = file.rsplit('/').next().unwrap_or("");
        if !name.is_empty() {
            out.push((name.to_string(), hash));
        }
    }
    out
}

/// Expected hash of `file_name` (case-insensitive), last entry wins.
pub fn find(text: &str, file_name: &str) -> Option<String> {
    parse(text).into_iter().rev().find(|(f, _)| f.eq_ignore_ascii_case(file_name)).map(|(_, h)| h)
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn parses_gnu_and_binary_formats() {
        let text = format!("\u{feff}{H}  DeskBeam-win-x64.exe\r\n# comment\n{}  *dist/other.txt\nbad line\n", H.to_uppercase());
        let p = parse(&text);
        assert_eq!(p.len(), 2);
        assert_eq!(find(&text, "deskbeam-WIN-x64.exe").as_deref(), Some(H));
        assert_eq!(find(&text, "other.txt").as_deref(), Some(H));
        assert_eq!(find(&text, "missing.exe"), None);
    }

    #[test]
    fn hashes() {
        assert_eq!(sha256_hex(b""), H);
    }
}
