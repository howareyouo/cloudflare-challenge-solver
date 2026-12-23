use research_cf::{Options, Verdict};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(windows)]
#[path = "cf-serve/tray.rs"]
mod tray;

const USAGE: &str = "usage: cf-serve [--host 127.0.0.1] [--port 8791] [--proxy url] [--wait seconds] [--machine directory] [--synthetic]";
const SESSION_TTL: Duration = Duration::from_secs(25 * 60);
const SOLVE_TIMEOUT: Duration = Duration::from_secs(180);

fn runtime() -> &'static tokio::runtime::Runtime {
  static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
  RUNTIME.get_or_init(|| {
    let threads = std::thread::available_parallelism().map(|count| count.get()).unwrap_or(4).min(4);
    tokio::runtime::Builder::new_multi_thread().worker_threads(threads).enable_all().thread_name("cf-serve-net").build().expect("network runtime")
  })
}

#[derive(Clone)]
struct Config {
  proxy: Option<String>,
  wait: Duration,
  machine: Option<String>,
  synthetic: bool,
}

struct Session {
  client: wreq::Client,
  headers: Vec<(String, String)>,
  user_agent: String,
  jar: Mutex<HashMap<String, Vec<(String, String)>>>,
  last_used: Mutex<Instant>,
}

struct Server {
  config: Config,
  sessions: Mutex<HashMap<String, Arc<Session>>>,
  solve_lock: Mutex<()>,
}

#[derive(Deserialize)]
struct SolveRequest {
  url: String,
  wait: Option<f64>,
  rounds: Option<usize>,
  proxy: Option<String>,
  machine: Option<String>,
  synthetic: Option<bool>,
  timeout: Option<f64>,
}

#[derive(Deserialize)]
struct SessionRequest {
  url: String,
  method: Option<String>,
  headers: Option<serde_json::Value>,
  body: Option<String>,
  body_base64: Option<String>,
}

fn main() {
  let arguments: Vec<String> = std::env::args().skip(1).collect();
  if arguments.iter().any(|argument| argument == "--help" || argument == "-h") {
    println!("{USAGE}");
    return;
  }
  let flag = |name: &str| arguments.iter().position(|argument| argument == name).and_then(|index| arguments.get(index + 1)).cloned();
  let host = flag("--host").unwrap_or_else(|| "127.0.0.1".into());
  let port = flag("--port").and_then(|value| value.parse().ok()).unwrap_or(8791u16);
  let config = Config {
    proxy: flag("--proxy"),
    wait: flag("--wait").and_then(|value| value.parse().ok()).map(Duration::from_secs_f64).unwrap_or(research_cf::DEFAULT_WAIT),
    machine: flag("--machine"),
    synthetic: arguments.iter().any(|argument| argument == "--synthetic"),
  };
  let server = Arc::new(Server { config, sessions: Mutex::new(HashMap::new()), solve_lock: Mutex::new(()) });
  #[cfg(windows)]
  let gui = tray::launched_from_explorer();
  #[cfg(windows)]
  if gui {
    tray::hide_console();
  }
  let listener = match TcpListener::bind((host.as_str(), port)) {
    Ok(listener) => listener,
    Err(error) => {
      let message = format!("error bind {host}:{port}: {error}");
      #[cfg(windows)]
      if gui {
        tray::error_box(&message);
        std::process::exit(2);
      }
      eprintln!("{message}");
      std::process::exit(2);
    }
  };
  println!("cf-serve listening on http://{host}:{port}");
  let _ = std::io::stdout().flush();
  #[cfg(windows)]
  if gui {
    let url = format!("http://{host}:{port}/health");
    tray::start(format!("cf-serve {url}"), url);
  }
  for connection in listener.incoming() {
    let Ok(stream) = connection else { continue };
    let server = server.clone();
    let _ = std::thread::Builder::new().name("cf-serve-conn".into()).stack_size(16 * 1024 * 1024).spawn(move || {
      if let Err(error) = handle(&server, stream) {
        let _ = error;
      }
    });
  }
}

fn handle(server: &Server, mut stream: TcpStream) -> Result<(), String> {
  let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
  let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));
  let request = read_request(&mut stream)?;
  let (method, target, body) = (request.method, request.target, request.body);
  let path = target.split('?').next().unwrap_or(&target).to_string();
  let response = match (method.as_str(), path.as_str()) {
    ("GET", "/health") => {
      let count = server.sessions.lock().map(|sessions| sessions.len()).unwrap_or(0);
      json_reply(200, &serde_json::json!({ "ok": true, "sessions": count }))
    }
    ("POST", "/solve") => match solve(server, &body) {
      Ok(reply) => json_reply(200, &reply),
      Err(error) => json_reply(502, &serde_json::json!({ "error": error })),
    },
    ("POST", path) if path.starts_with("/sessions/") && path.ends_with("/request") => {
      let id = path.trim_start_matches("/sessions/").trim_end_matches("/request").trim_end_matches('/');
      match session_request(server, id, &body) {
        Ok(reply) => json_reply(200, &reply),
        Err((status, error)) => json_reply(status, &serde_json::json!({ "error": error })),
      }
    }
    ("DELETE", path) if path.starts_with("/sessions/") => {
      let id = path.trim_start_matches("/sessions/").trim_end_matches('/');
      let removed = server.sessions.lock().map(|mut sessions| sessions.remove(id).is_some()).unwrap_or(false);
      json_reply(200, &serde_json::json!({ "removed": removed }))
    }
    _ => json_reply(404, &serde_json::json!({ "error": format!("no route: {method} {path}") })),
  };
  write_reply(&mut stream, &response)
}

struct ParsedRequest {
  method: String,
  target: String,
  body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> Result<ParsedRequest, String> {
  let mut buffer: Vec<u8> = Vec::new();
  let mut chunk = [0u8; 8192];
  let header_end = loop {
    let read = stream.read(&mut chunk).map_err(|error| format!("read: {error}"))?;
    if read == 0 {
      return Err("connection closed before headers".into());
    }
    buffer.extend_from_slice(&chunk[..read]);
    if let Some(index) = find(&buffer, b"\r\n\r\n") {
      break index;
    }
    if buffer.len() > 64 * 1024 {
      return Err("headers too large".into());
    }
  };
  let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
  let mut lines = head.split("\r\n");
  let first = lines.next().ok_or("empty request")?;
  let mut parts = first.split_whitespace();
  let method = parts.next().unwrap_or("").to_string();
  let target = parts.next().unwrap_or("").to_string();
  let mut content_length = 0usize;
  for line in lines {
    if let Some((name, value)) = line.split_once(':') {
      if name.trim().eq_ignore_ascii_case("content-length") {
        content_length = value.trim().parse().unwrap_or(0);
      }
    }
  }
  let mut body: Vec<u8> = buffer[header_end + 4..].to_vec();
  if body.len() < content_length {
    let mut rest = vec![0u8; content_length - body.len()];
    stream.read_exact(&mut rest).map_err(|error| format!("read body: {error}"))?;
    body.extend_from_slice(&rest);
  }
  body.truncate(content_length);
  Ok(ParsedRequest { method, target, body })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
  haystack.windows(needle.len()).position(|window| window == needle)
}

fn write_reply(stream: &mut TcpStream, (status, body): &(u16, Vec<u8>)) -> Result<(), String> {
  let reason = match status {
    200 => "OK",
    400 => "Bad Request",
    404 => "Not Found",
    502 => "Bad Gateway",
    _ => "Status",
  };
  let head = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
  stream.write_all(head.as_bytes()).map_err(|error| error.to_string())?;
  stream.write_all(body).map_err(|error| error.to_string())?;
  let _ = stream.flush();
  Ok(())
}

fn json_reply(status: u16, value: &serde_json::Value) -> (u16, Vec<u8>) {
  (status, serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec()))
}

fn solve(server: &Server, body: &[u8]) -> Result<serde_json::Value, String> {
  let request: SolveRequest = serde_json::from_slice(body).map_err(|error| format!("bad json: {error}"))?;
  let url = url::Url::parse(&request.url).map_err(|error| format!("bad url: {error}"))?;
  if !matches!(url.scheme(), "http" | "https") {
    return Err("url must be http or https".into());
  }
  let proxy = request.proxy.clone().or_else(|| server.config.proxy.clone());
  let machine = request.machine.clone().or_else(|| server.config.machine.clone());
  let synthetic = request.synthetic.unwrap_or(server.config.synthetic);
  let mut options = Options::new(request.url.clone()).with_wait(request.wait.map(Duration::from_secs_f64).unwrap_or(server.config.wait));
  if let Some(rounds) = request.rounds {
    options = options.with_max_rounds(rounds.max(1));
  }
  if let Some(proxy) = &proxy {
    options = options.with_proxy(proxy.clone());
  }
  if let Some(machine) = &machine {
    options = options.with_machine(machine);
  }
  if synthetic {
    options = options.with_synthetic_identity();
  }
  let started = Instant::now();
  let outcome = {
    let _guard = server.solve_lock.lock().map_err(|_| "solve lock poisoned".to_string())?;
    let handle = std::thread::Builder::new().name("cf-serve-solve".into()).stack_size(16 * 1024 * 1024).spawn(move || research_cf::solve(&options)).map_err(|error| error.to_string())?;
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
      let _ = sender.send(handle.join());
    });
    let limit = request.timeout.map(Duration::from_secs_f64).unwrap_or(SOLVE_TIMEOUT);
    match receiver.recv_timeout(limit) {
      Ok(Ok(result)) => result.map_err(|error| error.to_string())?,
      Ok(Err(_)) => return Err("solve thread panicked".into()),
      Err(_) => return Err(format!("solve did not finish within {} s", limit.as_secs())),
    }
  };
  let client = build_client(proxy.as_deref())?;
  let session = Arc::new(Session {
    client,
    headers: session_headers(&outcome.clearance.headers),
    user_agent: outcome.clearance.user_agent.clone(),
    jar: Mutex::new(HashMap::from([(outcome.clearance.host.to_ascii_lowercase(), outcome.clearance.cookies.clone())])),
    last_used: Mutex::new(Instant::now()),
  });
  let id = new_session_id();
  prune(server);
  if let Ok(mut sessions) = server.sessions.lock() {
    sessions.insert(id.clone(), session.clone());
  }
  let verdict = match outcome.verdict {
    Verdict::Unchallenged => "unchallenged",
    Verdict::Passed => "passed",
    Verdict::Escalated => "escalated",
    Verdict::Blocked => "blocked",
    Verdict::Failed => "failed",
    Verdict::NotCleared => "not_cleared",
  };
  Ok(serde_json::json!({
    "session_id": id,
    "status": outcome.status,
    "cleared": outcome.cleared,
    "verdict": verdict,
    "verdict_text": outcome.verdict.to_string(),
    "url": outcome.clearance.url,
    "target": url.as_str(),
    "host": outcome.clearance.host,
    "user_agent": session.user_agent,
    "cookies": outcome.clearance.cookies,
    "headers": session.headers,
    "elapsed_ms": outcome.elapsed.as_millis() as u64,
    "wall_ms": started.elapsed().as_millis() as u64,
    "body_base64": base64_encode(outcome.body.as_bytes()),
  }))
}

fn session_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
  headers.iter().filter(|(name, _)| !matches!(name.to_ascii_lowercase().as_str(), "cookie" | "content-length" | "host" | "accept-encoding" | "connection")).cloned().collect()
}

fn new_session_id() -> String {
  let high = getrandom::u64().unwrap_or_else(|_| 0x5eed);
  let low = getrandom::u64().unwrap_or(0);
  format!("{high:016x}{low:016x}")
}

fn prune(server: &Server) {
  let now = Instant::now();
  if let Ok(mut sessions) = server.sessions.lock() {
    sessions.retain(|_, session| session.last_used.lock().map(|used| now.duration_since(*used) < SESSION_TTL).unwrap_or(false));
  }
}

fn build_client(proxy: Option<&str>) -> Result<wreq::Client, String> {
  use wreq::IntoEmulation;
  let mut emulation = wreq_util::Emulation::Chrome149.into_emulation();
  emulation.headers.clear();
  emulation.orig_headers = wreq::header::OrigHeaderMap::new();
  let mut builder = wreq::Client::builder().emulation(emulation).redirect(wreq::redirect::Policy::none()).pool_max_idle_per_host(4);
  if let Some(proxy) = proxy {
    let proxy = wreq::Proxy::all(proxy).map_err(|error| format!("proxy {proxy}: {error}"))?;
    builder = builder.proxy(proxy);
  }
  builder.build().map_err(|error| format!("http client: {error}"))
}

fn session_request(server: &Server, id: &str, body: &[u8]) -> Result<serde_json::Value, (u16, String)> {
  let request: SessionRequest = serde_json::from_slice(body).map_err(|error| (400, format!("bad json: {error}")))?;
  let session = {
    prune(server);
    let sessions = server.sessions.lock().map_err(|_| (500u16, "sessions locked".to_string()))?;
    sessions.get(id).cloned().ok_or_else(|| (404u16, format!("unknown session: {id}"))).map_err(|(status, error)| (status, error))?
  };
  if let Ok(mut used) = session.last_used.lock() {
    *used = Instant::now();
  }
  let method = request.method.unwrap_or_else(|| "GET".into()).to_ascii_uppercase();
  let mut overrides: Vec<(String, String)> = Vec::new();
  if let Some(headers) = &request.headers {
    match headers {
      serde_json::Value::Object(map) => {
        for (name, value) in map {
          if let Some(value) = value.as_str() {
            overrides.push((name.clone(), value.to_string()));
          }
        }
      }
      serde_json::Value::Array(pairs) => {
        for pair in pairs {
          if let Some(items) = pair.as_array() {
            if let (Some(name), Some(value)) = (items.first().and_then(|item| item.as_str()), items.get(1).and_then(|item| item.as_str())) {
              overrides.push((name.to_string(), value.to_string()));
            }
          }
        }
      }
      _ => {}
    }
  }
  let payload: Option<Vec<u8>> = match (&request.body, &request.body_base64) {
    (_, Some(encoded)) => Some(base64_decode(encoded).map_err(|error| (400u16, error))?),
    (Some(text), None) => Some(text.as_bytes().to_vec()),
    (None, None) => None,
  };
  let result = runtime().block_on(fetch(&session, &method, &request.url, &overrides, payload)).map_err(|error| (502u16, error))?;
  Ok(result)
}

async fn fetch(session: &Session, method: &str, start_url: &str, overrides: &[(String, String)], payload: Option<Vec<u8>>) -> Result<serde_json::Value, String> {
  let mut url = url::Url::parse(start_url).map_err(|error| format!("bad url: {error}"))?;
  if !matches!(url.scheme(), "http" | "https") {
    return Err("url must be http or https".into());
  }
  let mut current_method = method.to_string();
  let mut current_payload = payload;
  let mut current_overrides = overrides.to_vec();
  for hop in 0..6 {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let headers = compose_headers(session, &host, &current_overrides);
    let parsed_method = wreq::Method::from_bytes(current_method.as_bytes()).map_err(|error| error.to_string())?;
    let mut builder = session.client.request(parsed_method, url.as_str()).version(if url.scheme() == "https" { wreq::Version::HTTP_2 } else { wreq::Version::HTTP_11 });
    let mut map = wreq::header::HeaderMap::new();
    let mut order = wreq::header::OrigHeaderMap::new();
    for (name, value) in &headers {
      if name.eq_ignore_ascii_case("content-length") {
        continue;
      }
      if let (Ok(name), Ok(value)) = (wreq::header::HeaderName::from_bytes(name.as_bytes()), wreq::header::HeaderValue::from_str(value)) {
        order.insert(name.clone());
        map.append(name, value);
      }
    }
    builder = builder.headers(map).orig_headers(order);
    if let Some(body) = current_payload.clone() {
      builder = builder.body(body);
    }
    let response = builder.send().await.map_err(|error| format!("request {url}: {error}"))?;
    let status = response.status().as_u16();
    let protocol = match response.version() {
      wreq::Version::HTTP_2 => "h2",
      wreq::Version::HTTP_3 => "h3",
      _ => "http/1.1",
    };
    let mut flat: Vec<(String, String)> = Vec::new();
    let mut set_cookies: Vec<String> = Vec::new();
    for (name, value) in response.headers() {
      let value = value.to_str().unwrap_or("").to_string();
      if name.as_str() == "set-cookie" {
        set_cookies.push(value.clone());
      }
      match flat.iter_mut().find(|(existing, _)| existing == name.as_str()) {
        Some(entry) => entry.1 = format!("{}, {value}", entry.1),
        None => flat.push((name.as_str().to_string(), value)),
      }
    }
    store_set_cookies(session, &host, &set_cookies);
    let location = flat.iter().find(|(name, _)| name == "location").map(|(_, value)| value.clone());
    let redirect = matches!(status, 301 | 302 | 303 | 307 | 308) && location.is_some();
    if redirect && hop < 5 {
      let next = url.join(location.as_deref().unwrap_or("")).map_err(|error| format!("bad redirect: {error}"))?;
      if matches!(next.scheme(), "http" | "https") {
        current_overrides.retain(|(name, _)| !name.eq_ignore_ascii_case("referer") && !name.eq_ignore_ascii_case("cookie"));
        current_overrides.push(("referer".into(), url.to_string()));
        if status == 303 || (current_method == "POST" && matches!(status, 301 | 302)) {
          current_method = "GET".into();
          current_payload = None;
          current_overrides.retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
        }
        url = next;
        continue;
      }
    }
    let encoding = flat.iter().find(|(name, _)| name == "content-encoding").map(|(_, value)| value.trim().to_ascii_lowercase()).unwrap_or_default();
    let raw = response.bytes().await.map_err(|error| format!("read body {url}: {error}"))?.to_vec();
    let decoded = decode_body(&raw, &encoding);
    return Ok(serde_json::json!({
      "status": status,
      "url": url.as_str(),
      "protocol": protocol,
      "headers": flat,
      "set_cookies": set_cookies,
      "body_base64": base64_encode(&decoded),
      "size": decoded.len(),
    }));
  }
  Err("too many redirects".into())
}

fn compose_headers(session: &Session, host: &str, overrides: &[(String, String)]) -> Vec<(String, String)> {
  let mut headers: Vec<(String, String)> = session.headers.clone();
  let set = |name: &str, value: &str, headers: &mut Vec<(String, String)>| {
    if let Some(entry) = headers.iter_mut().find(|(existing, _)| existing.eq_ignore_ascii_case(name)) {
      entry.1 = value.to_string();
    } else {
      headers.push((name.to_string(), value.to_string()));
    }
  };
  for (name, value) in overrides {
    set(name, value, &mut headers);
  }
  if !headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("accept-encoding")) {
    set("accept-encoding", "gzip, deflate, br, zstd", &mut headers);
  }
  if !overrides.iter().any(|(name, _)| name.eq_ignore_ascii_case("cookie")) {
    let cookies = session.jar.lock().map(|jar| cookie_header_for(&jar, host)).unwrap_or(None);
    match cookies {
      Some(value) => set("cookie", &value, &mut headers),
      None => headers.retain(|(name, _)| !name.eq_ignore_ascii_case("cookie")),
    }
  }
  headers
}

fn cookie_header_for(jar: &HashMap<String, Vec<(String, String)>>, host: &str) -> Option<String> {
  let host = host.to_ascii_lowercase();
  let mut domains: Vec<&String> = jar.keys().filter(|domain| host == **domain || host.ends_with(&format!(".{domain}"))).collect();
  domains.sort_by_key(|domain| std::cmp::Reverse(domain.len()));
  let mut out: Vec<(String, String)> = Vec::new();
  for domain in domains {
    if let Some(pairs) = jar.get(domain) {
      for (name, value) in pairs {
        if let Some(entry) = out.iter_mut().find(|(existing, _)| existing == name) {
          entry.1 = value.clone();
        } else {
          out.push((name.clone(), value.clone()));
        }
      }
    }
  }
  (!out.is_empty()).then(|| out.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("; "))
}

fn store_set_cookies(session: &Session, host: &str, values: &[String]) {
  let Ok(mut jar) = session.jar.lock() else { return };
  for value in values {
    let mut parts = value.split(';');
    let pair = parts.next().unwrap_or("");
    let Some(index) = pair.find('=') else { continue };
    let name = pair[..index].trim().to_string();
    let cookie = pair[index + 1..].trim().to_string();
    let mut domain = host.to_string();
    let mut delete = false;
    for attribute in parts {
      let attribute = attribute.trim();
      if let Some((key, val)) = attribute.split_once('=') {
        let key = key.trim();
        let val = val.trim();
        if key.eq_ignore_ascii_case("domain") && !val.is_empty() {
          domain = val.trim_start_matches('.').to_ascii_lowercase();
        }
        if key.eq_ignore_ascii_case("max-age") {
          if let Ok(seconds) = val.parse::<i64>() {
            if seconds <= 0 {
              delete = true;
            }
          }
        }
      }
    }
    let lower = value.to_ascii_lowercase();
    if lower.contains("expires=thu, 01 jan 1970") {
      delete = true;
    }
    let entry = jar.entry(domain).or_default();
    entry.retain(|(existing, _)| *existing != name);
    if !delete {
      entry.push((name, cookie));
    }
  }
}

fn decode_body(raw: &[u8], encoding: &str) -> Vec<u8> {
  use std::io::Read;
  let mut out = Vec::new();
  let decoded = match encoding {
    "br" => brotli::Decompressor::new(raw, 4096).read_to_end(&mut out).is_ok(),
    "gzip" => flate2::read::GzDecoder::new(raw).read_to_end(&mut out).is_ok(),
    "deflate" => flate2::read::ZlibDecoder::new(raw).read_to_end(&mut out).is_ok(),
    "zstd" => zstd::stream::read::Decoder::new(raw).and_then(|mut decoder| decoder.read_to_end(&mut out)).is_ok(),
    _ => false,
  };
  if decoded { out } else { raw.to_vec() }
}

fn base64_encode(input: &[u8]) -> String {
  const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
  for chunk in input.chunks(3) {
    let a = chunk[0];
    let b = *chunk.get(1).unwrap_or(&0);
    let c = *chunk.get(2).unwrap_or(&0);
    out.push(TABLE[(a >> 2) as usize] as char);
    out.push(TABLE[(((a & 0x03) << 4) | (b >> 4)) as usize] as char);
    if chunk.len() > 1 {
      out.push(TABLE[(((b & 0x0f) << 2) | (c >> 6)) as usize] as char);
    } else {
      out.push('=');
    }
    if chunk.len() > 2 {
      out.push(TABLE[(c & 0x3f) as usize] as char);
    } else {
      out.push('=');
    }
  }
  out
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
  let mut table = [255u8; 256];
  for (index, byte) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".iter().enumerate() {
    table[*byte as usize] = index as u8;
  }
  let clean: Vec<u8> = input.bytes().filter(|byte| !byte.is_ascii_whitespace()).collect();
  if clean.len() % 4 != 0 {
    return Err("body_base64: invalid length".into());
  }
  let mut out = Vec::with_capacity(clean.len() / 4 * 3);
  for chunk in clean.chunks(4) {
    let mut values = [0u8; 4];
    let mut padding = 0usize;
    for (index, byte) in chunk.iter().enumerate() {
      if *byte == b'=' {
        padding += 1;
        values[index] = 0;
      } else {
        let value = table[*byte as usize];
        if value == 255 {
          return Err("body_base64: invalid character".into());
        }
        values[index] = value;
      }
    }
    if padding > 2 {
      return Err("body_base64: invalid padding".into());
    }
    out.push((values[0] << 2) | (values[1] >> 4));
    if padding < 2 {
      out.push((values[1] << 4) | (values[2] >> 2));
    }
    if padding < 1 {
      out.push((values[2] << 6) | values[3]);
    }
  }
  Ok(out)
}

#[cfg(test)]
mod tests {
  #[test]
  fn base64_round_trip() {
    for sample in [&b""[..], b"a", b"ab", b"abc", b"hello world", &[0u8, 255, 1, 2, 3]] {
      let encoded = super::base64_encode(sample);
      assert_eq!(super::base64_decode(&encoded).unwrap(), sample, "{encoded}");
    }
  }
}
