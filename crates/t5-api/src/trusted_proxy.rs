use crate::error::ApiError;
use axum::http::{HeaderMap, HeaderValue};
use std::net::IpAddr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cidr {
    network: u128,
    mask: u128,
    ipv6: bool,
}

impl Cidr {
    fn parse(input: &str) -> Result<Self, ApiError> {
        let text = input.trim();
        let (address, prefix) = match text.split_once('/') {
            Some((ip, len)) => {
                let ip: IpAddr = ip
                    .parse()
                    .map_err(|_| ApiError::validation(format!("非法受信代理地址：{input}")))?;
                let prefix: u32 = len
                    .parse()
                    .map_err(|_| ApiError::validation(format!("非法 CIDR 前缀：{input}")))?;
                (ip, prefix)
            }
            None => {
                let ip: IpAddr = text
                    .parse()
                    .map_err(|_| ApiError::validation(format!("非法受信代理地址：{input}")))?;
                let max = if ip.is_ipv4() { 32 } else { 128 };
                (ip, max)
            }
        };
        let (value, max_prefix) = match address {
            IpAddr::V4(v4) => (u32::from(v4) as u128, 32),
            IpAddr::V6(v6) => (u128::from(v6), 128),
        };
        if prefix > max_prefix {
            return Err(ApiError::validation(format!("CIDR 前缀超出范围：{input}")));
        }
        let mask = if prefix == 0 {
            0
        } else {
            (!0u128) << (128 - prefix)
        };
        let shifted = if max_prefix == 32 { 96 } else { 0 };
        Ok(Self {
            network: (value << shifted) & mask,
            mask,
            ipv6: address.is_ipv6(),
        })
    }

    fn contains(&self, ip: IpAddr) -> bool {
        let (value, ipv6) = match ip {
            IpAddr::V4(v4) => ((u32::from(v4) as u128) << 96, false),
            IpAddr::V6(v6) => (u128::from(v6), true),
        };
        ipv6 == self.ipv6 && (value & self.mask) == self.network
    }
}

#[derive(Debug, Clone)]
pub struct TrustedProxies {
    entries: Vec<Cidr>,
}

impl TrustedProxies {
    pub fn new(values: &[String]) -> Result<Self, ApiError> {
        let entries = values
            .iter()
            .map(|value| Cidr::parse(value))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { entries })
    }

    pub fn is_trusted(&self, ip: IpAddr) -> bool {
        self.entries.iter().any(|entry| entry.contains(ip))
    }

    pub fn client_ip(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        if !self.is_trusted(peer) {
            return peer;
        }
        if let Some(value) = headers.get("x-forwarded-for") {
            if let Some(ip) = self.from_xff(value, peer) {
                return ip;
            }
            return peer;
        }
        if let Some(value) = headers.get("x-real-ip") {
            if let Ok(ip) = value.to_str().ok().unwrap_or("").trim().parse::<IpAddr>() {
                return ip;
            }
        }
        peer
    }

    fn from_xff(&self, value: &HeaderValue, direct_peer: IpAddr) -> Option<IpAddr> {
        let text = value.to_str().ok()?;
        let mut chain = Vec::new();
        for item in text.split(',') {
            let ip = item.trim().parse::<IpAddr>().ok()?;
            chain.push(ip);
        }
        if chain.is_empty() {
            return None;
        }
        let mut current = direct_peer;
        for hop in chain.iter().rev() {
            if !self.is_trusted(current) {
                break;
            }
            current = *hop;
        }
        Some(current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxies(values: &[&str]) -> TrustedProxies {
        TrustedProxies::new(&values.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn private_direct_peer_is_not_automatically_trusted() {
        let p = proxies(&["127.0.0.1/32"]);
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "8.8.8.8".parse().unwrap());
        let private: IpAddr = "192.168.1.10".parse().unwrap();
        assert_eq!(p.client_ip(private, &headers), private);
    }

    #[test]
    fn xff_walks_from_right_and_ignores_untrusted_spoofed_prefix() {
        let p = proxies(&["127.0.0.1/32", "10.0.0.0/8"]);
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            "1.1.1.1, 198.51.100.8, 10.0.0.4".parse().unwrap(),
        );
        let peer: IpAddr = "127.0.0.1".parse().unwrap();
        assert_eq!(p.client_ip(peer, &headers).to_string(), "198.51.100.8");
    }

    #[test]
    fn malformed_header_falls_back_to_peer() {
        let p = proxies(&["127.0.0.1/32"]);
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "garbage".parse().unwrap());
        assert_eq!(p.client_ip("127.0.0.1".parse().unwrap(), &headers), "127.0.0.1".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn cidr_boundaries_are_checked() {
        let p = proxies(&["10.0.0.0/8", "2001:db8::/32"]);
        assert!(p.is_trusted("10.255.1.2".parse().unwrap()));
        assert!(!p.is_trusted("11.0.0.1".parse().unwrap()));
        assert!(p.is_trusted("2001:db8::1".parse().unwrap()));
        assert!(!p.is_trusted("2001:db9::1".parse().unwrap()));
        assert!(TrustedProxies::new(&["10.0.0.0/33".to_string()]).is_err());
    }
}
