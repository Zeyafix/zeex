use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use thiserror::Error;
use zeex_core::{PcAccessTransportSettings, TransportSecurityMode};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LocalBindHost {
    Localhost,
    Ip(IpAddr),
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PerimeterViolation {
    #[error("bind host must not be empty")]
    EmptyBindHost,

    #[error("bind port must be greater than zero")]
    InvalidPort,

    #[error("disallowed bind host `{host}`: only local interface addresses are permitted")]
    DisallowedBindHost { host: String },

    #[error("disallowed local IP `{ip}`: only local interface addresses are permitted")]
    DisallowedLocalIp { ip: IpAddr },

    #[error("missing Host header")]
    MissingHostHeader,

    #[error("invalid Host header `{header}`")]
    InvalidHostHeader { header: String },

    #[error("disallowed Host header `{header}`")]
    DisallowedHostHeader { header: String },

    #[error("invalid Origin header `{header}`")]
    InvalidOriginHeader { header: String },

    #[error("Origin scheme mismatch: expected `{expected}`, got `{actual}`")]
    OriginSchemeMismatch {
        expected: &'static str,
        actual: String,
    },

    #[error("disallowed Origin header `{header}`")]
    DisallowedOriginHeader { header: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedHost {
    Localhost,
    Ip(IpAddr),
    Other,
}

#[must_use]
pub fn is_local_interface_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_local_ipv4(v4),
        IpAddr::V6(v6) => is_local_ipv6(v6),
    }
}

fn is_local_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local()
}

fn is_local_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() {
        return true;
    }
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_local_ipv4(mapped);
    }
    let segments = ip.segments();
    let first = segments.first().copied().unwrap_or(0);
    let is_unique_local = (first & 0xfe00) == 0xfc00;
    let is_link_local = (first & 0xffc0) == 0xfe80;
    is_unique_local || is_link_local
}

pub fn validate_bind_host(bind_host: &str) -> Result<LocalBindHost, PerimeterViolation> {
    if bind_host.trim().is_empty() {
        return Err(PerimeterViolation::EmptyBindHost);
    }
    if bind_host != bind_host.trim()
        || bind_host
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err(PerimeterViolation::DisallowedBindHost {
            host: bind_host.to_owned(),
        });
    }
    if bind_host.eq_ignore_ascii_case("localhost") {
        return Ok(LocalBindHost::Localhost);
    }
    if let Ok(ip) = bind_host.parse::<IpAddr>()
        && is_local_interface_ip(ip)
    {
        return Ok(LocalBindHost::Ip(ip));
    }
    Err(PerimeterViolation::DisallowedBindHost {
        host: bind_host.to_owned(),
    })
}

fn parse_port(raw: &str) -> Option<u16> {
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if raw.starts_with('0') {
        return None;
    }
    let port = raw.parse::<u16>().ok()?;
    (port > 0).then_some(port)
}

fn has_forbidden_authority_bytes(raw: &str) -> bool {
    raw.bytes().any(|byte| {
        byte.is_ascii_whitespace()
            || byte.is_ascii_control()
            || matches!(byte, b'/' | b'?' | b'#' | b'@' | b'\\' | b',')
    })
}

fn is_valid_hostname_syntax(host: &str) -> bool {
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    for label in host.split('.') {
        if label.is_empty()
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return false;
        }
    }
    true
}

fn parse_host_authority(raw: &str) -> Option<(ParsedHost, u16)> {
    if raw.is_empty() || has_forbidden_authority_bytes(raw) {
        return None;
    }

    if let Some(rest) = raw.strip_prefix('[') {
        let (ipv6_str, port_part) = rest.split_once(']')?;
        let port_str = port_part.strip_prefix(':')?;
        let ipv6 = ipv6_str.parse::<Ipv6Addr>().ok()?;
        let port = parse_port(port_str)?;
        return Some((ParsedHost::Ip(IpAddr::V6(ipv6)), port));
    }

    if raw.contains('[') || raw.contains(']') {
        return None;
    }

    let mut parts = raw.split(':');
    let host_part = parts.next()?;
    let port_part = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    let port = parse_port(port_part)?;
    if host_part.eq_ignore_ascii_case("localhost") {
        return Some((ParsedHost::Localhost, port));
    }
    if let Ok(ipv4) = host_part.parse::<Ipv4Addr>() {
        return Some((ParsedHost::Ip(IpAddr::V4(ipv4)), port));
    }
    if is_valid_hostname_syntax(host_part) {
        return Some((ParsedHost::Other, port));
    }
    None
}

fn expected_origin_scheme(mode: TransportSecurityMode) -> &'static str {
    match mode {
        TransportSecurityMode::Tls => "https",
        TransportSecurityMode::HttpTrustedNetwork => "http",
    }
}

fn is_valid_scheme_syntax(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerimeterPolicy {
    bind_host: LocalBindHost,
    port: u16,
    allowed_ips: BTreeSet<IpAddr>,
}

impl PerimeterPolicy {
    pub fn new(bind_host: &str, port: u16) -> Result<Self, PerimeterViolation> {
        Self::with_local_ips(bind_host, port, &[])
    }

    pub fn with_local_ips(
        bind_host: &str,
        port: u16,
        local_ips: &[IpAddr],
    ) -> Result<Self, PerimeterViolation> {
        if port == 0 {
            return Err(PerimeterViolation::InvalidPort);
        }
        let validated_bind_host = validate_bind_host(bind_host)?;

        let mut allowed_ips = BTreeSet::new();
        allowed_ips.insert(IpAddr::V4(Ipv4Addr::LOCALHOST));
        allowed_ips.insert(IpAddr::V6(Ipv6Addr::LOCALHOST));
        if let LocalBindHost::Ip(ip) = validated_bind_host {
            allowed_ips.insert(ip);
        }
        for &ip in local_ips {
            if !is_local_interface_ip(ip) {
                return Err(PerimeterViolation::DisallowedLocalIp { ip });
            }
            allowed_ips.insert(ip);
        }

        Ok(Self {
            bind_host: validated_bind_host,
            port,
            allowed_ips,
        })
    }

    pub fn from_settings(settings: &PcAccessTransportSettings) -> Result<Self, PerimeterViolation> {
        Self::new(&settings.bind_host, settings.port)
    }

    pub fn from_settings_with_local_ips(
        settings: &PcAccessTransportSettings,
        local_ips: &[IpAddr],
    ) -> Result<Self, PerimeterViolation> {
        Self::with_local_ips(&settings.bind_host, settings.port, local_ips)
    }

    #[must_use]
    pub fn bind_host(&self) -> &LocalBindHost {
        &self.bind_host
    }

    #[must_use]
    pub const fn port(&self) -> u16 {
        self.port
    }

    #[must_use]
    pub fn allowed_ips(&self) -> Vec<IpAddr> {
        self.allowed_ips.iter().copied().collect()
    }

    fn is_allowed_host(&self, host: &ParsedHost, port: u16) -> bool {
        if port != self.port {
            return false;
        }
        match host {
            ParsedHost::Localhost => true,
            ParsedHost::Ip(ip) => self.allowed_ips.contains(ip),
            ParsedHost::Other => false,
        }
    }

    pub fn validate_host_header(
        &self,
        host_header: Option<&str>,
    ) -> Result<(), PerimeterViolation> {
        let Some(raw) = host_header else {
            return Err(PerimeterViolation::MissingHostHeader);
        };
        if raw.trim().is_empty() {
            return Err(PerimeterViolation::MissingHostHeader);
        }
        let Some((host, port)) = parse_host_authority(raw) else {
            return Err(PerimeterViolation::InvalidHostHeader {
                header: raw.to_owned(),
            });
        };
        if !self.is_allowed_host(&host, port) {
            return Err(PerimeterViolation::DisallowedHostHeader {
                header: raw.to_owned(),
            });
        }
        Ok(())
    }

    pub fn validate_origin_header(
        &self,
        origin_header: Option<&str>,
        active_mode: TransportSecurityMode,
    ) -> Result<(), PerimeterViolation> {
        let Some(raw) = origin_header else {
            return Ok(());
        };
        if raw.trim().is_empty()
            || raw != raw.trim()
            || raw
                .bytes()
                .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        {
            return Err(PerimeterViolation::InvalidOriginHeader {
                header: raw.to_owned(),
            });
        }
        if raw.eq_ignore_ascii_case("null") {
            return Err(PerimeterViolation::DisallowedOriginHeader {
                header: raw.to_owned(),
            });
        }

        let Some((scheme, authority)) = raw.split_once("://") else {
            return Err(PerimeterViolation::InvalidOriginHeader {
                header: raw.to_owned(),
            });
        };
        if !is_valid_scheme_syntax(scheme) {
            return Err(PerimeterViolation::InvalidOriginHeader {
                header: raw.to_owned(),
            });
        }

        let expected = expected_origin_scheme(active_mode);
        if scheme != expected {
            return Err(PerimeterViolation::OriginSchemeMismatch {
                expected,
                actual: scheme.to_owned(),
            });
        }

        let Some((host, port)) = parse_host_authority(authority) else {
            return Err(PerimeterViolation::InvalidOriginHeader {
                header: raw.to_owned(),
            });
        };
        if !self.is_allowed_host(&host, port) {
            return Err(PerimeterViolation::DisallowedOriginHeader {
                header: raw.to_owned(),
            });
        }
        Ok(())
    }

    pub fn validate_request_headers(
        &self,
        host_header: Option<&str>,
        origin_header: Option<&str>,
        active_mode: TransportSecurityMode,
    ) -> Result<(), PerimeterViolation> {
        self.validate_host_header(host_header)?;
        self.validate_origin_header(origin_header, active_mode)
    }
}
