use http::Method;

use crate::error::SadehError;

pub const METHOD_COUNT: usize = 7;

/// HTTP methods supported directly by Sadeh's router.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Get = 0,
    Post = 1,
    Put = 2,
    Patch = 3,
    Delete = 4,
    Options = 5,
    Head = 6,
    All = 7,
}

impl HttpMethod {
    pub fn parse(raw: &str) -> Result<Self, SadehError> {
        match raw.to_ascii_uppercase().as_str() {
            "GET" => Ok(Self::Get),
            "POST" => Ok(Self::Post),
            "PUT" => Ok(Self::Put),
            "PATCH" => Ok(Self::Patch),
            "DELETE" => Ok(Self::Delete),
            "OPTIONS" => Ok(Self::Options),
            "HEAD" => Ok(Self::Head),
            "ALL" | "*" => Ok(Self::All),
            other => Err(SadehError::invalid_route(format!(
                "unsupported HTTP method: {other}"
            ))),
        }
    }

    pub fn from_http_method(method: &Method) -> Option<Self> {
        match *method {
            Method::GET => Some(Self::Get),
            Method::POST => Some(Self::Post),
            Method::PUT => Some(Self::Put),
            Method::PATCH => Some(Self::Patch),
            Method::DELETE => Some(Self::Delete),
            Method::OPTIONS => Some(Self::Options),
            Method::HEAD => Some(Self::Head),
            _ => None,
        }
    }

    pub fn index(self) -> Option<usize> {
        let idx = self as usize;
        if idx < METHOD_COUNT {
            Some(idx)
        } else {
            None
        }
    }

    pub fn bit(self) -> u8 {
        match self {
            Self::All => (1 << METHOD_COUNT) - 1,
            specific => 1 << (specific as u8),
        }
    }
}

/// Compact bitmask of allowed HTTP methods used for `405 Method Not Allowed`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MethodMask(u8);

impl MethodMask {
    pub fn empty() -> Self {
        Self(0)
    }

    pub fn insert(&mut self, method: HttpMethod) {
        self.0 |= method.bit();
        if method == HttpMethod::Get {
            // RFC 9110: GET endpoints implicitly support HEAD.
            self.0 |= HttpMethod::Head.bit();
        }
    }

    pub fn union_with(&mut self, other: MethodMask) {
        self.0 |= other.0;
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn to_allow_header(self) -> String {
        const ORDERED: &[(HttpMethod, &str)] = &[
            (HttpMethod::Get, "GET"),
            (HttpMethod::Head, "HEAD"),
            (HttpMethod::Post, "POST"),
            (HttpMethod::Put, "PUT"),
            (HttpMethod::Patch, "PATCH"),
            (HttpMethod::Delete, "DELETE"),
            (HttpMethod::Options, "OPTIONS"),
        ];
        let mut out = String::new();
        for &(m, name) in ORDERED {
            if self.0 & m.bit() != 0 {
                if !out.is_empty() {
                    out.push_str(", ");
                }
                out.push_str(name);
            }
        }
        out
    }
}
