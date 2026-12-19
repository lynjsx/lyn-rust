//! Parameterized HTTP Router (`/products/{slug}`, `/users/:id`) with open-redirect
//! and absolute-form target protection (H-09).

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::http::request::Request;
use crate::http::response::Response;
use crate::http::security::percent_decode;

pub type RouteHandler = Arc<dyn Fn(&mut Request) -> Response + Send + Sync>;

#[derive(Clone)]
pub struct Route {
    pub method: String,
    pub pattern: String,
    pub name: String,
    pub kind: String, // "page" or "endpoint"
    pub auth_ability: Option<String>,
    pub permissions: Vec<String>,
    pub middlewares: Vec<String>,
    pub handler: RouteHandler,
}

#[derive(Clone, Default)]
pub struct Router {
    routes: Vec<Route>,
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, route: Route) {
        self.routes.push(route);
    }

    pub fn get(&mut self, pattern: impl Into<String>, handler: impl Fn(&mut Request) -> Response + Send + Sync + 'static) {
        self.add_simple("GET", pattern, "endpoint", handler);
    }

    pub fn post(&mut self, pattern: impl Into<String>, handler: impl Fn(&mut Request) -> Response + Send + Sync + 'static) {
        self.add_simple("POST", pattern, "endpoint", handler);
    }

    pub fn put(&mut self, pattern: impl Into<String>, handler: impl Fn(&mut Request) -> Response + Send + Sync + 'static) {
        self.add_simple("PUT", pattern, "endpoint", handler);
    }

    pub fn delete(&mut self, pattern: impl Into<String>, handler: impl Fn(&mut Request) -> Response + Send + Sync + 'static) {
        self.add_simple("DELETE", pattern, "endpoint", handler);
    }

    pub fn add_simple(
        &mut self,
        method: impl Into<String>,
        pattern: impl Into<String>,
        kind: impl Into<String>,
        handler: impl Fn(&mut Request) -> Response + Send + Sync + 'static,
    ) {
        let p = pattern.into();
        let m = method.into().to_ascii_uppercase();
        self.routes.push(Route {
            method: m,
            name: p.clone(),
            pattern: p,
            kind: kind.into(),
            auth_ability: None,
            permissions: Vec::new(),
            middlewares: Vec::new(),
            handler: Arc::new(handler),
        });
    }

    pub fn routes(&self) -> &[Route] {
        &self.routes
    }

    /// Matches method and path (refusing `//host` or non-leading-slash absolute-form targets per H-09).
    pub fn match_route(&self, method: &str, path: &str) -> Option<(&Route, BTreeMap<String, String>)> {
        // H-09: Reject `//host/path`, `/\host`, or absolute-form targets (`http://...`)
        if !path.starts_with('/') || path.starts_with("//") || path.starts_with("/\\") {
            return None;
        }
        let norm_path = normalize_path(path);
        let method_upper = method.to_ascii_uppercase();
        // Of the patterns that fit, the one with fixed text where the others have a parameter: /blog/new before /blog/{slug}
        let mut best: Option<(Vec<u8>, &Route, BTreeMap<String, String>)> = None;
        for route in &self.routes {
            let method_ok = route.method == "ANY"
                || route.method == method_upper
                || (method_upper == "HEAD" && route.method == "GET");
            if !method_ok {
                continue;
            }
            if let Some(params) = match_pattern(&route.pattern, &norm_path) {
                let loose: Vec<u8> = route.pattern.split('/').filter(|s| !s.is_empty()).map(|s| if is_rest(s) { 2 } else { is_param(s) as u8 }).collect();
                if best.as_ref().is_none_or(|b| loose < b.0) {
                    best = Some((loose, route, params));
                }
            }
        }
        best.map(|(_, route, params)| (route, params))
    }
}

pub fn normalize_path(path: &str) -> String {
    if path == "/" {
        return "/".to_string();
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_param(segment: &str) -> bool {
    segment.starts_with(':') || (segment.starts_with('{') && segment.ends_with('}') && segment.len() > 2)
}

/// `{path*}`: this segment and all after it. Only at the end of a pattern.
fn is_rest(segment: &str) -> bool {
    segment.starts_with('{') && segment.ends_with("*}") && segment.len() > 3
}

/// The parameters of `pattern` in `path`, decoded: `%20` is a space. None when it doesn't fit.
pub fn match_pattern(pattern: &str, path: &str) -> Option<BTreeMap<String, String>> {
    let np = normalize_path(pattern);
    if np == path {
        return Some(BTreeMap::new());
    }
    let pat_segs: Vec<&str> = np.trim_start_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    let path_segs: Vec<&str> = path.trim_start_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    let mut params = BTreeMap::new();
    let (pat_segs, path_segs) = match pat_segs.split_last() {
        Some((last, before)) if is_rest(last) => {
            if path_segs.len() < pat_segs.len() {
                return None;
            }
            let (fixed, rest) = path_segs.split_at(before.len());
            let mut parts = Vec::new();
            for r in rest {
                // (it reads like the path of a file, and is used as one sooner or later)
                parts.push(percent_decode(r).filter(|p| !matches!(p.as_str(), "." | "..") && !p.contains(['/', '\\', '\0']))?);
            }
            params.insert(last[1..last.len() - 2].to_string(), parts.join("/"));
            (before.to_vec(), fixed.to_vec())
        }
        _ => (pat_segs, path_segs),
    };
    if pat_segs.len() != path_segs.len() {
        return None;
    }
    for (ps, actual) in pat_segs.iter().zip(path_segs.iter()) {
        if is_param(ps) {
            let name = ps.trim_start_matches(['{', ':']).trim_end_matches('}');
            params.insert(name.to_string(), percent_decode(actual)?);
        } else if ps != actual && (ps.is_ascii() || percent_decode(actual).as_deref() != Some(*ps)) {
            // (an encoded /%61dmin isn't /admin: middleware that looks at the path would miss it)
            return None;
        }
    }
    Some(params)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_params_and_rejects_protocol_relative_paths() {
        let mut r = Router::new();
        r.get("/products/{slug}", |_| Response::text(200, "ok"));
        let (_, params) = r.match_route("GET", "/products/uji-matcha").unwrap();
        assert_eq!(params.get("slug").map(String::as_str), Some("uji-matcha"));
        let (_, params) = r.match_route("GET", "/products/green%20tea%2F2").unwrap();
        assert_eq!(params.get("slug").map(String::as_str), Some("green tea/2"));
        assert!(r.match_route("GET", "/products/%zz").is_none() && r.match_route("GET", "/%70roducts/a").is_none());
        assert!(r.match_route("GET", "//evil.test/products/uji-matcha").is_none());
        assert!(r.match_route("GET", "http://evil.test/products/uji-matcha").is_none());
    }

    #[test]
    fn a_parameter_can_be_several_segments() {
        let mut r = Router::new();
        for p in ["/docs/{path*}", "/docs/{one}", "/docs/intro", "/docs/api/{rest*}"] {
            r.get(p, |_| Response::text(200, "ok"));
        }
        let on = |path: &str| r.match_route("GET", path).map(|(r, p)| (r.pattern.clone(), p.into_values().next().unwrap_or_default()));
        let is = |p: &str, v: &str| Some((p.to_string(), v.to_string()));
        assert_eq!(on("/docs/a/b%20c/d"), is("/docs/{path*}", "a/b c/d"));
        assert_eq!(on("/docs/a"), is("/docs/{one}", "a"));
        assert_eq!(on("/docs/intro"), is("/docs/intro", ""));
        assert_eq!(on("/docs/api/x/y"), is("/docs/api/{rest*}", "x/y"));
        for none in ["/docs", "/docs/a/../b", "/docs/a/%2e%2e/b", "/docs/a/%2E/b", "/docs/a/..%2f..%2fetc/b", "/docs/a/%5c/b", "/docs/a/%00/b", "/docs/a/%zz/b"] {
            assert_eq!(on(none), None, "{none}");
        }
    }

    #[test]
    fn fixed_text_comes_before_parameters() {
        let mut r = Router::new();
        for p in ["/{page}", "/blog/{slug}", "/blog/new", "/{any}/{thing}", "/café", "/blog/{slug}/edit", "/blog/new/{what}"] {
            r.get(p, |_| Response::text(200, "ok"));
        }
        let on = |path: &str| r.match_route("GET", path).unwrap().0.pattern.clone();
        assert_eq!(on("/blog/new"), "/blog/new");
        assert_eq!(on("/blog/other"), "/blog/{slug}");
        assert_eq!(on("/shop/new"), "/{any}/{thing}");
        assert_eq!(on("/blog/new/edit"), "/blog/new/{what}");
        assert_eq!(on("/caf%C3%A9"), "/café");
    }
}
