//! Conversion between `file:` URIs and paths.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// The workspace folder as the client wrote it, and its real path. The
/// workspace root of Cargo can have links resolved, and the client only knows
/// the paths that it opened.
#[derive(Debug, Clone, Default)]
pub struct Folder {
    client: PathBuf,
    real: PathBuf,
}

impl Folder {
    pub fn new(client: PathBuf) -> Self {
        let real = crate::fsio::canonical(&client).unwrap_or_else(|_| client.clone());
        Self { client, real }
    }

    /// The folder as the client wrote it. It is empty before `initialize`, and
    /// for a client without a folder.
    pub fn path(&self) -> &Path {
        &self.client
    }

    /// The path in the form of the client.
    pub fn client_path(&self, path: &Path) -> PathBuf {
        path.strip_prefix(&self.real)
            .map_or_else(|_| path.to_path_buf(), |rest| self.client.join(rest))
    }
}

/// The path of a `file:` URI. Another scheme, such as `untitled:`, has none.
pub fn to_path(uri: &str) -> Option<PathBuf> {
    decode(uri, cfg!(windows)).map(PathBuf::from)
}

/// The `file:` URI of an absolute path.
pub fn from_path(path: &Path) -> String {
    encode(&path.to_string_lossy(), cfg!(windows))
}

fn decode(uri: &str, windows: bool) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let (host, path) = rest.split_at(rest.find('/')?);
    let path = percent_decode(path)?;
    if !windows {
        return Some(path);
    }
    let path = path.replace('/', "\\");
    if !host.is_empty() && host != "localhost" {
        return Some(format!("\\\\{host}{path}"));
    }
    // `/c:/a` and `/C:/a` are the same file.
    let path = path.strip_prefix('\\').unwrap_or(&path);
    let mut chars = path.chars();
    let drive = chars.next()?.to_ascii_uppercase();
    Some(format!("{drive}{}", chars.as_str()))
}

fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        if *first == b'%' {
            let digits = std::str::from_utf8(tail.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(digits, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(*first);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}

fn encode(path: &str, windows: bool) -> String {
    let path = if windows {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    };
    let mut uri = String::from(match path.as_bytes() {
        [b'/', b'/', ..] if windows => "file:",
        [b'/', ..] => "file://",
        _ => "file:///",
    });
    for byte in path.bytes() {
        let plain = byte.is_ascii_alphanumeric()
            || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~')
            || (windows && byte == b':');
        if plain {
            uri.push(char::from(byte));
        } else {
            // A write to a `String` has no error.
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_survive_the_way_through_a_uri() {
        for (windows, path, uri) in [
            (false, "/a b/c#é.rs", "file:///a%20b/c%23%C3%A9.rs"),
            (true, "C:\\a b\\c.rs", "file:///C:/a%20b/c.rs"),
            (true, "\\\\server\\share\\c.rs", "file://server/share/c.rs"),
        ] {
            assert_eq!(encode(path, windows), uri);
            assert_eq!(decode(uri, windows).as_deref(), Some(path));
        }
        assert_eq!(
            decode("file:///c%3A/a.rs", true).as_deref(),
            Some("C:\\a.rs")
        );
        for uri in ["untitled:Untitled-1", "file:///a%2", "file:///a%FF"] {
            assert_eq!(decode(uri, false), None, "{uri}");
        }
    }
}
