//! macOS: the proxy dictionary of the System Configuration dynamic store.

use super::parse::{snapshot_from_mac, MacProxyValues};
use crate::snapshot::SystemProxySnapshot;
use core_foundation::array::CFArray;
use core_foundation::base::{CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::runloop::{kCFRunLoopDefaultMode, CFRunLoop};
use core_foundation::string::CFString;
use system_configuration::dynamic_store::{
    SCDynamicStore, SCDynamicStoreBuilder, SCDynamicStoreCallBackContext,
};
use tokio::sync::watch;
use tracing::debug;

/// The key the system updates when the proxy settings of the active network change.
const PROXIES_KEY: &str = "State:/Network/Global/Proxies";

const NUMBER_KEYS: &[&str] = &[
    "HTTPEnable",
    "HTTPPort",
    "HTTPSEnable",
    "HTTPSPort",
    "SOCKSEnable",
    "SOCKSPort",
    "ExcludeSimpleHostnames",
    "ProxyAutoConfigEnable",
    "ProxyAutoDiscoveryEnable",
];

const STRING_KEYS: &[&str] = &[
    "HTTPProxy",
    "HTTPSProxy",
    "SOCKSProxy",
    "ProxyAutoConfigURLString",
];

pub(super) fn read() -> SystemProxySnapshot {
    let Some(store) = SCDynamicStoreBuilder::new("lightning-netenv").build() else {
        debug!("could not open the system configuration store");
        return SystemProxySnapshot::none();
    };
    match store.get_proxies() {
        Some(dict) => snapshot_from_mac(&values_of(&dict)),
        None => SystemProxySnapshot::none(),
    }
}

fn values_of(dict: &CFDictionary<CFString, CFType>) -> MacProxyValues {
    let mut values = MacProxyValues::default();
    for key in NUMBER_KEYS {
        let number = dict
            .find(CFString::from_static_string(key))
            .and_then(|value| value.downcast::<CFNumber>())
            .and_then(|number| number.to_i64());
        if let Some(number) = number {
            values.numbers.insert((*key).to_owned(), number);
        }
    }
    for key in STRING_KEYS {
        let text = dict
            .find(CFString::from_static_string(key))
            .and_then(|value| value.downcast::<CFString>());
        if let Some(text) = text {
            values.strings.insert((*key).to_owned(), text.to_string());
        }
    }
    if let Some(list) = dict
        .find(CFString::from_static_string("ExceptionsList"))
        .and_then(|value| value.downcast::<CFArray>())
    {
        for item in list.iter() {
            // SAFETY: the array holds Core Foundation objects and stays alive (and retains
            // them) for the duration of this loop; `wrap_under_get_rule` retains again.
            let item = unsafe { CFType::wrap_under_get_rule(*item) };
            if let Some(text) = item.downcast::<CFString>() {
                values.exceptions.push(text.to_string());
            }
        }
    }
    values
}

fn on_change(_store: SCDynamicStore, _changed: CFArray<CFString>, tx: &mut watch::Sender<u64>) {
    tx.send_modify(|count| *count = count.wrapping_add(1));
}

/// A thread with a run loop that hears the store's change notification for the proxy key.
pub(super) fn spawn_notifier() -> Option<watch::Receiver<u64>> {
    let (tx, rx) = watch::channel(0u64);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<bool>();
    let spawned = std::thread::Builder::new()
        .name("lightning-proxy-watch".into())
        .spawn(move || {
            let context = SCDynamicStoreCallBackContext {
                callout: on_change,
                info: tx,
            };
            let Some(store) = SCDynamicStoreBuilder::new("lightning-netenv-watch")
                .callback_context(context)
                .build()
            else {
                let _ = ready_tx.send(false);
                return;
            };
            let keys = CFArray::from_CFTypes(&[CFString::from_static_string(PROXIES_KEY)]);
            let patterns = CFArray::<CFString>::from_CFTypes(&[]);
            if !store.set_notification_keys(&keys, &patterns) {
                let _ = ready_tx.send(false);
                return;
            }
            let Some(source) = store.create_run_loop_source() else {
                let _ = ready_tx.send(false);
                return;
            };
            let run_loop = CFRunLoop::get_current();
            // SAFETY: a constant the framework exports.
            run_loop.add_source(&source, unsafe { kCFRunLoopDefaultMode });
            let _ = ready_tx.send(true);
            // Runs for the life of the process: the store and the source stay alive here.
            CFRunLoop::run_current();
        });
    if spawned.is_err() {
        return None;
    }
    match ready_rx.recv() {
        Ok(true) => Some(rx),
        _ => {
            debug!("no proxy change notification; proxy settings are re-read on a timer");
            None
        }
    }
}
