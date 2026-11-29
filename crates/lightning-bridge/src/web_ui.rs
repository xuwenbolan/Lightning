//! The page a phone opens in its browser to reach this desktop over the LAN bridge.
//! Self-contained (no external assets) because the phone may have no internet access. Script
//! and stylesheet are separate files, not inline, so the page can be served under a
//! Content-Security-Policy that allows no inline code at all.

pub(crate) const PAGE_HTML: &str = include_str!("web/index.html");
pub(crate) const PAGE_CSS: &str = include_str!("web/app.css");
pub(crate) const PAGE_JS: &str = include_str!("web/app.js");
/// What "Add to Home screen" installs: the name, the colours and the owner's logo.
pub(crate) const MANIFEST: &str = include_str!("web/manifest.webmanifest");

// The app's own logo (apps/desktop/src-tauri/icons), at the sizes browsers ask for. The
// 180 px touch icon and the maskable one are drawn on the logo's own background colour,
// edge to edge, because iOS and Android cut their own shape out of them.
pub(crate) const ICON_32: &[u8] = include_bytes!("web/icons/icon-32.png");
pub(crate) const ICON_180: &[u8] = include_bytes!("web/icons/icon-180.png");
pub(crate) const ICON_192: &[u8] = include_bytes!("web/icons/icon-192.png");
pub(crate) const ICON_512: &[u8] = include_bytes!("web/icons/icon-512.png");
pub(crate) const ICON_MASKABLE_512: &[u8] = include_bytes!("web/icons/icon-maskable-512.png");

/// Served instead of the page when the bridge runs over plain HTTP without the explicit
/// opt-in for bearer tokens: the page could only send its token in the clear and be refused.
pub(crate) const HTTPS_REQUIRED_HTML: &str = include_str!("web/https_required.html");

#[cfg(test)]
mod tests {
    use super::*;

    /// The Content-Security-Policy allows scripts and styles only from files. Anything inline
    /// would be silently dropped by the browser, so it must not creep back in.
    #[test]
    fn the_pages_have_no_inline_script_or_style() {
        for page in [PAGE_HTML, HTTPS_REQUIRED_HTML] {
            assert!(!page.contains("<style"));
            assert!(!page.contains(" style="));
            assert!(!page.contains("javascript:"));
            assert!(!page.contains(" onclick=") && !page.contains(" onload="));
            for script in page.split("<script").skip(1) {
                let (tag, rest) = script.split_once('>').unwrap();
                assert!(
                    tag.contains("src=\"/app.js\""),
                    "only the page's own script"
                );
                assert!(rest.starts_with("</script>"), "no inline script body");
            }
        }
        assert!(PAGE_HTML.contains(r#"<link rel="stylesheet" href="/app.css" />"#));
        assert!(!HTTPS_REQUIRED_HTML.contains("<script"));
    }

    /// Nothing is loaded from anywhere else: the phone may be offline, and the policy forbids it.
    #[test]
    fn the_page_loads_nothing_from_other_origins() {
        for asset in [PAGE_HTML, PAGE_CSS, PAGE_JS, HTTPS_REQUIRED_HTML, MANIFEST] {
            // The SVG namespace is a name for the icons the script draws, not an address.
            let asset = asset.replace("'http://www.w3.org/2000/svg'", "");
            assert!(!asset.contains("http://") && !asset.contains("https://"));
            assert!(!asset.contains("url("));
        }
    }

    /// SB-03: a link carries only a one-time code, never a token, and a token in the address
    /// (fragment or query) is not taken any more: such a link could silently replace the
    /// phone's pairing. The fragment is wiped before the code is used.
    #[test]
    fn the_page_takes_a_pairing_code_from_the_link_and_never_a_token() {
        assert!(!PAGE_JS.contains("get('token')"));
        assert!(!PAGE_JS.contains("location.search"));
        assert!(PAGE_JS.contains("fragment.get('pair')"));
        assert!(PAGE_JS.contains("'/api/v1/pair'"));
        let wiped = PAGE_JS.find("history.replaceState").unwrap();
        let claimed = PAGE_JS.find("claim(pairCode").unwrap();
        assert!(wiped < claimed);
    }

    /// The two languages of the page (en, zh) say the same things, and every text the markup
    /// asks for exists. A missing key would show up as "undefined" on the phone.
    #[test]
    fn every_text_exists_in_both_languages() {
        let section = |from: &str, to: &str| -> Vec<String> {
            let start = PAGE_JS.find(from).unwrap();
            let end = start + PAGE_JS[start..].find(to).unwrap();
            let mut keys: Vec<String> = PAGE_JS[start..end]
                .lines()
                .filter_map(|line| {
                    let key = line.strip_prefix("      ")?.split(':').next()?;
                    (!key.starts_with(' ')
                        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
                    .then(|| key.to_owned())
                })
                .collect();
            keys.sort();
            keys
        };
        let en = section("\n    en: {", "\n    zh: {");
        let zh = section("\n    zh: {", "\n  };");
        assert!(en.len() > 50, "{en:?}");
        assert_eq!(en, zh);

        let nested = |lang: &str| -> Vec<String> {
            let start = PAGE_JS.find(&format!("\n    {lang}: {{")).unwrap();
            let err = start + PAGE_JS[start..].find("err: {").unwrap();
            let end = err + PAGE_JS[err..].find("\n      },").unwrap();
            let mut keys: Vec<String> = PAGE_JS[err..end]
                .lines()
                .skip(1)
                .filter_map(|line| {
                    Some(line.strip_prefix("        ")?.split(':').next()?.to_owned())
                })
                .collect();
            keys.sort();
            keys
        };
        assert_eq!(nested("en"), nested("zh"));

        for attr in ["data-i18n=\"", "data-i18n-label=\""] {
            for piece in PAGE_HTML.split(attr).skip(1) {
                let key = piece.split('"').next().unwrap();
                assert!(en.iter().any(|k| k == key), "no text for {key}");
            }
        }
    }
}
