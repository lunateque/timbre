//! Routes: the method-plus-pattern table a protocol edge looks up per request.

use crate::ctx::Ctx;
use crate::failure::Fallible;
use crate::failures::KernelFailure;
use crate::future::BoxFuture;
use crate::guard::Guard;
use crate::http::{Method, Request, Response};
use crate::names;

/// The handler shape of a route: takes ownership of the request and answers
/// with a response future.
pub type RouteHandler = fn(Ctx, Request) -> BoxFuture<Fallible<Response>>;

/// One pattern segment: exact text or a named `{name}` capture.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Segment {
    Literal(String),
    Param(String),
}

struct Entry {
    segments: Vec<Segment>,
    method: Method,
    guard: Guard,
    handler: RouteHandler,
}

/// One route the table matched to a request, with everything the edge may
/// see about it. The handler itself is private: only
/// [`Kernel::guarded`](crate::Kernel::guarded) can turn this match into an
/// [`Authorized`](crate::Authorized), and only
/// [`Authorized::run`](crate::Authorized::run) can invoke the handler, so no
/// call site can reach a handler around its guard.
// No `PartialEq`: comparing `RouteHandler` function pointers is unreliable
// across codegen units, so callers never see one.
#[derive(Clone, Debug)]
pub struct Matched {
    guard: Guard,
    params: Vec<(String, String)>,
    handler: RouteHandler,
}

impl Matched {
    /// The guard the kernel must run before the handler; every route has one,
    /// because a route without a declared guard cannot register.
    #[must_use]
    pub fn guard(&self) -> Guard {
        self.guard
    }

    /// The last captured `{name}` segment, matching single-trailing-capture routes.
    #[must_use]
    pub fn param(&self) -> Option<&str> {
        self.params.last().map(|(_, value)| value.as_str())
    }

    /// Every captured `(name, value)` segment in pattern order.
    #[must_use]
    pub fn params(&self) -> &[(String, String)] {
        &self.params
    }

    pub(crate) fn handler(&self) -> RouteHandler {
        self.handler
    }
}

/// What the route table knows about one request path.
#[derive(Clone, Debug)]
pub enum RouteMatch {
    /// A route answers this method and path.
    Found(Matched),
    /// The path has routes, but none for this method (the HTTP edge answers 405).
    MethodNotAllowed,
    /// No route has this path (the HTTP edge answers 404).
    NotFound,
}

/// The route table; owned by the kernel, filled by `Registry::route`.
#[derive(Default)]
pub(crate) struct RouteTable {
    entries: Vec<Entry>,
}

impl RouteTable {
    pub(crate) fn add(
        &mut self,
        method: Method,
        pattern: &'static str,
        guard: Guard,
        handler: RouteHandler,
    ) -> Fallible {
        let Some(segments) = parse(pattern) else {
            return Err(Box::new(KernelFailure::RouteInvalid { pattern }));
        };
        if self
            .entries
            .iter()
            .any(|entry| entry.method == method && same_shape(&entry.segments, &segments))
        {
            return Err(Box::new(KernelFailure::RouteTaken {
                method: method.as_str(),
                pattern,
            }));
        }
        self.entries.push(Entry {
            segments,
            method,
            guard,
            handler,
        });
        Ok(())
    }

    /// Match `method` against `path`. Literal segments beat capture segments at
    /// the earliest differing position, regardless of registration order.
    pub(crate) fn find(&self, method: Method, path: &str) -> RouteMatch {
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        let mut best: Option<&Entry> = None;
        let mut seen_path = false;
        for entry in &self.entries {
            if !matches_path(&entry.segments, &parts) {
                continue;
            }
            seen_path = true;
            if entry.method != method {
                continue;
            }
            if best.is_none_or(|prev| is_more_specific(&entry.segments, &prev.segments)) {
                best = Some(entry);
            }
        }
        if let Some(entry) = best {
            let params = entry
                .segments
                .iter()
                .zip(&parts)
                .filter_map(|(segment, part)| match segment {
                    Segment::Param(name) => Some((name.clone(), (*part).to_owned())),
                    Segment::Literal(_) => None,
                })
                .collect();
            return RouteMatch::Found(Matched {
                guard: entry.guard,
                params,
                handler: entry.handler,
            });
        }
        if seen_path {
            RouteMatch::MethodNotAllowed
        } else {
            RouteMatch::NotFound
        }
    }
}

/// Two patterns collide when they share segment count and literal/capture shape
/// (e.g. `/a/{x}/b` and `/a/{y}/b`).
fn same_shape(left: &[Segment], right: &[Segment]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(a, b)| match (a, b) {
            (Segment::Literal(x), Segment::Literal(y)) => x == y,
            (Segment::Param(_), Segment::Param(_)) => true,
            _ => false,
        })
}

fn matches_path(segments: &[Segment], parts: &[&str]) -> bool {
    segments.len() == parts.len()
        && segments
            .iter()
            .zip(parts)
            .all(|(segment, part)| match segment {
                Segment::Literal(text) => text == part,
                Segment::Param(_) => true,
            })
}

/// Literal beats capture at the earliest differing segment position; on a
/// single path with collision-free entries this defines a strict total order.
fn is_more_specific(candidate: &[Segment], best: &[Segment]) -> bool {
    for (cand, prev) in candidate.iter().zip(best) {
        match (cand, prev) {
            (Segment::Literal(_), Segment::Param(_)) => return true,
            (Segment::Param(_), Segment::Literal(_)) => return false,
            _ => {}
        }
    }
    false
}

/// Split a pattern into segments, `None` when malformed: it must start with
/// `/`, have no empty segments, no stray `{`/`}`, valid `{name}` captures, and
/// no duplicate capture names within the same pattern.
fn parse(pattern: &str) -> Option<Vec<Segment>> {
    let body = pattern.strip_prefix('/')?;
    let segments = if body.is_empty() {
        Vec::new()
    } else {
        let parts: Vec<&str> = body.split('/').collect();
        let mut segments = Vec::with_capacity(parts.len());
        for part in parts {
            if let Some(name) = part.strip_prefix('{') {
                let name = name.strip_suffix('}')?;
                if !names::is_valid_segment(name)
                    || segments
                        .iter()
                        .any(|seg| matches!(seg, Segment::Param(seen) if seen == name))
                {
                    return None;
                }
                segments.push(Segment::Param(name.to_owned()));
            } else if part.is_empty() || part.contains(['{', '}']) {
                return None;
            } else {
                segments.push(Segment::Literal(part.to_owned()));
            }
        }
        segments
    };
    Some(segments)
}

#[cfg(test)]
mod tests;
