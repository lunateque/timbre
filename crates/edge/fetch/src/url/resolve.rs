//! RFC 3986 relative URI reference resolution and dot-segment removal.

use super::{
    ParsedUrl, invalid_url, split_scheme_prefix, strip_fragment, validate_request_target,
    validate_url_chars,
};
use timbre_kernel::Fallible;

impl ParsedUrl {
    /// Resolve a relative or absolute URI reference against `self` per RFC 3986.
    pub(crate) fn resolve(&self, reference: &str) -> Fallible<Self> {
        let trimmed = reference.trim_matches([' ', '\t']);
        if trimmed.is_empty() {
            return Err(invalid_url("empty URI reference"));
        }
        validate_url_chars(trimmed)?;

        let has_scheme_sep = trimmed
            .split_once("://")
            .is_some_and(|(before, _)| !before.contains(['/', '?', '#']));
        if has_scheme_sep || split_scheme_prefix(trimmed).is_some() {
            return Self::parse(trimmed);
        }

        if trimmed.starts_with("//") {
            let full = format!("{}:{trimmed}", self.scheme.as_str());
            return Self::parse(&full);
        }

        let without_fragment = strip_fragment(trimmed);
        if without_fragment.is_empty() {
            return Ok(self.clone());
        }
        if let Some(new_query) = without_fragment.strip_prefix('?') {
            let candidate = Self {
                scheme: self.scheme,
                host: self.host.clone(),
                port: self.port,
                path: self.path.clone(),
                query: Some(new_query.to_owned()),
            };
            validate_request_target(&candidate.request_target())?;
            return Ok(candidate);
        }

        let (rel_path, new_query) = match without_fragment.split_once('?') {
            Some((p, q)) => (p, Some(q.to_owned())),
            None => (without_fragment, None),
        };
        let merged = if rel_path.starts_with('/') {
            remove_dot_segments(rel_path)
        } else {
            let merged_raw = merge_paths(&self.path, rel_path);
            remove_dot_segments(&merged_raw)
        };
        let candidate = Self {
            scheme: self.scheme,
            host: self.host.clone(),
            port: self.port,
            path: merged,
            query: new_query,
        };
        validate_request_target(&candidate.request_target())?;
        Ok(candidate)
    }
}

fn merge_paths(base_path: &str, relative: &str) -> String {
    match base_path.rfind('/') {
        Some(idx) => {
            let (dir, _) = base_path.split_at(idx + 1);
            format!("{dir}{relative}")
        }
        None => format!("/{relative}"),
    }
}

fn remove_dot_segments(path: &str) -> String {
    let inner = path.strip_prefix('/').unwrap_or(path);
    let mut output: Vec<&str> = Vec::new();
    let mut iter = inner.split('/').peekable();
    while let Some(segment) = iter.next() {
        let is_last = iter.peek().is_none();
        match segment {
            "." => {
                if is_last {
                    output.push("");
                }
            }
            ".." => {
                output.pop();
                if is_last {
                    output.push("");
                }
            }
            other => output.push(other),
        }
    }
    let mut result = String::with_capacity(path.len() + 1);
    result.push('/');
    result.push_str(&output.join("/"));
    result
}
