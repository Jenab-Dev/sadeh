use std::sync::Arc;

use http::Method;

use crate::error::SadehError;
use crate::handler::HandlerId;
use crate::http::Params;
use crate::router::method::{HttpMethod, MethodMask};
use crate::router::tree::{InternalMatch, RouteTree};
use crate::uploads::UploadConfig;

/// Specification for a route registered before building the immutable [`RouteTable`].
#[derive(Debug, Clone)]
pub struct RouteSpec {
    pub method: HttpMethod,
    pub path: String,
    pub handler_id: HandlerId,
    pub upload_config: Option<Arc<UploadConfig>>,
}

/// Outcome of resolving an incoming HTTP method and path against a [`RouteTable`].
#[derive(Debug)]
pub enum MatchResult {
    Matched {
        handler_id: HandlerId,
        params: Params,
        strip_body: bool,
        upload_config: Option<Arc<UploadConfig>>,
    },
    MethodNotAllowed {
        allowed_mask: MethodMask,
    },
    NotFound,
}

/// Immutable compiled routing table shared lock-free across all Tokio worker tasks.
#[derive(Debug)]
pub struct RouteTable {
    tree: RouteTree,
}

impl RouteTable {
    pub fn build(routes: &[RouteSpec]) -> Result<Self, SadehError> {
        let mut tree = RouteTree::new();
        for spec in routes {
            tree.insert_with_upload(
                spec.method,
                &spec.path,
                spec.handler_id,
                spec.upload_config.as_ref().map(Arc::clone),
            )?;
        }
        Ok(Self { tree })
    }

    pub fn resolve(&self, method: &Method, path: &str) -> MatchResult {
        let Some(sadeh_method) = HttpMethod::from_http_method(method) else {
            return MatchResult::NotFound;
        };
        match self.tree.match_path(sadeh_method, path) {
            InternalMatch::Matched {
                handler_id,
                params,
                strip_body,
                upload_config,
            } => MatchResult::Matched {
                handler_id,
                params,
                strip_body,
                upload_config,
            },
            InternalMatch::MethodNotAllowed { allowed_mask } => {
                MatchResult::MethodNotAllowed { allowed_mask }
            }
            InternalMatch::NotFound => MatchResult::NotFound,
        }
    }
}
