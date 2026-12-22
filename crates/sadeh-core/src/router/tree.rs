use std::sync::Arc;

use crate::error::SadehError;
use crate::handler::HandlerId;
use crate::http::Params;
use crate::router::method::{HttpMethod, MethodMask, METHOD_COUNT};
use crate::uploads::UploadConfig;

const MAX_OPTIONAL_EXPANSIONS: usize = 64;

#[derive(Debug, Clone)]
enum Segment {
    Static(String),
    Param,
    Wildcard,
}

#[derive(Debug, Clone)]
struct RouteEntry {
    handler_id: HandlerId,
    /// Parameter names ordered by appearance in the route pattern.
    /// Stored per route entry (not on trie nodes) so sibling routes like
    /// `/users/:id/posts` and `/users/:user_id/profile` never conflict.
    param_names: Vec<Arc<str>>,
    upload_config: Option<Arc<UploadConfig>>,
}

#[derive(Debug, Default)]
struct Node {
    static_children: Vec<(String, Node)>,
    param_child: Option<Box<Node>>,
    wildcard_child: Option<Box<Node>>,
    handlers: [Option<RouteEntry>; METHOD_COUNT],
    all_handler: Option<RouteEntry>,
}

impl Node {
    fn allowed_mask(&self) -> MethodMask {
        let mut mask = MethodMask::empty();
        if self.all_handler.is_some() {
            mask.insert(HttpMethod::All);
            return mask;
        }
        for (idx, slot) in self.handlers.iter().enumerate() {
            if slot.is_some() {
                let method = match idx {
                    0 => HttpMethod::Get,
                    1 => HttpMethod::Post,
                    2 => HttpMethod::Put,
                    3 => HttpMethod::Patch,
                    4 => HttpMethod::Delete,
                    5 => HttpMethod::Options,
                    6 => HttpMethod::Head,
                    _ => unreachable!(),
                };
                mask.insert(method);
            }
        }
        mask
    }

    fn resolve_handler(&self, method: HttpMethod) -> Option<(&RouteEntry, bool)> {
        if let Some(idx) = method.index() {
            if let Some(entry) = self.handlers[idx].as_ref() {
                return Some((entry, false));
            }
            if method == HttpMethod::Head {
                if let Some(entry) = self.handlers[HttpMethod::Get.index().unwrap()].as_ref() {
                    return Some((entry, true));
                }
            }
        }
        self.all_handler.as_ref().map(|entry| (entry, false))
    }
}

/// Segment-based trie router with deterministic Express priority:
/// static segments > `:param` segments > `*wildcard` catch-all.
#[derive(Debug, Default)]
pub struct RouteTree {
    root: Node,
}

impl RouteTree {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(
        &mut self,
        method: HttpMethod,
        pattern: &str,
        handler_id: HandlerId,
    ) -> Result<(), SadehError> {
        self.insert_with_upload(method, pattern, handler_id, None)
    }

    pub fn insert_with_upload(
        &mut self,
        method: HttpMethod,
        pattern: &str,
        handler_id: HandlerId,
        upload_config: Option<Arc<UploadConfig>>,
    ) -> Result<(), SadehError> {
        let normalized = normalize_pattern(pattern)?;
        let expanded_routes = expand_optional_segments(&normalized)?;

        for (segments, param_names) in expanded_routes {
            let entry = RouteEntry {
                handler_id,
                param_names,
                upload_config: upload_config.as_ref().map(Arc::clone),
            };
            self.insert_expanded(method, &segments, entry)?;
        }
        Ok(())
    }

    fn insert_expanded(
        &mut self,
        method: HttpMethod,
        segments: &[Segment],
        entry: RouteEntry,
    ) -> Result<(), SadehError> {
        let mut node = &mut self.root;
        for seg in segments {
            match seg {
                Segment::Static(lit) => {
                    let pos = node.static_children.iter().position(|(k, _)| k == lit);
                    if let Some(idx) = pos {
                        node = &mut node.static_children[idx].1;
                    } else {
                        node.static_children.push((lit.clone(), Node::default()));
                        let last = node.static_children.len() - 1;
                        node = &mut node.static_children[last].1;
                    }
                }
                Segment::Param => {
                    node = node.param_child.get_or_insert_with(|| Box::new(Node::default()));
                }
                Segment::Wildcard => {
                    node = node
                        .wildcard_child
                        .get_or_insert_with(|| Box::new(Node::default()));
                }
            }
        }

        match method {
            HttpMethod::All => {
                if node.all_handler.is_some() {
                    return Err(SadehError::invalid_route("duplicate ALL route registered"));
                }
                node.all_handler = Some(entry);
            }
            specific => {
                let idx = specific.index().expect("specific HTTP method has index");
                if node.handlers[idx].is_some() {
                    return Err(SadehError::invalid_route(format!(
                        "duplicate {specific:?} route registered"
                    )));
                }
                node.handlers[idx] = Some(entry);
            }
        }
        Ok(())
    }

    pub fn match_path<'a>(
        &self,
        method: HttpMethod,
        raw_path: &'a str,
    ) -> InternalMatch {
        let normalized_path = normalize_request_path(raw_path);
        let segments: Vec<&str> = if normalized_path == "/" {
            Vec::new()
        } else {
            normalized_path[1..].split('/').collect()
        };

        let mut captured: Vec<String> = Vec::new();
        let mut allowed_mask = MethodMask::empty();

        if let Some((entry, strip_body)) =
            match_node(&self.root, &segments, 0, method, &mut captured, &mut allowed_mask)
        {
            let mut params = Params::new();
            for (name, val) in entry.param_names.iter().zip(captured.into_iter()) {
                params.push((Arc::clone(name), val));
            }
            InternalMatch::Matched {
                handler_id: entry.handler_id,
                params,
                strip_body,
                upload_config: entry.upload_config.as_ref().map(Arc::clone),
            }
        } else if !allowed_mask.is_empty() {
            InternalMatch::MethodNotAllowed { allowed_mask }
        } else {
            InternalMatch::NotFound
        }
    }
}

pub enum InternalMatch {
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

fn match_node<'n>(
    node: &'n Node,
    segments: &[&str],
    depth: usize,
    method: HttpMethod,
    captured: &mut Vec<String>,
    allowed_mask: &mut MethodMask,
) -> Option<(&'n RouteEntry, bool)> {
    if depth == segments.len() {
        if let Some(found) = node.resolve_handler(method) {
            return Some(found);
        }
        allowed_mask.union_with(node.allowed_mask());
        // Wildcard can also match an empty trailing remainder (e.g. `/files` vs `/files/*`).
        if let Some(wild) = node.wildcard_child.as_deref() {
            if let Some(found) = wild.resolve_handler(method) {
                captured.push(String::new());
                return Some(found);
            }
            allowed_mask.union_with(wild.allowed_mask());
        }
        return None;
    }

    let current = segments[depth];

    // 1. Static match (highest priority).
    for (lit, child) in &node.static_children {
        if lit == current {
            if let Some(found) = match_node(child, segments, depth + 1, method, captured, allowed_mask) {
                return Some(found);
            }
            break;
        }
    }

    // 2. Parameter match (`:param`).
    if let Some(param_child) = node.param_child.as_deref() {
        captured.push(percent_decode_lossy(current));
        if let Some(found) =
            match_node(param_child, segments, depth + 1, method, captured, allowed_mask)
        {
            return Some(found);
        }
        captured.pop();
    }

    // 3. Wildcard match (`*` or `*name`, lowest priority).
    if let Some(wild) = node.wildcard_child.as_deref() {
        let remainder = segments[depth..].join("/");
        captured.push(percent_decode_lossy(&remainder));
        if let Some(found) = wild.resolve_handler(method) {
            return Some(found);
        }
        allowed_mask.union_with(wild.allowed_mask());
        captured.pop();
    }

    None
}

fn normalize_pattern(pattern: &str) -> Result<String, SadehError> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err(SadehError::invalid_route("route pattern must not be empty"));
    }
    if !trimmed.starts_with('/') {
        return Err(SadehError::invalid_route(format!(
            "route pattern must start with '/': {pattern}"
        )));
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        if !seg.is_empty() {
            parts.push(seg);
        }
    }
    if parts.is_empty() {
        Ok("/".to_string())
    } else {
        Ok(format!("/{}", parts.join("/")))
    }
}

fn normalize_request_path(path: &str) -> &str {
    if path.is_empty() || path == "/" {
        return "/";
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/"
    } else {
        trimmed
    }
}

fn expand_optional_segments(
    normalized: &str,
) -> Result<Vec<(Vec<Segment>, Vec<Arc<str>>)>, SadehError> {
    if normalized == "/" {
        return Ok(vec![(Vec::new(), Vec::new())]);
    }

    let raw_parts: Vec<&str> = normalized[1..].split('/').collect();
    let mut states: Vec<(Vec<Segment>, Vec<Arc<str>>)> = vec![(Vec::new(), Vec::new())];

    for (idx, part) in raw_parts.iter().enumerate() {
        if let Some(wild_name) = part.strip_prefix('*') {
            if idx != raw_parts.len() - 1 {
                return Err(SadehError::invalid_route(format!(
                    "wildcard segment '{part}' must be the final segment in '{normalized}'"
                )));
            }
            let name: Arc<str> = if wild_name.is_empty() {
                Arc::from("*")
            } else {
                validate_param_name(wild_name, normalized)?;
                Arc::from(wild_name)
            };
            for (segs, names) in &mut states {
                segs.push(Segment::Wildcard);
                names.push(Arc::clone(&name));
            }
            continue;
        }

        if let Some(param_body) = part.strip_prefix(':') {
            let (name_str, optional) = if let Some(stripped) = param_body.strip_suffix('?') {
                (stripped, true)
            } else {
                (param_body, false)
            };
            validate_param_name(name_str, normalized)?;
            let name: Arc<str> = Arc::from(name_str);

            if optional {
                if states.len() * 2 > MAX_OPTIONAL_EXPANSIONS {
                    return Err(SadehError::invalid_route(format!(
                        "too many optional segments in route '{normalized}' (limit {MAX_OPTIONAL_EXPANSIONS})"
                    )));
                }
                let mut next = Vec::with_capacity(states.len() * 2);
                for (segs, names) in states {
                    // Omit optional segment branch.
                    next.push((segs.clone(), names.clone()));
                    // Include optional segment branch.
                    let mut with_segs = segs;
                    let mut with_names = names;
                    with_segs.push(Segment::Param);
                    with_names.push(Arc::clone(&name));
                    next.push((with_segs, with_names));
                }
                states = next;
            } else {
                for (segs, names) in &mut states {
                    segs.push(Segment::Param);
                    names.push(Arc::clone(&name));
                }
            }
            continue;
        }

        for (segs, _) in &mut states {
            segs.push(Segment::Static((*part).to_string()));
        }
    }

    Ok(states)
}

fn validate_param_name(name: &str, pattern: &str) -> Result<(), SadehError> {
    if name.is_empty() {
        return Err(SadehError::invalid_route(format!(
            "empty parameter name in route '{pattern}'"
        )));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(SadehError::invalid_route(format!(
            "invalid parameter name '{name}' in route '{pattern}'"
        )));
    }
    Ok(())
}

/// Safely percent-decodes a single path segment or wildcard remainder.
fn percent_decode_lossy(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expect_match(
        tree: &RouteTree,
        method: HttpMethod,
        path: &str,
        expected_id: usize,
        expected_params: &[(&str, &str)],
        expected_strip: bool,
    ) {
        match tree.match_path(method, path) {
            InternalMatch::Matched {
                handler_id,
                params,
                strip_body,
                ..
            } => {
                assert_eq!(handler_id.0, expected_id, "handler mismatch for {path}");
                assert_eq!(strip_body, expected_strip, "strip_body mismatch for {path}");
                let actual: Vec<(&str, &str)> =
                    params.iter().map(|(k, v)| (k.as_ref(), v.as_str())).collect();
                assert_eq!(actual, expected_params, "params mismatch for {path}");
            }
            InternalMatch::MethodNotAllowed { allowed_mask } => {
                panic!("expected match for {method:?} {path}, got 405 ({})", allowed_mask.to_allow_header())
            }
            InternalMatch::NotFound => panic!("expected match for {method:?} {path}, got 404"),
        }
    }

    #[test]
    fn static_beats_param_beats_wildcard() {
        let mut tree = RouteTree::new();
        tree.insert(HttpMethod::Get, "/users/me", HandlerId(1)).unwrap();
        tree.insert(HttpMethod::Get, "/users/:id", HandlerId(2)).unwrap();
        tree.insert(HttpMethod::Get, "/users/*", HandlerId(3)).unwrap();

        expect_match(&tree, HttpMethod::Get, "/users/me", 1, &[], false);
        expect_match(&tree, HttpMethod::Get, "/users/42", 2, &[("id", "42")], false);
        expect_match(
            &tree,
            HttpMethod::Get,
            "/users/42/posts",
            3,
            &[("*", "42/posts")],
            false,
        );
    }

    #[test]
    fn sibling_routes_with_different_param_names_do_not_conflict() {
        let mut tree = RouteTree::new();
        tree.insert(HttpMethod::Get, "/users/:id/posts", HandlerId(10))
            .unwrap();
        tree.insert(HttpMethod::Get, "/users/:user_id/profile", HandlerId(11))
            .unwrap();

        expect_match(
            &tree,
            HttpMethod::Get,
            "/users/7/posts",
            10,
            &[("id", "7")],
            false,
        );
        expect_match(
            &tree,
            HttpMethod::Get,
            "/users/7/profile",
            11,
            &[("user_id", "7")],
            false,
        );
    }

    #[test]
    fn supports_optional_params_and_named_wildcards() {
        let mut tree = RouteTree::new();
        tree.insert(HttpMethod::Get, "/archive/:year?", HandlerId(20))
            .unwrap();
        tree.insert(HttpMethod::Get, "/files/*filepath", HandlerId(21))
            .unwrap();

        expect_match(&tree, HttpMethod::Get, "/archive", 20, &[], false);
        expect_match(&tree, HttpMethod::Get, "/archive/2026", 20, &[("year", "2026")], false);
        expect_match(
            &tree,
            HttpMethod::Get,
            "/files/images/logo.png",
            21,
            &[("filepath", "images/logo.png")],
            false,
        );
    }

    #[test]
    fn head_falls_back_to_get_and_all_is_fallback_only() {
        let mut tree = RouteTree::new();
        tree.insert(HttpMethod::Get, "/health", HandlerId(1)).unwrap();
        tree.insert(HttpMethod::All, "/health", HandlerId(2)).unwrap();

        expect_match(&tree, HttpMethod::Get, "/health", 1, &[], false);
        expect_match(&tree, HttpMethod::Head, "/health", 1, &[], true);
        expect_match(&tree, HttpMethod::Post, "/health", 2, &[], false);
    }

    #[test]
    fn returns_405_with_allow_header_and_backtracks_for_methods() {
        let mut tree = RouteTree::new();
        tree.insert(HttpMethod::Get, "/items/new", HandlerId(1)).unwrap();
        tree.insert(HttpMethod::Post, "/items/:id", HandlerId(2)).unwrap();
        tree.insert(HttpMethod::Get, "/only-get", HandlerId(3)).unwrap();

        // POST /items/new backtracks from static `/items/new` into `/items/:id`.
        expect_match(&tree, HttpMethod::Post, "/items/new", 2, &[("id", "new")], false);

        match tree.match_path(HttpMethod::Delete, "/only-get") {
            InternalMatch::MethodNotAllowed { allowed_mask } => {
                assert_eq!(allowed_mask.to_allow_header(), "GET, HEAD");
            }
            _ => panic!("expected 405 Method Not Allowed"),
        }
    }

    #[test]
    fn rejects_invalid_patterns_and_duplicates() {
        let mut tree = RouteTree::new();
        assert!(tree.insert(HttpMethod::Get, "missing-slash", HandlerId(1)).is_err());
        assert!(tree.insert(HttpMethod::Get, "/*/tail", HandlerId(2)).is_err());
        assert!(tree.insert(HttpMethod::Get, "/:", HandlerId(3)).is_err());
        tree.insert(HttpMethod::Get, "/dup", HandlerId(4)).unwrap();
        assert!(tree.insert(HttpMethod::Get, "/dup/", HandlerId(5)).is_err());
    }

    #[test]
    fn decodes_percent_encoded_params() {
        let mut tree = RouteTree::new();
        tree.insert(HttpMethod::Get, "/hello/:name", HandlerId(9)).unwrap();
        expect_match(
            &tree,
            HttpMethod::Get,
            "/hello/Arshia%20S",
            9,
            &[("name", "Arshia S")],
            false,
        );
    }
}
