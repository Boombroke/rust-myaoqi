//! The movie can request a page. Only a click on that exact request may open it.
use std::sync::atomic::{AtomicU64, Ordering};

use aoqi_ui::ExternalPagePrompt;
use url::Url;

// Do not derive Debug. The query may contain a one-time token.
pub(super) struct ExternalPage {
    url: Url,
    origin: String,
    label: &'static str,
    id: u64,
}

impl ExternalPage {
    pub fn parse(raw: &str, kind: &str) -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let raw = raw.trim();
        if raw.len() > 8192 || raw.contains(['\\', '"']) || raw.chars().any(char::is_control) {
            return None;
        }
        let (scheme, rest) = raw.split_once("://")?;
        if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
            return None;
        }
        let authority = rest.split(['/', '?', '#']).next()?;
        if authority.is_empty() || authority.contains(['@', '%']) || !authority.is_ascii() {
            return None;
        }
        let url = Url::parse(raw).ok()?;
        let host = url.domain()?;
        if url.port().is_some() || !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        if host.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }) || !["100bt.com", "9aoqi.com", "a0bi.com", "pjx.com"]
            .iter()
            .any(|root| {
                host == *root
                    || host
                        .strip_suffix(root)
                        .is_some_and(|prefix| prefix.ends_with('.'))
            })
        {
            return None;
        }
        let label = match kind {
            "account_support" => "账号服务",
            "pay" => "充值页面",
            "vbox" => "游戏视频",
            "help" => "游戏帮助",
            "h5_battle" => "网页战斗",
            _ => "游戏网页",
        };
        Some(Self {
            origin: url.origin().ascii_serialization(),
            url,
            label,
            id: NEXT.fetch_add(1, Ordering::Relaxed),
        })
    }

    pub fn prompt(&self) -> ExternalPagePrompt<'_> {
        ExternalPagePrompt {
            origin: &self.origin,
            label: self.label,
            id: self.id,
        }
    }

    pub fn respond(
        pending: &mut Option<Self>,
        id: u64,
        accept: bool,
        open: impl FnOnce(&str) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let Some(page) = pending.as_ref().filter(|page| page.id == id) else {
            return Ok(());
        };
        if accept {
            open(page.url.as_str())?;
        }
        *pending = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_web_untrusted_or_ambiguous_destinations() {
        for url in [
            "file:///C:/foo",
            "javascript:alert(1)",
            "http://localhost/",
            "https://100bt.com.evil.org/",
            "https://not100bt.com/",
            "https://100bt.com@evil.org/",
            "https://evil.org@100bt.com/",
            "https://100bt.com:8080/",
            "https://aoqi..100bt.com/",
            "http:100bt.com",
            "https://100bt.com\\@evil.org/",
            "https://100bt.com/\nfoo",
            "https://%31%30%30bt.com/",
        ] {
            assert!(ExternalPage::parse(url, "help").is_none(), "{url}");
        }
        assert!(ExternalPage::parse("http://www.9aoqi.com/help/", "help").is_some());
    }

    #[test]
    fn opens_only_the_confirmed_request_and_never_exposes_tokens_to_prompt() {
        let raw = "https://pay.100bt.com/path?q=example#hash";
        let mut pending = ExternalPage::parse(raw, "pay");
        let prompt = pending.as_ref().unwrap().prompt();
        assert_eq!(
            (prompt.origin, prompt.label),
            ("https://pay.100bt.com", "充值页面")
        );
        let id = prompt.id;
        ExternalPage::respond(&mut pending, id, false, |_| panic!("cancelled")).unwrap();
        assert!(pending.is_none());
        pending = ExternalPage::parse(raw, "pay");
        ExternalPage::respond(&mut pending, id, true, |_| panic!("stale")).unwrap();
        let next = pending.as_ref().unwrap().id;
        assert!(ExternalPage::respond(&mut pending, next, true, |_| {
            Err(std::io::Error::other("no browser"))
        })
        .is_err());
        let mut opened = String::new();
        ExternalPage::respond(&mut pending, next, true, |url| {
            opened = url.to_owned();
            Ok(())
        })
        .unwrap();
        assert_eq!(opened, raw);
        assert!(pending.is_none());
    }
}
