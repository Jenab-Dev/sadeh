use std::net::IpAddr;

use http::StatusCode;

use crate::error::SadehError;
use crate::http::{CoreRequest, CoreResponse};
use crate::middleware::{Middleware, MiddlewareAction, MiddlewarePhase};

#[derive(Debug, Clone)]
enum IpRule {
    V4 { network: u32, mask: u32 },
    V6 { network: u128, mask: u128 },
}

impl IpRule {
    fn parse(raw: &str) -> Result<Self, SadehError> {
        let s = raw.trim();
        if let Some((ip_s, prefix_s)) = s.split_once('/') {
            let ip: IpAddr = ip_s
                .parse()
                .map_err(|_| SadehError::config(format!("invalid IP in CIDR '{s}'")))?;
            let prefix: u8 = prefix_s
                .parse()
                .map_err(|_| SadehError::config(format!("invalid prefix in CIDR '{s}'")))?;
            match ip {
                IpAddr::V4(v4) if prefix <= 32 => {
                    let mask = if prefix == 0 {
                        0
                    } else {
                        u32::MAX << (32 - prefix)
                    };
                    Ok(Self::V4 {
                        network: u32::from(v4) & mask,
                        mask,
                    })
                }
                IpAddr::V6(v6) if prefix <= 128 => {
                    let mask = if prefix == 0 {
                        0
                    } else {
                        u128::MAX << (128 - prefix)
                    };
                    Ok(Self::V6 {
                        network: u128::from(v6) & mask,
                        mask,
                    })
                }
                _ => Err(SadehError::config(format!("CIDR prefix out of range: '{s}'"))),
            }
        } else {
            let ip: IpAddr = s
                .parse()
                .map_err(|_| SadehError::config(format!("invalid IP address '{s}'")))?;
            match ip {
                IpAddr::V4(v4) => Ok(Self::V4 {
                    network: u32::from(v4),
                    mask: u32::MAX,
                }),
                IpAddr::V6(v6) => Ok(Self::V6 {
                    network: u128::from(v6),
                    mask: u128::MAX,
                }),
            }
        }
    }

    fn matches(&self, ip: IpAddr) -> bool {
        match (self, ip) {
            (Self::V4 { network, mask }, IpAddr::V4(v4)) => (u32::from(v4) & mask) == *network,
            (Self::V6 { network, mask }, IpAddr::V6(v6)) => (u128::from(v6) & mask) == *network,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct IpFilterConfig {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

/// Rust-native IP allowlist / denylist middleware with CIDR support.
/// `deny` rules take precedence over `allow` rules.
pub struct IpFilterMiddleware {
    allow: Vec<IpRule>,
    deny: Vec<IpRule>,
}

impl IpFilterMiddleware {
    pub fn new(config: IpFilterConfig) -> Result<Self, SadehError> {
        let allow = config
            .allow
            .iter()
            .map(|s| IpRule::parse(s))
            .collect::<Result<Vec<_>, _>>()?;
        let deny = config
            .deny
            .iter()
            .map(|s| IpRule::parse(s))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { allow, deny })
    }
}

impl Middleware for IpFilterMiddleware {
    fn phase(&self) -> MiddlewarePhase {
        MiddlewarePhase::PreRoute
    }

    fn before(&self, req: &mut CoreRequest) -> MiddlewareAction {
        let ip = req.remote_addr.ip();
        if self.deny.iter().any(|r| r.matches(ip)) {
            return MiddlewareAction::Respond(CoreResponse::error_json(
                StatusCode::FORBIDDEN,
                "Forbidden",
            ));
        }
        if !self.allow.is_empty() && !self.allow.iter().any(|r| r.matches(ip)) {
            return MiddlewareAction::Respond(CoreResponse::error_json(
                StatusCode::FORBIDDEN,
                "Forbidden",
            ));
        }
        MiddlewareAction::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_and_exact_ip_matching() {
        let v4_rule = IpRule::parse("192.168.1.0/24").unwrap();
        assert!(v4_rule.matches("192.168.1.42".parse().unwrap()));
        assert!(!v4_rule.matches("192.168.2.1".parse().unwrap()));

        let v6_rule = IpRule::parse("::1/128").unwrap();
        assert!(v6_rule.matches("::1".parse().unwrap()));
        assert!(!v6_rule.matches("::2".parse().unwrap()));
    }
}
