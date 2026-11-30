//! The iCloud links of the pre-made iOS Shortcuts (`packaging/ios-shortcuts/`).
//!
//! The owner signs the Shortcuts, adds them on an iPhone or Mac, shares each one with
//! "Copy iCloud Link" and pastes the links here (see `packaging/ios-shortcuts/README.md`).
//! An empty link is one that is not published yet: the setup guide then offers the signed
//! file built into the app, or, if there is none either, says that step is not available.
//! A test checks that every link is a `https://www.icloud.com/shortcuts/` link.

/// 发送剪贴板
pub(crate) const SEND_CLIPBOARD: &str =
    "https://www.icloud.com/shortcuts/384bc1e58c55476a987be3c26c434092";
/// 拉取剪贴板
pub(crate) const PULL_CLIPBOARD: &str =
    "https://www.icloud.com/shortcuts/1618e5a1e4af4282ad9190d026b7db56";
/// 发送文件
pub(crate) const SEND_FILES: &str =
    "https://www.icloud.com/shortcuts/ba99049910224e078590a5ee20fec4bf";
