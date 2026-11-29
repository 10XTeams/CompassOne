//! 本机的局域网地址:二维码里放哪个 IP。

use std::net::Ipv4Addr;

/// 可以给手机连的 IPv4 地址,最像家里 Wi-Fi 的排在最前。带网卡名(`en0`)
pub fn lan_addresses() -> Vec<(String, Ipv4Addr)> {
    let mut list: Vec<(String, Ipv4Addr)> = interfaces().into_iter().filter(|(_, ip)| usable(*ip)).collect();
    list.sort_by_key(|(name, ip)| rank(name, *ip));
    list.dedup_by_key(|(_, ip)| *ip);
    list
}

/// 回环、链路本地、198.18/15(TUN 代理常用的假 IP 段)给手机没用
fn usable(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || (o[0] == 198 && (o[1] & 0xfe) == 18))
}

/// 越小越靠前:有线 / Wi-Fi 网卡上的私有地址最优先,其次其他私有地址(如虚拟机网桥),
/// 再其次 100.64/10(Tailscale 这类),最后其他
fn rank(name: &str, ip: Ipv4Addr) -> (u8, u8) {
    let physical = ["en", "eth", "wl"].iter().any(|p| name.starts_with(p));
    let o = ip.octets();
    let class = if ip.is_private() {
        0
    } else if o[0] == 100 && (o[1] & 0xc0) == 64 {
        1
    } else {
        2
    };
    (class, if physical { 0 } else { 1 })
}

#[cfg(unix)]
fn interfaces() -> Vec<(String, Ipv4Addr)> {
    let mut out = Vec::new();
    // SAFETY:getifaddrs 返回的链表在 freeifaddrs 之前一直有效;只读不改
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            cur = ifa.ifa_next;
            let up = ifa.ifa_flags & (libc::IFF_UP as u32) != 0;
            if !up || ifa.ifa_addr.is_null() || i32::from((*ifa.ifa_addr).sa_family) != libc::AF_INET {
                continue;
            }
            let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned();
            out.push((name, ip));
        }
        libc::freeifaddrs(head);
    }
    out
}

/// 没有 getifaddrs 的平台:向外"连"一个 UDP 地址(不发包),看系统选了哪块网卡
#[cfg(not(unix))]
fn interfaces() -> Vec<(String, Ipv4Addr)> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("192.168.1.1:9").map(|_| s));
    match sock.and_then(|s| s.local_addr()) {
        Ok(std::net::SocketAddr::V4(a)) => vec![("lan".into(), *a.ip())],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_private_wifi_over_tun_and_vpn() {
        let mut list = vec![
            ("utun4".to_string(), Ipv4Addr::new(100, 101, 2, 3)),
            ("bridge100".to_string(), Ipv4Addr::new(192, 168, 64, 1)),
            ("en0".to_string(), Ipv4Addr::new(192, 168, 1, 23)),
        ];
        list.sort_by_key(|(n, ip)| rank(n, *ip));
        assert_eq!(list[0].0, "en0");
        assert_eq!(list[2].0, "utun4");
        assert!(!usable(Ipv4Addr::new(198, 18, 0, 1)));
        assert!(!usable(Ipv4Addr::new(198, 19, 255, 1)));
        assert!(!usable(Ipv4Addr::LOCALHOST));
        assert!(usable(Ipv4Addr::new(10, 0, 0, 5)));
    }
}
