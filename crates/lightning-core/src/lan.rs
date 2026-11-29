//! Helpers for reaching this desktop from a phone on the same LAN.

use qrcode::render::svg;
use qrcode::{EcLevel, QrCode};
use std::net::Ipv4Addr;

/// Interface name fragments of virtual adapters a phone can never reach (containers, VMs,
/// proxy TUNs). Matched case-insensitively.
const VIRTUAL_IFACE_HINTS: &[&str] = &[
    "docker",
    "veth",
    "br-",
    "virbr",
    "vmnet",
    "vbox",
    "virtualbox",
    "vethernet",
    "wsl",
    "hyper-v",
    "utun",
    "tun",
    "tap",
    "clash",
    "meta",
    "wg",
    "zt",
];

/// This machine's private LAN IPv4 addresses, most likely home/office Wi-Fi first.
/// Phones resolve `.local` names unreliably, so pairing QR codes use these instead.
pub fn lan_ipv4_addresses() -> Vec<Ipv4Addr> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut addrs: Vec<Ipv4Addr> = ifaces
        .into_iter()
        .filter(|iface| {
            let name = iface.name.to_ascii_lowercase();
            !VIRTUAL_IFACE_HINTS.iter().any(|hint| name.contains(hint))
        })
        .filter_map(|iface| match iface.ip() {
            std::net::IpAddr::V4(ip) if ip.is_private() && !ip.is_loopback() => Some(ip),
            _ => None,
        })
        .collect();
    addrs.sort_by_key(|ip| (lan_rank(*ip), *ip));
    addrs.dedup();
    addrs
}

/// 192.168/16 is what home routers hand out, so it is the best guess for "same Wi-Fi".
fn lan_rank(ip: Ipv4Addr) -> u8 {
    match ip.octets() {
        [192, 168, ..] => 0,
        [10, ..] => 1,
        _ => 2,
    }
}

/// Renders `text` as a QR code SVG (dark modules on a light background, with quiet zone).
pub fn qr_svg(text: &str) -> anyhow::Result<String> {
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M)?;
    Ok(code
        .render::<svg::Color<'_>>()
        .min_dimensions(200, 200)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .quiet_zone(true)
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_home_wifi_first() {
        let mut ips = [
            Ipv4Addr::new(172, 20, 0, 3),
            Ipv4Addr::new(10, 0, 0, 8),
            Ipv4Addr::new(192, 168, 1, 23),
        ];
        ips.sort_by_key(|ip| (lan_rank(*ip), *ip));
        assert_eq!(ips[0], Ipv4Addr::new(192, 168, 1, 23));
        assert_eq!(ips[2], Ipv4Addr::new(172, 20, 0, 3));
    }

    #[test]
    fn qr_svg_renders() {
        let svg = qr_svg("https://192.168.1.23:53318/#token=abc").unwrap();
        assert!(svg.contains("<svg"));
    }

    #[test]
    fn lan_addresses_are_private() {
        for ip in lan_ipv4_addresses() {
            assert!(ip.is_private());
        }
    }
}
