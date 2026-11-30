//! macOS: PAC / WPAD through CFNetwork. `CFNetworkCopyProxiesForURL` turns the system's
//! proxy dictionary into the list for one URL; where that list names a PAC script,
//! `CFNetworkExecuteProxyAutoConfigurationURL` fetches and runs it on this thread's run
//! loop, bounded by [`EVALUATION_TIMEOUT`].

use crate::endpoint::{ProxyEndpoint, ProxyScheme};
use crate::pac::{PacEntry, PacError, EVALUATION_TIMEOUT};
use crate::snapshot::PacSource;
use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFType, TCFType};
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::number::CFNumber;
use core_foundation::runloop::{CFRunLoop, CFRunLoopSource};
use core_foundation::string::{CFString, CFStringRef};
use core_foundation::url::{CFURLRef, CFURL};
use core_foundation_sys::base::{kCFAllocatorDefault, CFIndex};
use core_foundation_sys::error::CFErrorRef;
use core_foundation_sys::runloop::{CFRunLoopSourceInvalidate, CFRunLoopSourceRef};
use core_foundation_sys::url::CFURLCreateWithString;
use std::ffi::c_void;
use std::time::Instant;
use system_configuration::dynamic_store::SCDynamicStoreBuilder;
use url::Url;

type ResultCallback = extern "C" fn(client: *mut c_void, proxy_list: CFArrayRef, error: CFErrorRef);

/// `CFStreamClientContext`, with the optional callbacks optional.
#[repr(C)]
struct ClientContext {
    version: CFIndex,
    info: *mut c_void,
    retain: Option<extern "C" fn(*const c_void) -> *const c_void>,
    release: Option<extern "C" fn(*const c_void)>,
    copy_description: Option<extern "C" fn(*const c_void) -> CFStringRef>,
}

#[link(name = "CFNetwork", kind = "framework")]
extern "C" {
    static kCFProxyTypeKey: CFStringRef;
    static kCFProxyHostNameKey: CFStringRef;
    static kCFProxyPortNumberKey: CFStringRef;
    static kCFProxyAutoConfigurationURLKey: CFStringRef;
    static kCFProxyTypeNone: CFStringRef;
    static kCFProxyTypeHTTP: CFStringRef;
    static kCFProxyTypeHTTPS: CFStringRef;
    static kCFProxyTypeSOCKS: CFStringRef;
    static kCFProxyTypeAutoConfigurationURL: CFStringRef;

    fn CFNetworkCopyProxiesForURL(url: CFURLRef, proxy_settings: CFDictionaryRef) -> CFArrayRef;
    fn CFNetworkExecuteProxyAutoConfigurationURL(
        proxy_auto_config_url: CFURLRef,
        target_url: CFURLRef,
        callback: ResultCallback,
        client_context: *mut ClientContext,
    ) -> CFRunLoopSourceRef;
}

/// A constant CFNetwork exports, as a `CFString`.
fn constant(value: &CFStringRef) -> CFString {
    // SAFETY: the framework's constants are valid, immortal CFStrings.
    unsafe { CFString::wrap_under_get_rule(*value) }
}

fn cf_url(raw: &str) -> Option<CFURL> {
    let text = CFString::new(raw);
    // SAFETY: `text` is a valid CFString; a null result means the URL was not accepted.
    let url = unsafe {
        CFURLCreateWithString(
            kCFAllocatorDefault,
            text.as_concrete_TypeRef(),
            std::ptr::null(),
        )
    };
    // SAFETY: a non-null URL from a Create function is owned by us.
    (!url.is_null()).then(|| unsafe { CFURL::wrap_under_create_rule(url) })
}

/// What one dictionary of a proxy list says: an entry, a PAC script to run, or nothing
/// usable.
enum Item {
    Entry(PacEntry),
    Script(CFURL),
    Skip,
}

fn item_of(dict: &CFDictionary<CFString, CFType>) -> Item {
    let Some(kind) = dict
        .find(constant(unsafe { &kCFProxyTypeKey }))
        .and_then(|v| v.downcast::<CFString>())
    else {
        return Item::Skip;
    };
    // SAFETY (each `unsafe` below): reading an immortal constant exported by CFNetwork.
    if kind == constant(unsafe { &kCFProxyTypeNone }) {
        return Item::Entry(PacEntry::Direct);
    }
    if kind == constant(unsafe { &kCFProxyTypeAutoConfigurationURL }) {
        return dict
            .find(constant(unsafe { &kCFProxyAutoConfigurationURLKey }))
            .and_then(|v| v.downcast::<CFURL>())
            .map_or(Item::Skip, Item::Script);
    }
    let scheme = if kind == constant(unsafe { &kCFProxyTypeHTTP }) {
        ProxyScheme::Http
    } else if kind == constant(unsafe { &kCFProxyTypeHTTPS }) {
        // macOS calls a plain HTTP proxy used with CONNECT for https "HTTPS".
        ProxyScheme::Http
    } else if kind == constant(unsafe { &kCFProxyTypeSOCKS }) {
        ProxyScheme::Socks5 { remote_dns: true }
    } else {
        return Item::Skip;
    };
    let host = dict
        .find(constant(unsafe { &kCFProxyHostNameKey }))
        .and_then(|v| v.downcast::<CFString>())
        .map(|h| h.to_string());
    let port = dict
        .find(constant(unsafe { &kCFProxyPortNumberKey }))
        .and_then(|v| v.downcast::<CFNumber>())
        .and_then(|n| n.to_i64())
        .and_then(|p| u16::try_from(p).ok());
    match (host, port) {
        (Some(host), Some(port)) if !host.is_empty() => {
            Item::Entry(PacEntry::Proxy(ProxyEndpoint::new(scheme, host, port)))
        }
        _ => Item::Skip,
    }
}

fn items_of(list: &CFArray) -> Vec<Item> {
    list.iter()
        .filter_map(|raw| {
            // SAFETY: the array holds Core Foundation objects and outlives this loop;
            // `wrap_under_get_rule` retains the one it wraps.
            let value = unsafe { CFType::wrap_under_get_rule(*raw) };
            value.downcast::<CFDictionary>().map(|d| {
                // SAFETY: a CFDictionary from a proxy list has CFString keys.
                unsafe {
                    CFDictionary::<CFString, CFType>::wrap_under_get_rule(d.as_concrete_TypeRef())
                }
            })
        })
        .map(|dict| item_of(&dict))
        .collect()
}

/// Where the script's answer lands.
type Slot = Option<Result<Vec<PacEntry>, PacError>>;

extern "C" fn on_result(client: *mut c_void, proxy_list: CFArrayRef, error: CFErrorRef) {
    // SAFETY: `client` is the `Slot` that `run_script` passed in and keeps alive until the
    // run loop has stopped calling back.
    let slot = unsafe { &mut *(client as *mut Slot) };
    if !error.is_null() || proxy_list.is_null() {
        *slot = Some(Err(PacError("the PAC script could not be run".into())));
        return;
    }
    // SAFETY: CFNetwork passes a valid array for the duration of the callback.
    let list: CFArray = unsafe { CFArray::wrap_under_get_rule(proxy_list) };
    let entries = items_of(&list)
        .into_iter()
        .filter_map(|item| match item {
            Item::Entry(entry) => Some(entry),
            _ => None,
        })
        .collect();
    *slot = Some(Ok(entries));
}

fn run_script(
    script: &CFURL,
    target: &CFURL,
    deadline: Instant,
) -> Result<Vec<PacEntry>, PacError> {
    let mut slot: Slot = None;
    let mut context = ClientContext {
        version: 0,
        info: &mut slot as *mut Slot as *mut c_void,
        retain: None,
        release: None,
        copy_description: None,
    };
    // SAFETY: both URLs are valid; the context and the slot it points to live on this stack
    // frame until the source is invalidated below, after which no callback comes.
    let source = unsafe {
        CFNetworkExecuteProxyAutoConfigurationURL(
            script.as_concrete_TypeRef(),
            target.as_concrete_TypeRef(),
            on_result,
            &mut context,
        )
    };
    if source.is_null() {
        return Err(PacError("CFNetwork did not start the PAC script".into()));
    }
    // SAFETY: the source was created for us (create rule).
    let source = unsafe { CFRunLoopSource::wrap_under_create_rule(source) };
    let mode = CFString::from_static_string("dev.lightning.pac");
    let run_loop = CFRunLoop::get_current();
    run_loop.add_source(&source, mode.as_concrete_TypeRef());
    while slot.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        CFRunLoop::run_in_mode(mode.as_concrete_TypeRef(), left, true);
    }
    run_loop.remove_source(&source, mode.as_concrete_TypeRef());
    // SAFETY: a valid source; invalidating it guarantees the callback is not called again.
    unsafe { CFRunLoopSourceInvalidate(source.as_concrete_TypeRef()) };
    slot.unwrap_or_else(|| Err(PacError("the PAC script took too long".into())))
}

pub(super) fn evaluate(_source: &PacSource, url: &Url) -> Result<Vec<PacEntry>, PacError> {
    let deadline = Instant::now() + EVALUATION_TIMEOUT;
    let store = SCDynamicStoreBuilder::new("lightning-netenv-pac")
        .build()
        .ok_or_else(|| PacError("no system configuration store".into()))?;
    let settings = store
        .get_proxies()
        .ok_or_else(|| PacError("no proxy settings".into()))?;
    let target =
        cf_url(url.as_str()).ok_or_else(|| PacError("not a URL CFNetwork takes".into()))?;
    // SAFETY: valid URL and dictionary; the result follows the copy rule.
    let list = unsafe {
        CFNetworkCopyProxiesForURL(target.as_concrete_TypeRef(), settings.as_concrete_TypeRef())
    };
    if list.is_null() {
        return Err(PacError("CFNetwork gave no proxy list".into()));
    }
    // SAFETY: we own the copied array.
    let list: CFArray = unsafe { CFArray::wrap_under_create_rule(list) };
    let mut entries = Vec::new();
    for item in items_of(&list) {
        match item {
            Item::Entry(entry) => entries.push(entry),
            Item::Script(script) => match run_script(&script, &target, deadline) {
                Ok(found) => entries.extend(found),
                Err(err) if entries.is_empty() => return Err(err),
                Err(_) => {}
            },
            Item::Skip => {}
        }
    }
    if entries.is_empty() {
        return Err(PacError("the proxy list had nothing usable".into()));
    }
    Ok(entries)
}
