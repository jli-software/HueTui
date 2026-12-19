//! Client for the local Hue API v2, HTTPS only.

use std::io::{BufRead, BufReader, Read};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rustls::RootCertStore;
use serde_json::{Value, json};
use ureq::{Agent, AgentBuilder};

use crate::config::Key;
use crate::model::{Change, Home, Target};
use crate::tls::{BridgeVerifier, hue_roots};

/// Everything the app needs from a bridge; also implemented by the demo.
pub trait Bridge: Send + Sync {
    fn home(&self) -> Result<Home>;
    fn change(&self, target: &Target, change: &Change) -> Result<(), SendError>;
    fn recall(&self, scene: &str) -> Result<(), SendError>;
    /// Deliver live updates until the connection ends.
    fn listen(&self, on_update: &mut dyn FnMut(Vec<Value>)) -> Result<()>;
}

#[derive(Debug)]
pub enum SendError {
    /// The bridge asks us to slow down.
    Busy,
    Failed(String),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => f.write_str("the bridge is busy"),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for SendError {}

pub struct HueBridge {
    base: String,
    key: Key,
    agent: Agent,
    stream_agent: Agent,
}

const CONNECT: Duration = Duration::from_secs(4);
const MAX_EVENT: u64 = 4 * 1024 * 1024;

fn agent(verifier: &Arc<BridgeVerifier>, read: Duration) -> Result<Agent> {
    Ok(AgentBuilder::new()
        .tls_config(verifier.client_config()?)
        .https_only(true)
        .redirects(0) // never carry the key elsewhere
        .timeout_connect(CONNECT)
        .timeout_read(read)
        .timeout_write(CONNECT)
        .user_agent("huetui")
        .build())
}

fn explain(error: ureq::Error) -> SendError {
    match error {
        ureq::Error::Status(429 | 503, _) => SendError::Busy,
        ureq::Error::Status(401 | 403, _) => SendError::Failed(
            "the bridge does not accept the key any more, run: huetui pair".into(),
        ),
        ureq::Error::Status(code, response) => {
            let detail = response
                .into_json::<Value>()
                .ok()
                .and_then(|v| v["errors"][0]["description"].as_str().map(str::to_owned))
                .unwrap_or_default();
            let detail: String = detail.chars().filter(|c| !c.is_control()).collect();
            SendError::Failed(format!("the bridge answered {code} {detail}"))
        }
        ureq::Error::Transport(t) => {
            let text = t.to_string();
            SendError::Failed(if text.contains("certificate") {
                format!("this is not your paired Hue Bridge, connection refused ({text})")
            } else {
                format!("cannot reach the bridge ({text})")
            })
        }
    }
}

impl HueBridge {
    pub fn connect(address: IpAddr, bridge_id: &str, key: Key) -> Result<Self> {
        Self::with_roots(SocketAddr::new(address, 443), bridge_id, key, hue_roots()?)
    }

    /// Like `connect`, with other trust anchors (for tests).
    pub fn with_roots(
        address: SocketAddr,
        bridge_id: &str,
        key: Key,
        roots: RootCertStore,
    ) -> Result<Self> {
        let verifier = BridgeVerifier::new(roots, Some(bridge_id));
        Ok(Self {
            base: format!("https://{address}"),
            key,
            agent: agent(&verifier, Duration::from_secs(8))?,
            // quiet for long stretches by design; a timeout just reconnects
            stream_agent: agent(&verifier, Duration::from_secs(300))?,
        })
    }

    fn put(&self, path: &str, body: Value) -> Result<(), SendError> {
        self.agent
            .put(&format!("{}/clip/v2/resource/{path}", self.base))
            .set("hue-application-key", self.key.expose())
            .send_json(body)
            .map(drop)
            .map_err(explain)
    }
}

impl Bridge for HueBridge {
    fn home(&self) -> Result<Home> {
        let answer: Value = self
            .agent
            .get(&format!("{}/clip/v2/resource", self.base))
            .set("hue-application-key", self.key.expose())
            .call()
            .map_err(explain)?
            .into_json()
            .context("the bridge sent an unreadable answer")?;
        let data = answer["data"].as_array();
        Ok(Home::parse(data.context("the bridge sent no data")?))
    }

    fn change(&self, target: &Target, change: &Change) -> Result<(), SendError> {
        let path = match target {
            Target::Light(id) => format!("light/{id}"),
            Target::Group(id) => format!("grouped_light/{id}"),
        };
        self.put(&path, change.body())
    }

    fn recall(&self, scene: &str) -> Result<(), SendError> {
        let body = json!({ "recall": { "action": "active" } });
        self.put(&format!("scene/{scene}"), body)
    }

    fn listen(&self, on_update: &mut dyn FnMut(Vec<Value>)) -> Result<()> {
        let response = self
            .stream_agent
            .get(&format!("{}/eventstream/clip/v2", self.base))
            .set("hue-application-key", self.key.expose())
            .set("accept", "text/event-stream")
            .call()
            .map_err(explain)?;
        let mut reader = BufReader::new(response.into_reader());
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = (&mut reader).take(MAX_EVENT).read_until(b'\n', &mut line)?;
            if read == 0 {
                return Ok(());
            }
            if read as u64 == MAX_EVENT {
                bail!("oversized event");
            }
            let Some(data) = line.strip_prefix(b"data:") else {
                continue;
            };
            let Ok(events) = serde_json::from_slice::<Vec<Value>>(data) else {
                continue;
            };
            on_update(flatten(events));
        }
    }
}

/// Unpack event envelopes. Added or deleted things are marked by a
/// placeholder that forces a reload.
fn flatten(events: Vec<Value>) -> Vec<Value> {
    let mut resources = Vec::new();
    for mut event in events {
        if event["type"] == "update" {
            if let Value::Array(data) = event["data"].take() {
                resources.extend(data);
            }
        } else {
            resources.push(json!({ "type": "room" }));
        }
    }
    resources
}

/// Talks to a bridge we have no key for yet.
pub struct Pairing {
    base: String,
    agent: Agent,
    verifier: Arc<BridgeVerifier>,
}

impl Pairing {
    pub fn new(address: IpAddr, expected_id: Option<&str>) -> Result<Self> {
        Self::with_roots(SocketAddr::new(address, 443), expected_id, hue_roots()?)
    }

    pub fn with_roots(
        address: SocketAddr,
        expected_id: Option<&str>,
        roots: RootCertStore,
    ) -> Result<Self> {
        let verifier = BridgeVerifier::new(roots, expected_id);
        Ok(Self {
            base: format!("https://{address}"),
            agent: agent(&verifier, Duration::from_secs(8))?,
            verifier,
        })
    }

    /// Check the certificate and return the bridge ID it proves.
    pub fn identify(&self) -> Result<String> {
        self.agent
            .get(&format!("{}/api/0/config", self.base))
            .call()
            .map_err(explain)?;
        self.verifier.seen_id().context("no certificate seen")
    }

    /// Ask for a key. `None` while the button has not been pressed.
    pub fn request_key(&self) -> Result<Option<Key>> {
        // shown in the Hue app's list of connected apps; 19 characters allowed
        let host = gethostname::gethostname();
        let host = host.to_string_lossy();
        let host = host.split('.').next().unwrap_or_default().chars();
        let host: String = host
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(19)
            .collect();
        let host = if host.is_empty() { "computer" } else { &host };
        let answer: Value = self
            .agent
            .post(&format!("{}/api", self.base))
            .send_json(json!({ "devicetype": format!("huetui#{host}") }))
            .map_err(explain)?
            .into_json()
            .map_err(|_| anyhow!("the bridge sent an unreadable answer"))?;
        if let Some(key) = answer[0]["success"]["username"].as_str() {
            return Key::new(key).map(Some);
        }
        match answer[0]["error"]["type"].as_u64() {
            Some(101) => Ok(None),
            code => bail!("the bridge refused to pair (error {})", code.unwrap_or(0)),
        }
    }
}
