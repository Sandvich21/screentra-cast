//! A small `reqwest`-shaped client over the package's declared `network_egress` channels, so the core's traffic
//! code runs here almost unchanged.
//!
//! * `Client::get/post(url)…send()` does no I/O: it looks the request up in `channels.json` (the same table the
//!   manifest's channels are generated from), turns the variable URL parts into channel parameters and queues
//!   the request.
//! * [`block_on`] drives the traffic future.  Whenever it is stuck, every queued request is sent to the host in
//!   one `fetch` (a `{"batch": [...]}` when there are several), so `join_all` / `buffer_unordered` keep their
//!   concurrency: the server runs a batch with up to 16 requests in flight, as the core did.
//! * Channels deliver raw bytes (`deliver: "raw"`), so gzip, KML, odd content types and the core's own JSON
//!   parsing all behave as before.  A non-2xx upstream answer becomes a response with a non-success status.

use serde_json::{json, Map, Value};
use std::cell::{Cell, RefCell};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

/// Largest number of requests in one host `fetch` (the server's `MAX_FETCH_BATCH`).
pub const MAX_BATCH: usize = 64;

#[derive(Debug, Clone)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusCode(u16);

impl StatusCode {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.0)
    }
    pub fn as_u16(&self) -> u16 {
        self.0
    }
}

impl fmt::Display for StatusCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    status: u16,
    content_type: Option<String>,
    body: Vec<u8>,
}

impl Response {
    pub fn status(&self) -> StatusCode {
        StatusCode(self.status)
    }
    pub fn content_type(&self) -> Option<&str> {
        self.content_type.as_deref()
    }
    pub fn content_length(&self) -> Option<u64> {
        Some(self.body.len() as u64)
    }
    pub fn bytes(self) -> Vec<u8> {
        self.body
    }
    pub fn bytes_stream(self) -> futures_util::stream::Iter<std::vec::IntoIter<Result<Vec<u8>, Error>>> {
        futures_util::stream::iter(vec![Ok(self.body)])
    }
}

// ---- the channel table ------------------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Deserialize)]
struct ChannelDef {
    name: String,
    url: String,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    secret: Option<SecretDef>,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct SecretDef {
    #[serde(rename = "as")]
    placement: String,
}

thread_local! {
    static TABLE: Vec<ChannelDef> = serde_json::from_str(include_str!("channels.json")).expect("channels.json");
    static PENDING: RefCell<Vec<(Value, Rc<RefCell<Slot>>)>> = const { RefCell::new(Vec::new()) };
    static SECRET_MISSING: Cell<bool> = const { Cell::new(false) };
}

/// Whether any request since the last call was refused because its secret slot is not configured.
pub fn take_secret_missing() -> bool {
    SECRET_MISSING.with(|c| c.replace(false))
}

fn split_query(url: &str) -> (&str, Vec<(String, String)>) {
    match url.split_once('?') {
        Some((base, q)) => (
            base,
            q.split('&')
                .filter(|p| !p.is_empty())
                .map(|p| match p.split_once('=') {
                    Some((k, v)) => (k.to_string(), v.to_string()),
                    None => (p.to_string(), String::new()),
                })
                .collect(),
        ),
        None => (url, Vec::new()),
    }
}

fn placeholder(s: &str) -> Option<&str> {
    s.strip_prefix('{').and_then(|s| s.strip_suffix('}'))
}

/// Match `actual` against a template path where `{name}` stands for one or more characters other than '/'.
fn match_path(template: &str, actual: &str, out: &mut Map<String, Value>) -> bool {
    let (mut t, mut a) = (template, actual);
    loop {
        match t.find('{') {
            None => return t == a,
            Some(open) => {
                if !a.starts_with(&t[..open]) {
                    return false;
                }
                a = &a[open..];
                let close = t[open..].find('}').map(|c| c + open).expect("validated template");
                let name = &t[open + 1..close];
                t = &t[close + 1..];
                let stop = t.find('{').map(|i| &t[..i]).unwrap_or(t);
                let end = if stop.is_empty() { a.len() } else { match a.find(stop) { Some(i) => i, None => return false } };
                let value = &a[..end];
                if value.is_empty() || value.contains('/') {
                    return false;
                }
                out.insert(name.to_string(), Value::String(value.to_string()));
                a = &a[end..];
            }
        }
    }
}

/// The channel and parameters for a request, or `None` when the package declares no such request.
pub fn route(method: &str, url: &str, extra_query: &[(String, String)], body: Option<&Value>) -> Option<(String, Value)> {
    let (base, mut pairs) = split_query(url);
    pairs.extend(extra_query.iter().cloned());
    TABLE.with(|table| {
        'next: for def in table {
            if def.method.as_deref().unwrap_or("GET") != method || def.body.as_ref() != body {
                continue;
            }
            let (tbase, tpairs) = split_query(&def.url);
            let mut params = Map::new();
            if !match_path(tbase, base, &mut params) {
                continue;
            }
            // The secret's query parameter is added by the server, never by the provider.
            let secret_key = def.secret.as_ref().and_then(|s| s.placement.strip_prefix("query:"));
            let mut req: Vec<&(String, String)> = pairs.iter().filter(|(k, _)| Some(k.as_str()) != secret_key).collect();
            if req.len() != tpairs.len() {
                continue;
            }
            for (tk, tv) in &tpairs {
                let Some(i) = req.iter().position(|(k, _)| k == tk) else { continue 'next };
                let (_, v) = req.remove(i);
                match placeholder(tv) {
                    Some(name) => {
                        if v.is_empty() {
                            continue 'next;
                        }
                        params.insert(name.to_string(), Value::String(v.clone()));
                    }
                    None if tv == v => {}
                    None => continue 'next,
                }
            }
            return Some((def.name.clone(), Value::Object(params)));
        }
        None
    })
}

// ---- the client ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Client;

impl Client {
    pub fn new() -> Client {
        Client
    }
    pub fn get(&self, url: impl AsRef<str>) -> RequestBuilder {
        RequestBuilder { method: "GET", url: url.as_ref().to_string(), query: Vec::new(), body: None }
    }
    pub fn post(&self, url: impl AsRef<str>) -> RequestBuilder {
        RequestBuilder { method: "POST", url: url.as_ref().to_string(), query: Vec::new(), body: None }
    }
}

pub struct RequestBuilder {
    method: &'static str,
    url: String,
    query: Vec<(String, String)>,
    body: Option<Value>,
}

impl RequestBuilder {
    pub fn query<K: AsRef<str>, V: AsRef<str>>(mut self, pairs: &[(K, V)]) -> RequestBuilder {
        self.query.extend(pairs.iter().map(|(k, v)| (k.as_ref().to_string(), v.as_ref().to_string())));
        self
    }
    pub fn json<T: serde::Serialize + ?Sized>(mut self, body: &T) -> RequestBuilder {
        self.body = serde_json::to_value(body).ok();
        self
    }
    /// Credentials live in the server's secret store (the channel's `basic` slot); the provider never sees them.
    pub fn basic_auth<U, P>(self, _username: U, _password: Option<P>) -> RequestBuilder {
        self
    }
    pub fn send(self) -> Send {
        let routed = route(self.method, &self.url, &self.query, self.body.as_ref());
        Send { request: routed.map(|(channel, params)| json!({ "channel": channel, "params": params })), slot: None }
    }
}

#[derive(Default)]
struct Slot {
    result: Option<Result<Response, Error>>,
    waker: Option<Waker>,
}

pub struct Send {
    request: Option<Value>,
    slot: Option<Rc<RefCell<Slot>>>,
}

impl Future for Send {
    type Output = Result<Response, Error>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Some(slot) = &self.slot {
            let mut s = slot.borrow_mut();
            if let Some(r) = s.result.take() {
                return Poll::Ready(r);
            }
            s.waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let Some(request) = self.request.take() else {
            return Poll::Ready(Err(Error("the add-on declares no channel for this request".into())));
        };
        let slot = Rc::new(RefCell::new(Slot { result: None, waker: Some(cx.waker().clone()) }));
        PENDING.with(|p| p.borrow_mut().push((request, slot.clone())));
        self.slot = Some(slot);
        Poll::Pending
    }
}

/// What [`block_on`] needs from the host: one `fetch` call (a single request or a `{"batch": [...]}`).
pub trait Fetch {
    fn fetch_json(&mut self, request: &Value) -> Option<Value>;
}

/// Turn one host answer (`{ok, status, payload{content_type, base64}, stale}` / `{ok:false, error}`) into a
/// response.
pub fn answer_to_response(answer: Option<&Value>) -> Result<Response, Error> {
    use base64::Engine as _;
    let Some(answer) = answer else { return Err(Error("no answer from the host".into())) };
    if answer.get("ok") != Some(&Value::Bool(true)) {
        let code = answer.get("error").and_then(Value::as_str).unwrap_or("failed");
        return match code {
            // The upstream answered, with a non-2xx status (the server does not say which).
            "upstream_status" => Ok(Response { status: 502, content_type: None, body: Vec::new() }),
            "secret_missing" => {
                SECRET_MISSING.with(|c| c.set(true));
                Err(Error(code.into()))
            }
            _ => Err(Error(code.into())),
        };
    }
    // The core kept no upstream cache: an old copy served because the upstream failed counts as a failure.
    if answer.get("stale") == Some(&Value::Bool(true)) {
        return Err(Error("upstream_unavailable".into()));
    }
    let payload = answer.get("payload").ok_or_else(|| Error("bad_answer".into()))?;
    let body = payload
        .get("base64")
        .and_then(Value::as_str)
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
        .ok_or_else(|| Error("bad_answer".into()))?;
    let content_type = payload.get("content_type").and_then(Value::as_str).map(str::to_string);
    Ok(Response { status: 200, content_type, body })
}

/// Run `future` to completion, sending its queued requests to `host` whenever it cannot make progress.
pub fn block_on<H: Fetch, F: Future>(host: &mut H, future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    loop {
        if let Poll::Ready(out) = future.as_mut().poll(&mut cx) {
            return out;
        }
        let queued = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
        if queued.is_empty() {
            // Nothing to wait for: cannot happen with this client (every pending future has a queued request).
            panic!("traffic future stalled");
        }
        for chunk in queued.chunks(MAX_BATCH) {
            let answers: Vec<Result<Response, Error>> = if chunk.len() == 1 {
                vec![answer_to_response(host.fetch_json(&chunk[0].0).as_ref())]
            } else {
                let batch = json!({ "batch": chunk.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>() });
                let answer = host.fetch_json(&batch);
                let results = answer.as_ref().and_then(|a| a.get("results")).and_then(Value::as_array);
                (0..chunk.len())
                    .map(|i| match results {
                        Some(r) => answer_to_response(r.get(i)),
                        // The whole batch was refused (e.g. the fetch limit): every request fails the same way.
                        None => answer_to_response(answer.as_ref()),
                    })
                    .collect()
            };
            for ((_, slot), result) in chunk.iter().zip(answers) {
                let mut s = slot.borrow_mut();
                s.result = Some(result);
                if let Some(w) = s.waker.take() {
                    w.wake();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_core_request_shape_routes_to_its_channel() {
        let r = |m: &str, u: &str, q: &[(&str, &str)], b: Option<Value>| {
            let q: Vec<(String, String)> = q.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            route(m, u, &q, b.as_ref())
        };
        assert_eq!(r("GET", "https://www.511pa.com/map/mapIcons/ActiveRoadwork", &[], None), Some(("pa511_icons".into(), json!({"layer": "ActiveRoadwork"}))));
        assert_eq!(
            r("GET", "https://www.511pa.com/tooltip/SpecialEvents/abc-1?lang=en", &[], None),
            Some(("pa511_tooltip".into(), json!({"layer": "SpecialEvents", "id": "abc-1"})))
        );
        assert_eq!(r("GET", "https://511ny.org/api/getevents", &[("key", "k"), ("format", "json")], None), Some(("ny511".into(), json!({}))));
        assert_eq!(
            r("GET", "https://services.arcgis.com/wjcPoefzjpzCgffS/ArcGIS/rest/services/Manitoba_511/FeatureServer/2/query", &[("where", "1=1"), ("outFields", "*"), ("returnGeometry", "true"), ("f", "json")], None),
            Some(("mb511".into(), json!({"layer": "2"})))
        );
        let body = json!({"draw": 1, "start": 0, "length": 1000, "search": {"value": "", "regex": false}, "order": [{"column": 1, "dir": "asc"}], "columns": []});
        assert_eq!(r("POST", "https://511nl.ca/List/GetData/traffic", &[], Some(body.clone())), Some(("nl511_list".into(), json!({}))));
        assert_eq!(r("GET", "https://511nl.ca/List/GetData/traffic", &[], None), None, "method must match");
        assert_eq!(r("POST", "https://511nl.ca/List/GetData/traffic", &[], Some(json!({"draw": 2}))), None, "body must match");
        assert_eq!(
            r("GET", "https://drivenwt.ca/Dynamic/jsonData0-0bc1.txt", &[], None),
            Some(("nwt_data".into(), json!({"file": "jsonData0-0bc1.txt"})))
        );
        assert_eq!(r("GET", "https://drivenwt.ca/Dynamic/a/b.txt", &[], None), None, "a parameter never spans '/'");
        assert_eq!(r("GET", "https://ctroads.org/List/GetData/traffic", &[("query", "{\"a\":1}"), ("lang", "en-US")], None), Some(("ct_list".into(), json!({"query": "{\"a\":1}"}))));
        assert_eq!(r("GET", "https://data.austintexas.gov/api/views/d9mm-cjw9/files/c5948bed-8e0a-4757-aee6-76f99589638b?filename=wzdx_atx.geojson", &[], None).unwrap().0, "wzdx_atx");
        assert_eq!(r("GET", "https://api.dx.ne-compass.com/wzdx-latest/", &[], None).unwrap().0, "wzdx_nne");
        assert_eq!(r("GET", "https://eventsdata.dot.pa.gov/liveEvents", &[], None).unwrap().0, "penndot_rcrs");
        assert_eq!(r("GET", "https://evil.example.com/x", &[], None), None);
        assert_eq!(r("GET", "https://wv511.org/wsvc/gmap.asmx/buildEventsKMLc", &[("nocache", "2")], None), None, "literal query values must match");
    }

    #[test]
    fn host_answers_become_responses() {
        let ok = answer_to_response(Some(&json!({"ok": true, "status": 200, "payload": {"content_type": "text/xml", "base64": "PGE+"}, "stale": false}))).unwrap();
        assert!(ok.status().is_success());
        assert_eq!(ok.content_type(), Some("text/xml"));
        assert_eq!(ok.bytes(), b"<a>".to_vec());
        let status = answer_to_response(Some(&json!({"ok": false, "error": "upstream_status"}))).unwrap();
        assert!(!status.status().is_success());
        assert!(answer_to_response(Some(&json!({"ok": true, "payload": {"base64": "PGE+"}, "stale": true}))).is_err());
        assert!(answer_to_response(Some(&json!({"ok": false, "error": "timeout"}))).is_err());
        assert!(!take_secret_missing());
        assert!(answer_to_response(Some(&json!({"ok": false, "error": "secret_missing"}))).is_err());
        assert!(take_secret_missing());
        assert!(!take_secret_missing());
        assert!(answer_to_response(None).is_err());
    }
}
