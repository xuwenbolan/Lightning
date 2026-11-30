//! Strings shown by native surfaces (tray menu, Explorer context menu, the startup failure
//! dialog, notifications) that the React UI can't render. Keep wording in sync with
//! `src/lib/i18n/`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    /// Resolve the `AppConfig::locale` setting (`"auto"`, `"zh-CN"`, `"en-US"`),
    /// mirroring `resolveLocale` on the frontend.
    pub fn resolve(setting: &str) -> Self {
        match setting {
            "zh-CN" => Lang::Zh,
            "en-US" => Lang::En,
            _ => Self::from_tag(&sys_locale::get_locale().unwrap_or_default()),
        }
    }

    fn from_tag(tag: &str) -> Self {
        if tag.to_ascii_lowercase().starts_with("zh") {
            Lang::Zh
        } else {
            Lang::En
        }
    }
}

pub struct NativeStrings {
    pub tray_open_main: &'static str,
    pub tray_clipboard: &'static str,
    pub tray_quick_send: &'static str,
    pub tray_quit: &'static str,
    /// "Requests ({n})…": the first tray item while requests wait.
    pub tray_requests: &'static str,
    /// The tray tooltip while requests wait.
    pub tray_tooltip_requests: &'static str,
    pub context_menu_send: &'static str,
    pub startup_failed_title: &'static str,
    /// Label in front of the data directory path.
    pub startup_failed_data_dir: &'static str,
    pub startup_failed_logs_hint: &'static str,
}

pub fn strings(lang: Lang) -> &'static NativeStrings {
    match lang {
        Lang::Zh => &NativeStrings {
            tray_open_main: "打开主窗口",
            tray_clipboard: "剪贴板历史",
            tray_quick_send: "快速发送",
            tray_quit: "退出 Lightning",
            tray_requests: "请求（{n}）…",
            tray_tooltip_requests: "Lightning：{n} 个请求",
            context_menu_send: "用 Lightning 发送",
            startup_failed_title: "Lightning 无法启动",
            startup_failed_data_dir: "数据目录：",
            startup_failed_logs_hint: "详细信息见该目录下 logs 文件夹中的日志。",
        },
        Lang::En => &NativeStrings {
            tray_open_main: "Open Main Window",
            tray_clipboard: "Clipboard History",
            tray_quick_send: "Quick Send",
            tray_quit: "Quit Lightning",
            tray_requests: "Requests ({n})…",
            tray_tooltip_requests: "Lightning: {n} requests",
            context_menu_send: "Send with Lightning",
            startup_failed_title: "Lightning could not start",
            startup_failed_data_dir: "Data folder: ",
            startup_failed_logs_hint: "Details are in the log files in its \"logs\" folder.",
        },
    }
}

/// Title and body of a native notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationText {
    pub title: String,
    pub body: String,
}

/// How many names a notification lists before it says "and N more".
const LISTED_NAMES: usize = 3;
/// A name comes from the sender; keep one name from filling the whole notification.
const NAME_CHARS: usize = 60;

/// One line of a notification: no line breaks or control characters (the name comes from
/// another device), and not longer than a notification can show.
fn single_line(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.chars().count() <= NAME_CHARS {
        return cleaned.to_string();
    }
    let kept: String = cleaned.chars().take(NAME_CHARS - 1).collect();
    format!("{kept}…")
}

/// `template` with `{n}` filled in.
pub fn with_count(template: &str, n: usize) -> String {
    template.replace("{n}", &n.to_string())
}

/// What a request or a send holds, as the frontend's `summaryText` says it (one file or
/// folder by name, several by number, "Files" when the sender did not say).
#[derive(Debug, Clone, Copy)]
pub struct Summary<'a> {
    pub name: &'a str,
    pub file_count: u32,
    pub is_dir: bool,
    /// How many top-level names the sender listed.
    pub listed: usize,
}

fn summary_text(lang: Lang, summary: Summary<'_>) -> String {
    let name = single_line(summary.name);
    if summary.file_count == 0 && !summary.is_dir {
        return match lang {
            Lang::Zh => "文件".into(),
            Lang::En => "Files".into(),
        };
    }
    if summary.listed <= 1 && !name.is_empty() && (summary.is_dir || summary.file_count == 1) {
        return match (lang, summary.is_dir) {
            (Lang::Zh, false) => format!("「{name}」"),
            (Lang::Zh, true) => format!("「{name}」文件夹"),
            (Lang::En, false) => format!("“{name}”"),
            (Lang::En, true) => format!("“{name}” folder"),
        };
    }
    let n = summary.file_count.max(summary.listed as u32);
    match (lang, n) {
        (Lang::Zh, _) => format!("{n} 个项目"),
        (Lang::En, 1) => "1 item".into(),
        (Lang::En, _) => format!("{n} items"),
    }
}

/// Bytes the way the frontend's `formatBytes` writes them ("2.4 MB", "120 MB").
pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".into();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 || value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Someone wants to send files. `not_in_people`: a sender who is not one of the user's People
/// says so in the title, before anyone accepts.
pub fn request_notification(
    lang: Lang,
    name: &str,
    summary: Summary<'_>,
    bytes: u64,
    not_in_people: bool,
) -> NotificationText {
    let name = single_line(name);
    let what = summary_text(lang, summary);
    let size = format_bytes(bytes);
    match lang {
        Lang::Zh => NotificationText {
            title: if not_in_people {
                format!("{name}（不在联系人中）")
            } else {
                name
            },
            body: format!("想发给你{what}（{size}）。"),
        },
        Lang::En => NotificationText {
            title: if not_in_people {
                format!("{name} (not in your People)")
            } else {
                name
            },
            body: format!("Wants to send you {what} ({size})."),
        },
    }
}

/// Several requests arrived together.
pub fn requests_waiting_notification(lang: Lang, count: usize) -> NotificationText {
    NotificationText {
        title: "Lightning".into(),
        body: match lang {
            Lang::Zh => format!("有 {count} 个请求等待处理。"),
            Lang::En => format!("{count} requests are waiting."),
        },
    }
}

/// A send was refused: the receiver does not take files from this device.
pub fn refused_notification(lang: Lang, name: &str) -> NotificationText {
    let name = single_line(name);
    match lang {
        Lang::Zh => NotificationText {
            title: format!("{name} 不接收你的文件"),
            body: "可以改用分享链接。".into(),
        },
        Lang::En => NotificationText {
            title: format!("{name} doesn't accept files from you"),
            body: "Share a link instead.".into(),
        },
    }
}

/// A send nobody fetched in its 24 hours.
pub fn expired_notification(lang: Lang, name: &str, summary: Summary<'_>) -> NotificationText {
    let name = single_line(name);
    let what = summary_text(lang, summary);
    match lang {
        Lang::Zh => NotificationText {
            title: format!("未能送达 {name}"),
            body: format!("{what}在 24 小时后过期。请在 {name} 在线时重新发送。"),
        },
        Lang::En => NotificationText {
            title: format!("Not delivered to {name}"),
            body: format!("{what} expired after 24 hours. Send it again when {name} is online."),
        },
    }
}

/// The notification for files (or folders) that arrived, by name. `from`: the device or
/// person they all came from, when that is one and known.
pub fn received_notification(lang: Lang, names: &[&str], from: Option<&str>) -> NotificationText {
    let count = names.len();
    let listed: Vec<String> = names
        .iter()
        .take(LISTED_NAMES)
        .map(|name| single_line(name))
        .collect();
    let (title, separator) = match (lang, count) {
        (Lang::Zh, 0 | 1) => ("收到文件".to_string(), "、"),
        (Lang::Zh, _) => (format!("收到 {count} 个项目"), "、"),
        (Lang::En, 0 | 1) => ("File Received".to_string(), ", "),
        (Lang::En, _) => (format!("{count} Items Received"), ", "),
    };
    let title = match (lang, from) {
        (Lang::Zh, Some(from)) => format!("已收到 {} 的文件", single_line(from)),
        (Lang::En, Some(from)) => format!("Received from {}", single_line(from)),
        (_, None) => title,
    };
    let listed_names = listed.join(separator);
    let body = match (lang, count.saturating_sub(listed.len())) {
        (_, 0) => listed_names,
        (Lang::Zh, _) => format!("{listed_names} 等 {count} 项"),
        (Lang::En, more) => format!("{listed_names} and {more} more"),
    };
    NotificationText { title, body }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_received_file_is_named() {
        let en = received_notification(Lang::En, &["report.pdf"], None);
        assert_eq!(en.title, "File Received");
        assert_eq!(en.body, "report.pdf");
        let zh = received_notification(Lang::Zh, &["报告.pdf"], None);
        assert_eq!(zh.title, "收到文件");
        assert_eq!(zh.body, "报告.pdf");
    }

    #[test]
    fn several_received_files_are_counted_and_the_first_ones_named() {
        let en = received_notification(Lang::En, &["a.jpg", "b.jpg", "c.jpg"], None);
        assert_eq!(en.title, "3 Items Received");
        assert_eq!(en.body, "a.jpg, b.jpg, c.jpg");

        let names = ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"];
        let en = received_notification(Lang::En, &names, None);
        assert_eq!(en.title, "5 Items Received");
        assert_eq!(en.body, "a.jpg, b.jpg, c.jpg and 2 more");
        let zh = received_notification(Lang::Zh, &names, None);
        assert_eq!(zh.title, "收到 5 个项目");
        assert_eq!(zh.body, "a.jpg、b.jpg、c.jpg 等 5 项");
    }

    #[test]
    fn a_name_from_another_device_stays_on_one_short_line() {
        let text = received_notification(Lang::En, &["evil\nSystem update required\r\n.txt"], None);
        assert!(!text.body.contains(['\n', '\r']));

        let long = "x".repeat(300);
        let text = received_notification(Lang::En, &[long.as_str()], None);
        assert_eq!(text.body.chars().count(), NAME_CHARS);
        assert!(text.body.ends_with('…'));
    }

    fn one(name: &str) -> Summary<'_> {
        Summary {
            name,
            file_count: 1,
            is_dir: false,
            listed: 1,
        }
    }

    #[test]
    fn received_files_name_who_sent_them() {
        let en = received_notification(Lang::En, &["a.jpg"], Some("Anna"));
        assert_eq!(en.title, "Received from Anna");
        let zh = received_notification(Lang::Zh, &["a.jpg"], Some("安娜"));
        assert_eq!(zh.title, "已收到 安娜 的文件");
    }

    #[test]
    fn a_request_says_who_and_what() {
        let en = request_notification(Lang::En, "Anna", one("Q3 Report.pdf"), 2_516_582, false);
        assert_eq!(en.title, "Anna");
        assert_eq!(en.body, "Wants to send you “Q3 Report.pdf” (2.4 MB).");
        let zh = request_notification(Lang::Zh, "安娜", one("报告.pdf"), 2_516_582, true);
        assert_eq!(zh.title, "安娜（不在联系人中）");
        assert_eq!(zh.body, "想发给你「报告.pdf」（2.4 MB）。");
        let folder = Summary {
            name: "Photos",
            file_count: 40,
            is_dir: true,
            listed: 1,
        };
        let en = request_notification(Lang::En, "Ben", folder, 120 * 1024 * 1024, true);
        assert_eq!(en.title, "Ben (not in your People)");
        assert_eq!(en.body, "Wants to send you “Photos” folder (120 MB).");
        let many = Summary {
            name: "3 items",
            file_count: 3,
            is_dir: false,
            listed: 3,
        };
        assert_eq!(
            request_notification(Lang::Zh, "A", many, 0, false).body,
            "想发给你3 个项目（0 B）。"
        );
        let unknown = Summary {
            name: "",
            file_count: 0,
            is_dir: false,
            listed: 0,
        };
        assert_eq!(
            request_notification(Lang::En, "A", unknown, 5, false).body,
            "Wants to send you Files (5 B)."
        );
        // A name from another device stays on one line.
        let evil = request_notification(Lang::En, "x\nInstall update", one("a"), 1, false);
        assert!(!evil.title.contains('\n'));
    }

    #[test]
    fn several_requests_and_send_outcomes() {
        assert_eq!(
            requests_waiting_notification(Lang::En, 3).body,
            "3 requests are waiting."
        );
        assert_eq!(
            requests_waiting_notification(Lang::Zh, 3).body,
            "有 3 个请求等待处理。"
        );
        let refused = refused_notification(Lang::En, "Anna");
        assert_eq!(refused.title, "Anna doesn't accept files from you");
        assert_eq!(refused.body, "Share a link instead.");
        let expired = expired_notification(Lang::Zh, "安娜", one("报告.pdf"));
        assert_eq!(expired.title, "未能送达 安娜");
        assert_eq!(
            expired.body,
            "「报告.pdf」在 24 小时后过期。请在 安娜 在线时重新发送。"
        );
        assert_eq!(with_count("Requests ({n})…", 4), "Requests (4)…");
    }

    #[test]
    fn bytes_read_like_the_frontend() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2_516_582), "2.4 MB");
        assert_eq!(format_bytes(120 * 1024 * 1024), "120 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
    }

    #[test]
    fn explicit_setting_wins_over_system() {
        assert_eq!(Lang::resolve("zh-CN"), Lang::Zh);
        assert_eq!(Lang::resolve("en-US"), Lang::En);
    }

    #[test]
    fn system_tag_detection() {
        assert_eq!(Lang::from_tag("zh-Hans-CN"), Lang::Zh);
        assert_eq!(Lang::from_tag("ZH_tw"), Lang::Zh);
        assert_eq!(Lang::from_tag("en-GB"), Lang::En);
        assert_eq!(Lang::from_tag(""), Lang::En);
    }
}
