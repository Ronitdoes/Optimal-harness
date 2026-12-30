use std::collections::BTreeSet;
use url::Url;

#[derive(Clone, Debug, Default)]
pub struct OriginPolicy {
    pub automatic: bool,
    pub allowed_origins: BTreeSet<String>,
}

impl OriginPolicy {
    pub fn set(&mut self, automatic: bool, origins: Vec<String>) {
        self.automatic = automatic;
        self.allowed_origins = origins
            .into_iter()
            .filter_map(|origin| http_origin(&origin))
            .collect();
    }

    pub fn permits_top_level(&self, url: &str, manual: bool) -> bool {
        if is_about_blank(url) {
            return true;
        }
        let Some(origin) = http_origin(url) else {
            return false;
        };
        manual || self.automatic || self.allowed_origins.contains(&origin)
    }

    pub fn permits_subframe(&self, url: &str) -> bool {
        if is_about_blank(url) {
            return true;
        }
        http_origin(url).is_some()
    }

    pub fn permits_subresource(&self, url: &str) -> bool {
        let Ok(parsed) = Url::parse(url) else {
            return false;
        };
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return false;
        }
        matches!(
            parsed.scheme(),
            "http" | "https" | "data" | "blob" | "about" | "wss" | "ws"
        )
    }
}

pub fn is_about_blank(url: &str) -> bool {
    url.trim().eq_ignore_ascii_case("about:blank")
}

pub fn http_origin(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    parsed.host_str()?;
    Some(parsed.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_http_only_and_origin_policy() {
        let mut policy = OriginPolicy::default();
        policy.set(false, vec!["https://example.com/path".into()]);

        assert!(policy.permits_top_level("https://example.com/page", false));
        assert!(!policy.permits_top_level("https://other.example/page", false));
        assert!(policy.permits_top_level("https://other.example/page", true));

        assert!(policy.permits_subframe("https://challenges.cloudflare.com/"));
        assert!(!policy.permits_subframe("file:///etc/passwd"));
        assert!(!policy.permits_subframe("javascript:alert(1)"));

        assert!(!policy.permits_top_level("file:///etc/passwd", true));
        assert!(!policy.permits_top_level("javascript:alert(1)", true));
        assert!(!policy.permits_top_level("https://user:pass@example.com/", true));
        assert!(!policy.permits_subresource("file:///etc/passwd"));
        assert!(policy.permits_subresource("https://cdn.example.com/app.js"));
        assert!(policy.permits_subresource("data:image/png;base64,AAAA"));
    }

    #[test]
    fn full_control_allows_http_origins_while_blocking_non_http() {
        let mut policy = OriginPolicy::default();
        policy.set(true, Vec::new());

        assert!(policy.permits_top_level("https://anywhere.example/", false));
        assert!(policy.permits_subframe("https://verify.example/"));
        assert!(!policy.permits_top_level("chrome://settings", false));
        assert!(!policy.permits_top_level("file:///C:/secret.env", false));
    }
}
