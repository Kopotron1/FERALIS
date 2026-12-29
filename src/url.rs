//! Pure address-bar parsing. No Win32/WebView2 dependencies, so this is unit-testable.

/// Turn whatever the user typed into a URL that can be passed to WebView2.
///
/// * `https://example.com` / `file:///...` / `about:blank` are kept as-is.
/// * `example.com`, `www.example.com/path` get `https://`.
/// * `localhost:3000` and loopback IPs get `http://`.
/// * everything else becomes a DuckDuckGo search.
pub fn normalize_address(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    let has_whitespace = trimmed.chars().any(char::is_whitespace);

    if !has_whitespace && is_loopback_host(&lower) {
        return Some(format!("http://{trimmed}"));
    }

    if has_scheme(trimmed) {
        return Some(trimmed.to_string());
    }

    let looks_like_host = !has_whitespace && (trimmed.contains('.') || lower.starts_with("www."));

    if looks_like_host {
        Some(format!("https://{trimmed}"))
    } else {
        Some(search_url(trimmed))
    }
}

fn has_scheme(value: &str) -> bool {
    let Some((scheme, _)) = value.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn is_loopback_host(lower: &str) -> bool {
    let host_port = lower.split('/').next().unwrap_or(lower);
    let host = if host_port.starts_with('[') {
        host_port
            .split(']')
            .next()
            .map(|h| format!("{h}]"))
            .unwrap_or_default()
    } else {
        host_port.split(':').next().unwrap_or(host_port).to_string()
    };

    host == "localhost" || host == "127.0.0.1" || host == "[::1]"
}

fn search_url(query: &str) -> String {
    format!("https://duckduckgo.com/?q={}", percent_encode(query))
}

fn percent_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_is_ignored() {
        assert_eq!(normalize_address("   "), None);
        assert_eq!(normalize_address(""), None);
    }

    #[test]
    fn keeps_explicit_urls() {
        assert_eq!(
            normalize_address("https://example.com/a?b=1#c").as_deref(),
            Some("https://example.com/a?b=1#c")
        );
        assert_eq!(
            normalize_address("about:blank").as_deref(),
            Some("about:blank")
        );
        assert_eq!(
            normalize_address("file:///C:/temp/index.html").as_deref(),
            Some("file:///C:/temp/index.html")
        );
    }

    #[test]
    fn adds_https_to_bare_hosts() {
        assert_eq!(
            normalize_address("example.com").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            normalize_address("  www.example.com/hello  ").as_deref(),
            Some("https://www.example.com/hello")
        );
    }

    #[test]
    fn loopback_uses_http() {
        assert_eq!(
            normalize_address("localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(
            normalize_address("127.0.0.1:8080/test").as_deref(),
            Some("http://127.0.0.1:8080/test")
        );
        assert_eq!(
            normalize_address("[::1]:5173").as_deref(),
            Some("http://[::1]:5173")
        );
    }

    #[test]
    fn plain_words_become_search() {
        assert_eq!(
            normalize_address("rust webview2").as_deref(),
            Some("https://duckduckgo.com/?q=rust%20webview2")
        );
    }

    #[test]
    fn search_encodes_unicode() {
        let url = normalize_address("привет мир").unwrap();
        assert_eq!(
            url,
            "https://duckduckgo.com/?q=%D0%BF%D1%80%D0%B8%D0%B2%D0%B5%D1%82%20%D0%BC%D0%B8%D1%80"
        );
    }
}
