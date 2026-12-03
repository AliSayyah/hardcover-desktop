//! Minimal blocking HTTP seam. Production uses ureq; tests plug in a fake.

use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use crate::{Error, Result, USER_AGENT};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Method {
    Get,
    Post,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum RequestBody {
    None,
    Json(Vec<u8>),
    Form(Vec<(String, String)>),
}

/// A request. `Debug` is deliberately not derived: headers carry bearer tokens
/// and form bodies carry OAuth codes and refresh tokens.
#[derive(Clone)]
pub(crate) struct HttpRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: RequestBody,
    pub timeout: Duration,
    pub max_response_bytes: u64,
}

impl HttpRequest {
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: RequestBody::None,
            timeout: Duration::from_secs(35),
            max_response_bytes: 32 * 1024 * 1024,
        }
    }

    pub fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    pub fn json(mut self, body: &serde_json::Value) -> Self {
        self.body = RequestBody::Json(serde_json::to_vec(body).expect("serializing a Value"));
        self
    }

    pub fn form(mut self, fields: &[(&str, &str)]) -> Self {
        self.body = RequestBody::Form(
            fields
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        );
        self
    }

    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }

    pub fn max_response_bytes(mut self, n: u64) -> Self {
        self.max_response_bytes = n;
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HttpResponse {
    pub status: u16,
    /// Header names are lower-cased.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub(crate) trait HttpTransport: Send + Sync + 'static {
    /// Sends the request. Non-2xx statuses are returned as `Ok`; only transport
    /// failures are `Err`.
    fn send(&self, req: HttpRequest) -> Result<HttpResponse>;

    /// Opens a connection to `url`'s host for the requests that follow, if
    /// none is likely to be open. Blocks until it is; never fails.
    fn warm_up(&self, _url: &str) {}
}

/// How long an idle connection is kept for its next request.
///
/// From Iran a new connection to Hardcover costs about 1.1 s of TLS
/// handshake, against about 0.35 s for the request itself, so a request
/// after a pause took 1.5 s with ureq's default of 15 s. Hardcover closes an
/// idle connection after between 2 and 3 minutes (probed 2026-12-03), and
/// closes it cleanly, which ureq checks for before reusing one.
pub(crate) const MAX_IDLE: Duration = Duration::from_secs(90);

/// A connection used this recently is taken to be open still: no warm-up.
const WARM_FOR: Duration = Duration::from_secs(60);

/// Idle connections kept per host: one for each of the app's I/O threads.
const IDLE_PER_HOST: usize = 4;

/// A wall-clock gap this much longer than the monotonic one means the
/// computer slept between two requests.
const SLEPT: Duration = Duration::from_secs(5);

pub(crate) struct UreqTransport {
    pool: Mutex<Pool>,
}

/// The agent (its connection pool) and when it was last used.
struct Pool {
    agent: ureq::Agent,
    used: Option<(Instant, SystemTime)>,
}

impl Pool {
    /// The agent to send with now, after dropping every pooled connection
    /// that may have died unseen.
    ///
    /// ureq ages connections on the monotonic clock, which stops while the
    /// computer sleeps, so after a suspend a connection the network (or
    /// Hardcover) dropped long ago would look fresh, and a write sent on it
    /// would hang until its timeout and end "may have been saved". So the
    /// pool is started again after a sleep, after `MAX_IDLE` of wall-clock
    /// time, or when the wall clock went back.
    fn agent(&mut self, now: (Instant, SystemTime)) -> ureq::Agent {
        if self.used.is_some_and(|used| outlived(used, now)) {
            self.agent = new_agent();
        }
        self.used = Some(now);
        self.agent.clone()
    }
}

/// Whether connections last used at `used` may have died unseen by `now`
/// (see [`Pool::agent`]).
fn outlived(used: (Instant, SystemTime), now: (Instant, SystemTime)) -> bool {
    let mono_gap = now.0.saturating_duration_since(used.0);
    match now.1.duration_since(used.1) {
        Ok(wall_gap) => wall_gap >= MAX_IDLE || wall_gap > mono_gap + SLEPT,
        Err(_) => true,
    }
}

fn new_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .https_only(true)
        .user_agent(USER_AGENT)
        // A hung lookup then fails as unsent, not as a write whose
        // outcome is unknown (see `map_ureq_error`).
        .timeout_resolve(Some(Duration::from_secs(10)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .max_idle_age(MAX_IDLE)
        .max_idle_connections_per_host(IDLE_PER_HOST)
        .build();
    ureq::Agent::new_with_config(config)
}

impl UreqTransport {
    pub fn new() -> Self {
        Self {
            pool: Mutex::new(Pool {
                agent: new_agent(),
                used: None,
            }),
        }
    }
}

impl HttpTransport for UreqTransport {
    /// A `HEAD` request: Hardcover's auth layer answers it with an empty 400,
    /// keeping the connection. Without a token it runs nothing and costs the
    /// account no rate limit (checked 2026-12-03 against the daily count).
    fn warm_up(&self, url: &str) {
        let agent = {
            let mut pool = self
                .pool
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = (Instant::now(), SystemTime::now());
            if pool.used.is_some_and(|used| {
                !outlived(used, now) && now.0.saturating_duration_since(used.0) < WARM_FOR
            }) {
                return;
            }
            pool.agent(now)
        };
        let response = agent
            .head(url)
            .config()
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .call();
        if let Ok(mut response) = response {
            // Read to the end, so the connection goes back to the pool.
            let _ = response.body_mut().read_to_vec();
        }
    }

    fn send(&self, req: HttpRequest) -> Result<HttpResponse> {
        let agent = self
            .pool
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .agent((Instant::now(), SystemTime::now()));
        let result = match req.method {
            Method::Get => {
                let mut b = agent.get(&req.url);
                for (k, v) in &req.headers {
                    b = b.header(*k, v.as_str());
                }
                b.config().timeout_global(Some(req.timeout)).build().call()
            }
            Method::Post => {
                let mut b = agent.post(&req.url);
                for (k, v) in &req.headers {
                    b = b.header(*k, v.as_str());
                }
                let b = b.config().timeout_global(Some(req.timeout)).build();
                match &req.body {
                    RequestBody::None => b.send_empty(),
                    RequestBody::Json(bytes) => b
                        .header("content-type", "application/json")
                        .send(bytes.as_slice()),
                    RequestBody::Form(fields) => {
                        b.send_form(fields.iter().map(|(k, v)| (k.as_str(), v.as_str())))
                    }
                }
            }
        };
        let mut resp = result.map_err(map_ureq_error)?;
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                v.to_str()
                    .ok()
                    .map(|v| (k.as_str().to_ascii_lowercase(), v.to_owned()))
            })
            .collect();
        let body = resp
            .body_mut()
            .with_config()
            .limit(req.max_response_bytes)
            .read_to_vec()
            .map_err(map_ureq_error)?;
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

fn map_ureq_error(e: ureq::Error) -> Error {
    match e {
        // Nothing was sent: a definite failure, even for a write.
        ureq::Error::Timeout(phase @ (ureq::Timeout::Resolve | ureq::Timeout::Connect)) => {
            Error::Network(format!("could not connect ({phase})"))
        }
        // Possibly after the request went out (ureq reports the global
        // timeout without its phase): a write's outcome is unknown.
        ureq::Error::Timeout(_) => Error::Timeout,
        ureq::Error::BodyExceedsLimit(n) => {
            Error::Network(format!("response larger than {n} bytes"))
        }
        // ureq error messages contain URLs at most, never headers.
        other => Error::Network(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_outlive_a_pause_but_not_a_sleep() {
        let mono = Instant::now();
        let wall = SystemTime::now();
        let after = |mono_secs: u64, wall_secs: u64| {
            (
                mono + Duration::from_secs(mono_secs),
                wall + Duration::from_secs(wall_secs),
            )
        };
        assert!(!outlived((mono, wall), after(0, 0)));
        assert!(
            !outlived((mono, wall), after(60, 60)),
            "a minute's pause keeps them"
        );
        assert!(
            !outlived((mono, wall), after(60, 63)),
            "clock jitter keeps them"
        );
        assert!(outlived((mono, wall), after(90, 90)), "MAX_IDLE ends them");
        assert!(outlived((mono, wall), after(10, 40)), "a sleep ends them");
        assert!(
            outlived((mono, wall), (mono, wall - Duration::from_secs(1))),
            "the clock went back"
        );
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! Scripted transport for tests.

    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;

    /// A recorded request (owned copy, bodies decoded for assertions).
    #[derive(Debug, Clone)]
    pub struct Recorded {
        pub method: Method,
        pub url: String,
        pub headers: Vec<(&'static str, String)>,
        pub json: Option<serde_json::Value>,
        pub form: Option<Vec<(String, String)>>,
    }

    impl Recorded {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }
        pub fn form_value(&self, name: &str) -> Option<&str> {
            self.form
                .as_ref()?
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        }
    }

    /// Runs as a request arrives, before its response is taken.
    type Hook = Box<dyn Fn(&Recorded) + Send + Sync>;

    #[derive(Default)]
    pub struct FakeTransport {
        responses: Mutex<VecDeque<Result<HttpResponse>>>,
        pub requests: Mutex<Vec<Recorded>>,
        hook: Mutex<Option<Hook>>,
    }

    impl FakeTransport {
        pub fn new() -> Self {
            Self::default()
        }
        pub fn push(&self, status: u16, body: &str) -> &Self {
            self.push_with_headers(status, &[], body)
        }
        pub fn push_with_headers(
            &self,
            status: u16,
            headers: &[(&str, &str)],
            body: &str,
        ) -> &Self {
            self.responses.lock().unwrap().push_back(Ok(HttpResponse {
                status,
                headers: headers
                    .iter()
                    .map(|(k, v)| (k.to_ascii_lowercase(), (*v).to_owned()))
                    .collect(),
                body: body.as_bytes().to_vec(),
            }));
            self
        }
        pub fn push_bytes(&self, status: u16, body: &[u8]) -> &Self {
            self.responses.lock().unwrap().push_back(Ok(HttpResponse {
                status,
                headers: Vec::new(),
                body: body.to_vec(),
            }));
            self
        }
        pub fn push_err(&self, e: Error) -> &Self {
            self.responses.lock().unwrap().push_back(Err(e));
            self
        }
        pub fn requests(&self) -> Vec<Recorded> {
            self.requests.lock().unwrap().clone()
        }
        pub fn remaining(&self) -> usize {
            self.responses.lock().unwrap().len()
        }
        /// Calls `hook` with every later request as it arrives, e.g. to act
        /// as another process would while the request is in flight.
        pub fn on_request(&self, hook: impl Fn(&Recorded) + Send + Sync + 'static) {
            *self.hook.lock().unwrap() = Some(Box::new(hook));
        }
    }

    impl HttpTransport for FakeTransport {
        fn send(&self, req: HttpRequest) -> Result<HttpResponse> {
            let (json, form) = match &req.body {
                RequestBody::None => (None, None),
                RequestBody::Json(b) => (Some(serde_json::from_slice(b).unwrap()), None),
                RequestBody::Form(f) => (None, Some(f.clone())),
            };
            let recorded = Recorded {
                method: req.method,
                url: req.url.clone(),
                headers: req.headers.clone(),
                json,
                form,
            };
            if let Some(hook) = &*self.hook.lock().unwrap() {
                hook(&recorded);
            }
            self.requests.lock().unwrap().push(recorded);
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| panic!("FakeTransport: no response scripted for {}", req.url))
        }
    }

    impl HttpTransport for std::sync::Arc<FakeTransport> {
        fn send(&self, req: HttpRequest) -> Result<HttpResponse> {
            (**self).send(req)
        }
    }
}
