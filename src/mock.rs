use std::cell::RefCell;
use std::future::Future;
use std::sync::{Arc, Mutex};

use plugin_toolkit::abi::{HttpRequest, HttpResponse};
use plugin_toolkit::serde::Serialize;
use plugin_toolkit::serde_json;
use url::Url;

thread_local! {
    static SERVERS: RefCell<Vec<Arc<Mutex<State>>>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn run<T>(fut: impl Future<Output = T>) -> T {
    let mut b = tokio::runtime::Builder::new_current_thread();
    b.enable_time();
    with_runtime(b, fut)
}

pub(crate) fn run_paused<T>(fut: impl Future<Output = T>) -> T {
    let mut b = tokio::runtime::Builder::new_current_thread();
    b.enable_time().start_paused(true);
    with_runtime(b, fut)
}

fn with_runtime<T>(mut b: tokio::runtime::Builder, fut: impl Future<Output = T>) -> T {
    plugin_toolkit::capsink::with_cap_sink(
        Box::new(|cap: &str, req: &str| {
            assert_eq!(cap, "http.request");
            let req: HttpRequest = serde_json::from_str(req).map_err(|e| e.to_string())?;
            let resp = dispatch(req)?;
            serde_json::to_string(&resp).map_err(|e| e.to_string())
        }),
        || b.build().unwrap().block_on(fut),
    )
}

fn dispatch(req: HttpRequest) -> Result<HttpResponse, String> {
    let url = Url::parse(&req.url).map_err(|e| e.to_string())?;
    let server = SERVERS.with(|s| {
        s.borrow()
            .iter()
            .find(|srv| Some(srv.lock().unwrap().host.as_str()) == url.host_str())
            .cloned()
    });
    let Some(server) = server else {
        return Err(format!("error sending request for url ({})", req.url));
    };
    let request = MockRequest {
        method: req.method,
        url,
        headers: req.headers,
        body: req.body,
        timeout_ms: req.timeout_ms,
    };
    let mut state = server.lock().unwrap();
    let hit = state
        .mocks
        .iter_mut()
        .find(|m| m.remaining != Some(0) && m.matchers.iter().all(|x| x.matches(&request)));
    let resp = match hit {
        Some(m) => {
            if let Some(n) = &mut m.remaining {
                *n -= 1;
            }
            HttpResponse {
                status: m.response.status,
                headers: Vec::new(),
                body: m.response.body.clone(),
            }
        }
        None => HttpResponse {
            status: 404,
            ..Default::default()
        },
    };
    state.received.push(request);
    drop(state);
    Ok(resp)
}

struct State {
    host: String,
    mocks: Vec<Mock>,
    received: Vec<MockRequest>,
}

#[derive(Clone)]
pub(crate) struct MockRequest {
    pub(crate) method: String,
    pub(crate) url: Url,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
    pub(crate) timeout_ms: Option<u64>,
}

pub(crate) struct MockServer(Arc<Mutex<State>>);

impl MockServer {
    pub(crate) fn start() -> Self {
        let state = SERVERS.with(|s| {
            let mut s = s.borrow_mut();
            let state = Arc::new(Mutex::new(State {
                host: format!("mock{}.test", s.len()),
                mocks: Vec::new(),
                received: Vec::new(),
            }));
            s.push(Arc::clone(&state));
            state
        });
        Self(state)
    }

    pub(crate) fn uri(&self) -> String {
        format!("http://{}", self.0.lock().unwrap().host)
    }

    pub(crate) fn received_requests(&self) -> Vec<MockRequest> {
        self.0.lock().unwrap().received.clone()
    }
}

pub(crate) enum Matcher {
    Method(String),
    Path(String),
    Query(String, String),
    Header(String, String),
}

impl Matcher {
    fn matches(&self, r: &MockRequest) -> bool {
        match self {
            Self::Method(m) => r.method.eq_ignore_ascii_case(m),
            Self::Path(p) => r.url.path() == p,
            Self::Query(k, v) => r.url.query_pairs().any(|(a, b)| a == *k && b == *v),
            Self::Header(k, v) => r
                .headers
                .iter()
                .any(|(a, b)| a.eq_ignore_ascii_case(k) && b == v),
        }
    }
}

pub(crate) mod matchers {
    use super::Matcher;

    pub(crate) fn method(m: &str) -> Matcher {
        Matcher::Method(m.into())
    }

    pub(crate) fn path(p: &str) -> Matcher {
        Matcher::Path(p.into())
    }

    pub(crate) fn query_param(k: &str, v: &str) -> Matcher {
        Matcher::Query(k.into(), v.into())
    }

    pub(crate) fn header(k: &str, v: &str) -> Matcher {
        Matcher::Header(k.into(), v.into())
    }
}

#[derive(Clone)]
pub(crate) struct ResponseTemplate {
    status: u16,
    body: Vec<u8>,
}

impl ResponseTemplate {
    pub(crate) fn new(status: u16) -> Self {
        Self {
            status,
            body: Vec::new(),
        }
    }

    pub(crate) fn set_body_json(mut self, json: impl Serialize) -> Self {
        self.body = serde_json::to_vec(&json).unwrap();
        self
    }

    pub(crate) fn set_body_string(mut self, s: impl Into<String>) -> Self {
        self.body = s.into().into_bytes();
        self
    }
}

pub(crate) struct Mock {
    matchers: Vec<Matcher>,
    response: ResponseTemplate,
    remaining: Option<usize>,
}

impl Mock {
    pub(crate) fn given(m: Matcher) -> MockBuilder {
        MockBuilder(vec![m])
    }

    pub(crate) fn up_to_n_times(mut self, n: usize) -> Self {
        self.remaining = Some(n);
        self
    }

    pub(crate) fn mount(self, server: &MockServer) {
        server.0.lock().unwrap().mocks.push(self);
    }
}

pub(crate) struct MockBuilder(Vec<Matcher>);

impl MockBuilder {
    pub(crate) fn and(mut self, m: Matcher) -> Self {
        self.0.push(m);
        self
    }

    pub(crate) fn respond_with(self, response: ResponseTemplate) -> Mock {
        Mock {
            matchers: self.0,
            response,
            remaining: None,
        }
    }
}

pub(crate) fn mylar(server: &MockServer) -> crate::api::Mylar {
    crate::api::Mylar::new(&server.uri(), "KEY", None)
}

pub(crate) fn mount_api(server: &MockServer, cmd: &str, body: impl Serialize + Send) {
    Mock::given(matchers::method("GET"))
        .and(matchers::path("/api"))
        .and(matchers::query_param("cmd", cmd))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server);
}
