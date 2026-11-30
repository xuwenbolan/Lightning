//! Windows: PAC / WPAD through WinHTTP's `WinHttpGetProxyForUrl`, which fetches and runs
//! the script (or discovers it by DHCP / DNS) the way the system's own clients do.

use crate::handle::USER_AGENT;
use crate::pac::{parse_winhttp_list, PacEntry, PacError, EVALUATION_TIMEOUT};
use crate::snapshot::PacSource;
use url::Url;
use windows_sys::Win32::Foundation::{GetLastError, GlobalFree};
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpGetProxyForUrl, WinHttpOpen, WinHttpSetTimeouts,
    WINHTTP_ACCESS_TYPE_NAMED_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_AUTOPROXY_AUTO_DETECT,
    WINHTTP_AUTOPROXY_CONFIG_URL, WINHTTP_AUTOPROXY_OPTIONS, WINHTTP_AUTO_DETECT_TYPE_DHCP,
    WINHTTP_AUTO_DETECT_TYPE_DNS_A, WINHTTP_PROXY_INFO,
};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A WinHTTP session, closed when dropped.
struct Session(*mut core::ffi::c_void);

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: a handle WinHttpOpen returned, closed once.
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Take a string WinHTTP allocated with `GlobalAlloc`, and free it.
fn take(text: *mut u16) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: WinHTTP returns a NUL-terminated UTF-16 string it allocated; it is read up to
    // the NUL, copied, and freed once.
    unsafe {
        let mut len = 0usize;
        while *text.add(len) != 0 {
            len += 1;
        }
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        GlobalFree(text as _);
        value
    }
}

pub(super) fn evaluate(source: &PacSource, url: &Url) -> Result<Vec<PacEntry>, PacError> {
    let agent = wide(USER_AGENT);
    // SAFETY: `agent` is NUL-terminated and outlives the call; null proxy strings are
    // allowed for WINHTTP_ACCESS_TYPE_NO_PROXY.
    let handle = unsafe {
        WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    };
    if handle.is_null() {
        // SAFETY: no preconditions.
        let code = unsafe { GetLastError() };
        return Err(PacError(format!(
            "WinHTTP could not open a session (error {code})"
        )));
    }
    let session = Session(handle);
    let millis = i32::try_from(EVALUATION_TIMEOUT.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: a valid session handle.
    unsafe { WinHttpSetTimeouts(session.0, millis, millis, millis, millis) };

    let config_url;
    let mut options = WINHTTP_AUTOPROXY_OPTIONS {
        fAutoLogonIfChallenged: 1,
        ..WINHTTP_AUTOPROXY_OPTIONS::default()
    };
    match source {
        PacSource::Url(script) => {
            config_url = wide(script);
            options.dwFlags = WINHTTP_AUTOPROXY_CONFIG_URL;
            options.lpszAutoConfigUrl = config_url.as_ptr();
        }
        PacSource::Wpad => {
            options.dwFlags = WINHTTP_AUTOPROXY_AUTO_DETECT;
            options.dwAutoDetectFlags =
                WINHTTP_AUTO_DETECT_TYPE_DHCP | WINHTTP_AUTO_DETECT_TYPE_DNS_A;
        }
    }
    let target = wide(url.as_str());
    let mut info = WINHTTP_PROXY_INFO::default();
    // SAFETY: the session, the target string and the options (with the script URL they
    // point to) are valid for the whole call; `info` receives strings freed in `take`.
    let ok = unsafe { WinHttpGetProxyForUrl(session.0, target.as_ptr(), &mut options, &mut info) };
    if ok == 0 {
        // SAFETY: no preconditions.
        let code = unsafe { GetLastError() };
        return Err(PacError(format!(
            "WinHTTP could not run the PAC script (error {code})"
        )));
    }
    let proxies = take(info.lpszProxy);
    let _bypass = take(info.lpszProxyBypass);
    if info.dwAccessType != WINHTTP_ACCESS_TYPE_NAMED_PROXY {
        return Ok(vec![PacEntry::Direct]);
    }
    let entries = parse_winhttp_list(&proxies, url.scheme());
    if entries.is_empty() {
        return Err(PacError("the PAC script named no usable proxy".into()));
    }
    Ok(entries)
}
