//! Runs the real client against a small HTTPS server that plays the bridge.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use huetui::config::Key;
use huetui::demo::resources;
use huetui::hue::{Bridge, HueBridge, Pairing};
use huetui::model::{Change, Home, Target};
use huetui::tls::{hue_roots, provider};
use huetui::worker::{Job, Worker};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};

const ID: &str = "00178800000000aa";
const KEY: &str = "test-key-not-real";

type Log = Arc<Mutex<Vec<(String, Value)>>>;

struct Fake {
    address: SocketAddr,
    roots: RootCertStore,
    log: Log,
}

fn certificates(
    id: &str,
) -> (
    RootCertStore,
    CertificateDer<'static>,
    PrivateKeyDer<'static>,
) {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca, ca_key);
    let key = KeyPair::generate().unwrap();
    let mut leaf = CertificateParams::default(); // no hostname, like a real bridge
    leaf.distinguished_name.push(DnType::CommonName, id);
    let leaf = leaf.signed_by(&key, &issuer).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(ca_cert.der().clone()).unwrap();
    let key = PrivatePkcs8KeyDer::from(key.serialize_der()).into();
    (roots, leaf.der().clone(), key)
}

fn answer(method: &str, path: &str, key: &str, presses: &Mutex<u32>) -> (u16, String) {
    if path == "/api/0/config" {
        return (200, "{}".into());
    }
    if path == "/api" {
        let mut tries = presses.lock().unwrap();
        *tries += 1;
        let body = if *tries == 1 {
            json!([{ "error": { "type": 101 } }])
        } else {
            json!([{ "success": { "username": KEY } }])
        };
        return (200, body.to_string());
    }
    if key != KEY {
        return (403, "{}".into());
    }
    if path.starts_with("/eventstream") {
        let event = json!([{ "type": "update", "data": [
            { "type": "light", "id": "light-4", "on": { "on": true } }
        ] }]);
        return (200, format!(": hi\n\nid: 1:0\ndata: {event}\n\n"));
    }
    if method == "GET" {
        return (
            200,
            json!({ "errors": [], "data": resources() }).to_string(),
        );
    }
    (200, r#"{"errors":[],"data":[]}"#.into())
}

fn fake() -> Fake {
    let (roots, cert, key) = certificates(ID);
    let config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let log: Log = Arc::default();
    let writer = log.clone();
    let presses = Arc::new(Mutex::new(0));
    std::thread::spawn(move || {
        for tcp in listener.incoming().flatten() {
            let (config, log, presses) = (config.clone(), writer.clone(), presses.clone());
            std::thread::spawn(move || {
                let tls = rustls::ServerConnection::new(config).unwrap();
                let mut stream = BufReader::new(rustls::StreamOwned::new(tls, tcp));
                let mut line = String::new();
                if stream.read_line(&mut line).is_err() {
                    return; // client refused our certificate
                }
                let mut words = line.split_whitespace().map(str::to_owned);
                let (Some(method), Some(path)) = (words.next(), words.next()) else {
                    return;
                };
                let (mut length, mut key) = (0, String::new());
                loop {
                    let mut header = String::new();
                    stream.read_line(&mut header).unwrap();
                    let Some((name, value)) = header.trim().split_once(": ") else {
                        break;
                    };
                    match name.to_lowercase().as_str() {
                        "content-length" => length = value.parse().unwrap(),
                        "hue-application-key" => key = value.to_owned(),
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                stream.read_exact(&mut body).unwrap();
                let (status, reply) = answer(&method, &path, &key, &presses);
                let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
                log.lock().unwrap().push((format!("{method} {path}"), body));
                let stream = stream.get_mut();
                let head = format!("HTTP/1.1 {status} X\r\nconnection: close\r\ncontent-length: ");
                write!(stream, "{head}{}\r\n\r\n{reply}", reply.len()).unwrap();
                stream.conn.send_close_notify();
                let _ = stream.flush();
            });
        }
    });
    Fake {
        address,
        roots,
        log,
    }
}

fn connect(fake: &Fake, id: &str, key: &str, roots: RootCertStore) -> HueBridge {
    HueBridge::with_roots(fake.address, id, Key::new(key).unwrap(), roots).unwrap()
}

#[test]
fn pairs_reads_and_switches() {
    let fake = fake();
    let pairing = Pairing::with_roots(fake.address, None, fake.roots.clone()).unwrap();
    assert_eq!(pairing.identify().unwrap(), ID);
    assert!(pairing.request_key().unwrap().is_none());
    let key = pairing.request_key().unwrap().unwrap();
    assert_eq!(key.expose(), KEY);

    let bridge = connect(&fake, ID, KEY, fake.roots.clone());
    let home = bridge.home().unwrap();
    assert_eq!((home.groups.len(), home.lights.len()), (5, 8));
    let (target, ..) = home.find("kitchen").unwrap();
    let change = Change {
        brightness: Some(40.0),
        ..Change::on(true)
    };
    bridge.change(&target, &change).unwrap();
    let log = fake.log.lock().unwrap();
    let (request, body) = log.last().unwrap();
    assert_eq!(
        request,
        "PUT /clip/v2/resource/grouped_light/room-1-service"
    );
    let want = json!({ "on": { "on": true }, "dimming": { "brightness": 40.0 } });
    assert_eq!(*body, want);
}

#[test]
fn refuses_strangers() {
    let fake = fake();
    // right authority, wrong bridge
    let other = connect(&fake, "00178800000000bb", KEY, fake.roots.clone());
    let error = other.home().unwrap_err().to_string();
    assert!(error.contains("not your paired"), "{error}");
    // not signed by Signify
    let real = connect(&fake, ID, KEY, hue_roots().unwrap());
    let error = real.home().unwrap_err().to_string();
    assert!(error.contains("not your paired"), "{error}");
    let pairing = Pairing::with_roots(fake.address, None, hue_roots().unwrap()).unwrap();
    assert!(pairing.identify().is_err());
    // none of them got as far as sending a request, let alone the key
    assert!(fake.log.lock().unwrap().is_empty());
}

#[test]
fn rejected_key_is_explained_without_showing_it() {
    let fake = fake();
    let bridge = connect(&fake, ID, "some-old-key", fake.roots.clone());
    let error = format!("{:#}", bridge.home().unwrap_err());
    assert!(error.contains("huetui pair"), "{error}");
    assert!(!error.contains("some-old-key"));
}

#[test]
fn live_updates_arrive() {
    let fake = fake();
    let bridge = connect(&fake, ID, KEY, fake.roots.clone());
    let mut home = bridge.home().unwrap();
    assert!(!home.find("Table").unwrap().1.on);
    bridge
        .listen(&mut |updates| assert!(updates.iter().all(|u| home.patch(u))))
        .unwrap();
    assert!(home.find("Table").unwrap().1.on);
}

#[test]
fn dragging_sends_few_requests_and_the_last_value() {
    let fake = fake();
    let bridge = Arc::new(connect(&fake, ID, KEY, fake.roots.clone()));
    let worker = Worker::start(bridge, |e| panic!("{e}"));
    let start = Instant::now();
    for brightness in 1..=60 {
        let change = Change {
            brightness: Some(f64::from(brightness)),
            ..Change::on(true)
        };
        worker.send(Job::Change(Target::Light("light-0".into()), change));
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(worker); // waits until everything is out
    let log = fake.log.lock().unwrap();
    // one per 100 ms at most, however slow this machine is
    let most = start.elapsed().as_millis() as usize / 100 + 2;
    assert!(
        (2..=most.min(59)).contains(&log.len()),
        "{} requests, expected up to {most}",
        log.len()
    );
    assert_eq!(log.last().unwrap().1["dimming"]["brightness"], 60.0);
}

#[test]
fn names_cannot_smuggle_terminal_codes() {
    let light = json!({ "type": "light", "id": "x", "on": { "on": true },
        "metadata": { "name": "La\u{1b}[31mmp\n" } });
    assert_eq!(Home::parse(&[light]).lights[0].name, "La[31mmp");
}
