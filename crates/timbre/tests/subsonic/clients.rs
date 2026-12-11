//! Replays request sequences recorded from real Android clients (`tempus`,
//! `ultrasonic`, `dsub` traces) against the checked-in copy of the library
//! they browsed.
//!
//! Each trace line holds one request and what the client got back: HTTP status,
//! content type, Subsonic error code and every field path of the body. A replay
//! must give the same status, type and code and keep every field the client saw.
//! Ids are recorded on the stand and differ here, so the trace header labels each
//! id by kind and name, and the replay maps labels to the ids this server returns.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "a malformed trace or fixture must fail the test"
)]

use crate::harness::{FullStack, drain_body, hex_encode};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use timbre_edge_subsonic::SubsonicXml;
use timbre_edge_subsonic::serde_json::{self, Value};
use timbre_kernel::Ctx;
use timbre_kernel::activity::Activity;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::folders::Folders;
use timbre_kernel::http::Method;
use timbre_kernel::media::Media;
use timbre_kernel::playlists::Playlists;
use timbre_kernel::radio::Radio;

const TRACES: [&str; 3] = [
    include_str!("clients/tempus.jsonl"),
    include_str!("clients/ultrasonic.jsonl"),
    include_str!("clients/dsub.jsonl"),
];
const ENVELOPE: [&str; 6] = [
    "status",
    "version",
    "type",
    "serverVersion",
    "openSubsonic",
    "error",
];

fn copy_tree(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            fs::create_dir_all(&target).unwrap();
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn recorded_client_sessions_replay() {
    let library = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/subsonic/clients/library");
    let stack = FullStack::with_library("clients", |music| copy_tree(&library, music));
    let ctx = Ctx::root(&stack.kernel);
    // The sessions touch every module a phone uses; a build without one of them
    // cannot answer what the clients asked.
    let complete = ctx.ports().get::<dyn SubsonicXml>().is_some()
        && ctx.ports().get::<dyn Catalog>().is_some()
        && ctx.ports().get::<dyn Folders>().is_some()
        && ctx.ports().get::<dyn Activity>().is_some()
        && ctx.ports().get::<dyn Playlists>().is_some()
        && ctx.ports().get::<dyn Media>().is_some()
        && stack.has_route(Method::Get, "/rest/ping");
    let Some(key) = stack.api_key.clone().filter(|_| complete) else {
        return;
    };
    // One session in recorded order: the later clients saw the stars, plays and
    // playlists the earlier ones left on the stand.
    let mut replay = Replay {
        stack: &stack,
        key,
        learned: HashMap::new(),
        sizes: HashMap::new(),
        failures: Vec::new(),
        radio: ctx.ports().get::<dyn Radio>().is_some(),
    };
    for trace in TRACES {
        replay.run(trace);
    }
    assert!(
        replay.failures.is_empty(),
        "{} replay mismatches:\n{}",
        replay.failures.len(),
        replay.failures.join("\n")
    );
}

struct Replay<'a> {
    stack: &'a FullStack,
    key: String,
    /// Label to the id this server returned for it.
    learned: HashMap<String, String>,
    /// Full byte length of each streamed track id, for scaling recorded ranges.
    sizes: HashMap<String, usize>,
    failures: Vec<String>,
    radio: bool,
}

impl Replay<'_> {
    fn run(&mut self, trace: &str) {
        let mut lines = trace.lines();
        let header: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        let client = header["client"].as_str().unwrap().to_owned();
        let labels: HashMap<String, String> = header["labels"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
            .collect();
        for (n, line) in lines.enumerate() {
            let step: Value = serde_json::from_str(line).unwrap();
            let at = format!("{client} #{n} {}", step["path"].as_str().unwrap());
            if let Err(why) = self.step(&labels, &step) {
                self.failures.push(format!("{at}: {why}"));
            }
        }
    }

    fn query(
        &self,
        labels: &HashMap<String, String>,
        step: &Value,
    ) -> Result<Vec<(String, String)>, String> {
        let mut query = Vec::new();
        for pair in step["query"].as_array().unwrap() {
            let (name, value) = (pair[0].as_str().unwrap(), pair[1].as_str().unwrap());
            let value = if value == "<user>" {
                "alice".to_owned()
            } else if carries_id(name)
                && let Some(label) = labels.get(value)
            {
                self.learned
                    .get(label)
                    .cloned()
                    .ok_or_else(|| format!("`{name}` names {label}, never returned"))?
            } else {
                value.to_owned()
            };
            query.push((name.to_owned(), value));
        }
        let salt = "5a17";
        match step["auth"].as_str() {
            Some("apikey") => query.push(("apiKey".to_owned(), self.key.clone())),
            Some("token") => {
                let token = timbre_edge_crypto::md5_pair(self.key.as_bytes(), salt.as_bytes());
                query.push(("u".to_owned(), "alice".to_owned()));
                query.push(("t".to_owned(), hex_encode(token.as_bytes())));
                query.push(("s".to_owned(), salt.to_owned()));
            }
            Some("password") => {
                query.push(("u".to_owned(), "alice".to_owned()));
                query.push(("p".to_owned(), self.key.clone()));
            }
            _ => {}
        }
        Ok(query)
    }

    fn step(&mut self, labels: &HashMap<String, String>, step: &Value) -> Result<(), String> {
        let query = self.query(labels, step)?;
        let id = query
            .iter()
            .find(|(k, _)| k == "id")
            .map(|(_, v)| v.clone());
        let range = match step["range"].as_object() {
            None => None,
            Some(range) => {
                let total = id
                    .as_ref()
                    .and_then(|id| self.sizes.get(id))
                    .ok_or("range before a full response for the same id")?;
                Some(scaled_range(range, *total))
            }
        };
        let mut headers = Vec::new();
        if let Some(range) = range.as_deref() {
            headers.push(("range", range));
        }
        let pairs: Vec<(&str, &str)> = query
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let method = if step["method"] == "POST" {
            Method::Post
        } else {
            Method::Get
        };
        let path = step["path"].as_str().unwrap();
        let resp = self
            .stack
            .send_raw(method, path, &pairs, &headers, Vec::new());
        let ctype = resp.header("content-type").map_or_else(String::new, |v| {
            String::from_utf8_lossy(v)
                .split(';')
                .next()
                .unwrap_or("")
                .to_owned()
        });
        let status = resp.status;
        let body = drain_body(resp.body);
        if (path.contains("stream") || path.contains("download"))
            && status == 200
            && let Some(id) = id.as_ref()
        {
            self.sizes.entry(id.clone()).or_insert(body.len());
        }

        let want_status = step["status"].as_u64().unwrap();
        if u64::from(status) != want_status {
            return Err(format!("status {status}, recorded {want_status}"));
        }
        let want_ctype = step["ctype"].as_str().unwrap();
        if ctype != want_ctype {
            return Err(format!("content type {ctype}, recorded {want_ctype}"));
        }
        let seen = Seen::of(&ctype, &body);
        for (label, value) in seen.labels {
            self.learned.entry(label).or_insert(value);
        }
        // The recording stand answered "not available"; the module lists stations.
        let radio_listing = self.radio && path.starts_with("/rest/getInternetRadioStations");
        let want_code = step["code"].as_u64().filter(|_| !radio_listing);
        if radio_listing && !seen.shape.contains("internetRadioStations") {
            return Err("no internetRadioStations".to_owned());
        }
        if seen.code != want_code {
            return Err(format!(
                "error code {:?}, recorded {}",
                seen.code, step["code"]
            ));
        }
        let lost: Vec<&str> = step["shape"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .filter(|path| !seen.shape.contains(*path))
            .collect();
        if lost.is_empty() {
            Ok(())
        } else {
            Err(format!("fields the client saw are gone: {lost:?}"))
        }
    }
}

fn carries_id(name: &str) -> bool {
    name == "current" || name.ends_with("id") || name.ends_with("Id") || name.ends_with("IdToAdd")
}

/// Recorded ranges are parts per million of the stand's 90-second files; the
/// same share of the checked-in file keeps the client's access pattern.
fn scaled_range(range: &serde_json::Map<String, Value>, total: usize) -> String {
    let total = u64::try_from(total).unwrap();
    let at = |ppm: &Value| total * ppm.as_u64().unwrap() / 1_000_000;
    let start = at(&range["start_ppm"]);
    match &range["end_ppm"] {
        Value::Null => format!("bytes={start}-"),
        Value::String(last) if last == "last" => format!("bytes={start}-{}", total - 1),
        end => format!("bytes={start}-{}", at(end)),
    }
}

#[derive(Default)]
struct Seen {
    code: Option<u64>,
    shape: BTreeSet<String>,
    labels: Vec<(String, String)>,
}

impl Seen {
    fn of(ctype: &str, body: &[u8]) -> Self {
        let mut seen = Self::default();
        let text = String::from_utf8_lossy(body);
        if ctype == "application/json" {
            let root: Value = serde_json::from_str(&text).unwrap();
            let root = root["subsonic-response"].as_object().unwrap();
            seen.code = root.get("error").and_then(|e| e["code"].as_u64());
            for (key, value) in root {
                if !ENVELOPE.contains(&key.as_str()) {
                    seen.shape.insert(key.clone());
                    seen.json(key, value);
                }
            }
        } else if ctype == "application/xml" {
            seen.xml(&text);
        }
        seen
    }

    fn json(&mut self, path: &str, value: &Value) {
        match value {
            Value::Object(object) => {
                for (key, child) in object {
                    self.shape.insert(format!("{path}.{key}"));
                    self.json(&format!("{path}.{key}"), child);
                }
                let name = object.get("title").or_else(|| object.get("name"));
                self.label(
                    object.get("id").and_then(Value::as_str),
                    name.and_then(Value::as_str),
                    object.get("coverArt").and_then(Value::as_str),
                );
            }
            Value::Array(items) => {
                for item in items {
                    self.json(&format!("{path}[]"), item);
                }
            }
            _ => {}
        }
    }

    fn xml(&mut self, text: &str) {
        let mut stack: Vec<String> = Vec::new();
        let mut rest = text;
        while let Some(open) = rest.find('<') {
            let close = rest[open..].find('>').unwrap() + open;
            let tag = &rest[open + 1..close];
            rest = &rest[close + 1..];
            if tag.starts_with('?') {
                continue;
            }
            if let Some(name) = tag.strip_prefix('/') {
                assert_eq!(stack.pop().as_deref(), Some(name));
                continue;
            }
            let self_closing = tag.ends_with('/');
            let tag = tag.trim_end_matches('/');
            let (name, attrs) = tag.split_once(' ').unwrap_or((tag, ""));
            let attrs = parse_attrs(attrs);
            stack.push(name.to_owned());
            let path = stack[1..].join("/");
            if path == "error" {
                self.code = attrs.get("code").map(|c| c.parse().unwrap());
            } else if !path.is_empty() {
                self.shape.insert(path.clone());
                for key in attrs.keys() {
                    self.shape.insert(format!("{path}@{key}"));
                }
                let name = attrs.get("title").or_else(|| attrs.get("name"));
                self.label(
                    attrs.get("id").map(String::as_str),
                    name.map(String::as_str),
                    attrs.get("coverArt").map(String::as_str),
                );
            }
            if self_closing {
                stack.pop();
            }
        }
    }

    fn label(&mut self, id: Option<&str>, name: Option<&str>, cover: Option<&str>) {
        let (Some(id), Some(name)) = (id, name) else {
            return;
        };
        let kind = match id.as_bytes() {
            [a, b, b'-', ..] if a.is_ascii_lowercase() && b.is_ascii_lowercase() => &id[..2],
            _ => "x",
        };
        let base = format!("{kind}:{name}");
        if let Some(cover) = cover {
            self.labels
                .push((format!("cover:{base}"), cover.to_owned()));
        }
        self.labels.push((base, id.to_owned()));
    }
}

fn parse_attrs(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut rest = text.trim();
    while let Some(eq) = rest.find("=\"") {
        let key = rest[..eq].trim().to_owned();
        let after = &rest[eq + 2..];
        let end = after.find('"').unwrap();
        let value = after[..end]
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&");
        out.insert(key, value);
        rest = after[end + 1..].trim_start();
    }
    out
}
