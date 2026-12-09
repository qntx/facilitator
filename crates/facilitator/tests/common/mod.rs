//! Shared test helpers.

use std::net::{IpAddr, Ipv4Addr, TcpListener};

/// Binds the first available PR-1 test port.
pub(crate) fn bind_listener() -> Option<TcpListener> {
    (18_600..=18_629)
        .find_map(|port| TcpListener::bind((IpAddr::V4(Ipv4Addr::LOCALHOST), port)).ok())
}
