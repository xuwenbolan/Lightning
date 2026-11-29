//! Strings shown by native surfaces (tray menu, Explorer context menu) that the
//! React UI can't render. Keep wording in sync with `src/lib/i18n.ts`.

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
    pub tray_quick_send: &'static str,
    pub tray_quit: &'static str,
    pub context_menu_send: &'static str,
}

pub fn strings(lang: Lang) -> &'static NativeStrings {
    match lang {
        Lang::Zh => &NativeStrings {
            tray_open_main: "打开主窗口",
            tray_quick_send: "快速发送",
            tray_quit: "退出 Lightning",
            context_menu_send: "用 Lightning 发送",
        },
        Lang::En => &NativeStrings {
            tray_open_main: "Open Main Window",
            tray_quick_send: "Quick Send",
            tray_quit: "Quit Lightning",
            context_menu_send: "Send with Lightning",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
