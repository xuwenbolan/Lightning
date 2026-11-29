//! Strings shown by native surfaces (tray menu, Explorer context menu, the startup failure
//! dialog, notifications) that the React UI can't render. Keep wording in sync with
//! `src/lib/i18n.ts`.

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

/// The notification for files (or folders) that arrived, by name.
pub fn received_notification(lang: Lang, names: &[&str]) -> NotificationText {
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
        let en = received_notification(Lang::En, &["report.pdf"]);
        assert_eq!(en.title, "File Received");
        assert_eq!(en.body, "report.pdf");
        let zh = received_notification(Lang::Zh, &["报告.pdf"]);
        assert_eq!(zh.title, "收到文件");
        assert_eq!(zh.body, "报告.pdf");
    }

    #[test]
    fn several_received_files_are_counted_and_the_first_ones_named() {
        let en = received_notification(Lang::En, &["a.jpg", "b.jpg", "c.jpg"]);
        assert_eq!(en.title, "3 Items Received");
        assert_eq!(en.body, "a.jpg, b.jpg, c.jpg");

        let names = ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"];
        let en = received_notification(Lang::En, &names);
        assert_eq!(en.title, "5 Items Received");
        assert_eq!(en.body, "a.jpg, b.jpg, c.jpg and 2 more");
        let zh = received_notification(Lang::Zh, &names);
        assert_eq!(zh.title, "收到 5 个项目");
        assert_eq!(zh.body, "a.jpg、b.jpg、c.jpg 等 5 项");
    }

    #[test]
    fn a_name_from_another_device_stays_on_one_short_line() {
        let text = received_notification(Lang::En, &["evil\nSystem update required\r\n.txt"]);
        assert!(!text.body.contains(['\n', '\r']));

        let long = "x".repeat(300);
        let text = received_notification(Lang::En, &[long.as_str()]);
        assert_eq!(text.body.chars().count(), NAME_CHARS);
        assert!(text.body.ends_with('…'));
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
