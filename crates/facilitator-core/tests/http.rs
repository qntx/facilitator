//! HTTP helper regression tests.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::num::NonZeroU32;
use std::time::Duration;

use facilitator_core::http::{HttpSettings, client_prefix};

const fn settings(v4_prefix: u8, v6_prefix: u8) -> HttpSettings {
    HttpSettings {
        request_timeout: Duration::from_secs(1),
        anonymous: false,
        keys: Vec::new(),
        ip_rate: NonZeroU32::MIN,
        ip_prefix_v4: v4_prefix,
        ip_prefix_v6: v6_prefix,
        max_clients: 1,
        trusted_proxy_hops: 0,
        cors_origins: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_client_prefix_lengths_mask_every_address_bit() {
        let headers = axum::http::HeaderMap::new();
        let zero_v4 = client_prefix(
            &headers,
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7)),
            &settings(0, 0),
        );
        let zero_v6 = client_prefix(
            &headers,
            IpAddr::V6("2001:db8::1".parse::<Ipv6Addr>().unwrap()),
            &settings(0, 0),
        );
        assert_eq!(zero_v4, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        assert_eq!(zero_v6, IpAddr::V6(Ipv6Addr::UNSPECIFIED));
    }
}
