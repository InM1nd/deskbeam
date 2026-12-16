//! Shared clipboard (Protocol §2.8): line-ending conversion, size limit and echo suppression.
//! The wire always carries LF text; the Windows clipboard holds CRLF text.

/// Largest clipboard text sent or accepted, in UTF-8 bytes.
pub const MAX_BYTES: usize = 256 * 1024;

/// CRLF / lone CR → LF (Windows clipboard → wire).
pub fn to_wire(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// LF → CRLF (wire → Windows clipboard).
pub fn to_windows(text: &str) -> String {
    to_wire(text).replace('\n', "\r\n")
}

/// Remembers the last text that crossed the link in either direction, so writing the Mac's text to the
/// Windows clipboard (which fires WM_CLIPBOARDUPDATE) is never sent straight back, and vice versa.
#[derive(Debug, Default)]
pub struct ClipboardSync {
    last: Option<String>,
}

impl ClipboardSync {
    /// The Windows clipboard changed to `text`: the wire text to send, or None (empty, too large, or an echo).
    pub fn local_changed(&mut self, text: &str) -> Option<String> {
        let wire = to_wire(text);
        if wire.is_empty() || wire.len() > MAX_BYTES || self.last.as_deref() == Some(wire.as_str()) {
            return None;
        }
        self.last = Some(wire.clone());
        Some(wire)
    }

    /// The Mac sent `text`: the CRLF text to put on the Windows clipboard, or None (empty, too large, or unchanged).
    pub fn remote_received(&mut self, text: &str) -> Option<String> {
        let wire = to_wire(text);
        if wire.is_empty() || wire.len() > MAX_BYTES || self.last.as_deref() == Some(wire.as_str()) {
            return None;
        }
        let windows = to_windows(&wire);
        self.last = Some(wire);
        Some(windows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_endings() {
        assert_eq!(to_wire("a\r\nb\rc\nd"), "a\nb\nc\nd");
        assert_eq!(to_windows("a\nb\r\nc"), "a\r\nb\r\nc");
    }

    #[test]
    fn no_echo_loops() {
        let mut s = ClipboardSync::default();
        // Mac → Windows: we write CRLF text; the resulting WM_CLIPBOARDUPDATE must not bounce it back.
        assert_eq!(s.remote_received("one\ntwo").as_deref(), Some("one\r\ntwo"));
        assert_eq!(s.local_changed("one\r\ntwo"), None);
        // Windows → Mac: the Mac echoing it back must not rewrite the clipboard.
        assert_eq!(s.local_changed("copied\r\nhere").as_deref(), Some("copied\nhere"));
        assert_eq!(s.remote_received("copied\nhere"), None);
        // A real new copy of the same text later still syncs once something else came in between.
        assert!(s.remote_received("other").is_some());
        assert!(s.local_changed("copied\r\nhere").is_some());
    }

    #[test]
    fn limits() {
        let mut s = ClipboardSync::default();
        assert_eq!(s.local_changed(""), None);
        assert_eq!(s.remote_received(""), None);
        let big = "x".repeat(MAX_BYTES + 1);
        assert_eq!(s.local_changed(&big), None);
        assert_eq!(s.remote_received(&big), None);
        assert!(s.local_changed(&"y".repeat(MAX_BYTES)).is_some());
    }
}
