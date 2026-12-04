//! Live service checks for the admin console (`GET /staff/health/services`):
//! the machine the API runs on, the database, the presence store, the
//! events, file and proxy servers, and every LiveKit node. Each check has
//! three seconds and they run side by side. Nothing is stored; a result
//! younger than five seconds is given again instead of asking every
//! service once more.
//!
//! Only readable names leave this module: never a host, an address, a key
//! or the text of an error.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use revolt_config::config;
use revolt_database::{Database, StaffDbStats, StaffPermission, staff_now};
use revolt_result::Result;
use rocket::{State, serde::json::Json};
use serde::Serialize;

use super::StaffContext;

/// How long one check may take
const CHECK_TIMEOUT: Duration = Duration::from_secs(3);
/// A result younger than this is given again
const REUSE_FOR: Duration = Duration::from_secs(5);

static LAST: Mutex<Option<(Instant, ServicesHealth)>> = Mutex::new(None);

#[derive(Serialize, Clone)]
pub struct ApiInfo {
    pub version: &'static str,
    pub started_at: Option<i64>,
    pub uptime_s: Option<u64>,
}

#[derive(Serialize, Clone, Default)]
pub struct HostInfo {
    pub cpu_percent: f32,
    pub cpu_count: u32,
    pub load_1m: f32,
    pub memory_used: u64,
    pub memory_total: u64,
    /// `None` when the disk could not be read
    pub disk_used: Option<u64>,
    pub disk_total: Option<u64>,
    /// The highest sensor reading; `None` when no sensor can be read
    pub temperature_c: Option<f32>,
    /// Each thermal zone or hwmon sensor, at most 16
    pub temperatures: Vec<Temperature>,
}

#[derive(Serialize, Clone)]
pub struct Temperature {
    pub label: String,
    pub celsius: f32,
}

/// Most sensors listed
const TEMPERATURES_MAX: usize = 16;

#[derive(Serialize, Clone)]
pub struct ServiceCheck {
    /// `database`, `redis`, `events`, `files`, `proxy` or `livekit:<name>`
    pub id: String,
    /// `database`, `redis`, `events`, `files`, `proxy` or `voice`
    pub kind: &'static str,
    /// A readable name; never a host or an address
    pub name: String,
    pub ok: bool,
    pub latency_ms: Option<u64>,
    /// Short and without secrets: "12 rooms, 41 people", "HTTP 502"
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rooms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub participants: Option<u64>,
}

impl ServiceCheck {
    fn new(id: &str, kind: &'static str, name: &str) -> Self {
        ServiceCheck {
            id: id.to_string(),
            kind,
            name: name.to_string(),
            ok: false,
            latency_ms: None,
            detail: None,
            rooms: None,
            participants: None,
        }
    }
}

#[derive(Serialize, Clone)]
pub struct ServicesHealth {
    pub generated_at: i64,
    pub api: ApiInfo,
    pub host: Option<HostInfo>,
    pub services: Vec<ServiceCheck>,
    pub database_stats: Option<StaffDbStats>,
}

// ---- the host ----

/// (busy, total) jiffies of all CPUs, from `/proc/stat`
#[cfg(target_os = "linux")]
fn cpu_times() -> Option<(u64, u64)> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let values: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|v| v.parse().ok())
        .collect();
    if values.len() < 4 {
        return None;
    }
    let total: u64 = values.iter().sum();
    // idle and iowait
    let idle = values[3] + values.get(4).copied().unwrap_or(0);
    Some((total - idle, total))
}

#[cfg(target_os = "linux")]
fn meminfo() -> Option<(u64, u64)> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let read = |key: &str| -> Option<u64> {
        let line = info.lines().find(|l| l.starts_with(key))?;
        let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        Some(kb * 1024)
    };
    let total = read("MemTotal:")?;
    let available = read("MemAvailable:")?;
    Some((total.saturating_sub(available), total))
}

/// (used, total) bytes of the disk holding `/`, from `df`
#[cfg(target_os = "linux")]
async fn disk() -> Option<(u64, u64)> {
    let run = tokio::task::spawn_blocking(|| std::process::Command::new("df").args(["-kP", "/"]).output());
    let output = tokio::time::timeout(CHECK_TIMEOUT, run).await.ok()?.ok()?.ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let line = text.lines().nth(1)?;
    let columns: Vec<&str> = line.split_whitespace().collect();
    let total: u64 = columns.get(1)?.parse().ok()?;
    let used: u64 = columns.get(2)?.parse().ok()?;
    Some((used * 1024, total * 1024))
}

/// A sysfs millidegree reading in degrees, when it is a plausible one
fn millidegrees(text: &str) -> Option<f32> {
    let value: i64 = text.trim().parse().ok()?;
    let celsius = value as f32 / 1000.0;
    (-50.0..=150.0).contains(&celsius).then_some(celsius)
}

/// A sensor's name, short and on one line
fn sensor_label(text: &str) -> String {
    let label: String = text.trim().chars().filter(|c| !c.is_control()).take(40).collect();
    if label.is_empty() { "sensor".to_string() } else { label }
}

/// The thermal zones, or the hwmon sensors when there are no zones
#[cfg(target_os = "linux")]
fn temperatures() -> Vec<Temperature> {
    use std::path::{Path, PathBuf};
    fn read(path: impl AsRef<Path>) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }
    fn sorted(dir: impl AsRef<Path>) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|d| d.filter_map(|e| e.ok()).map(|e| e.path()).collect())
            .unwrap_or_default();
        paths.sort();
        paths
    }
    let mut out = Vec::new();
    for zone in sorted("/sys/class/thermal") {
        let is_zone = zone
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("thermal_zone"));
        if !is_zone || out.len() >= TEMPERATURES_MAX {
            continue;
        }
        if let Some(celsius) = read(zone.join("temp")).as_deref().and_then(millidegrees) {
            let label = sensor_label(&read(zone.join("type")).unwrap_or_default());
            out.push(Temperature { label, celsius });
        }
    }
    if !out.is_empty() {
        return out;
    }
    for hwmon in sorted("/sys/class/hwmon") {
        let name = read(hwmon.join("name")).map(|n| sensor_label(&n));
        for input in sorted(&hwmon) {
            let Some(file) = input.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(prefix) = file
                .strip_suffix("_input")
                .filter(|p| p.starts_with("temp"))
            else {
                continue;
            };
            if out.len() >= TEMPERATURES_MAX {
                return out;
            }
            if let Some(celsius) = read(&input).as_deref().and_then(millidegrees) {
                let own = read(hwmon.join(format!("{prefix}_label")));
                let label = match (&name, own) {
                    (Some(name), Some(own)) => sensor_label(&format!("{name} {}", own.trim())),
                    (Some(name), None) => name.clone(),
                    (None, Some(own)) => sensor_label(&own),
                    (None, None) => sensor_label(prefix),
                };
                out.push(Temperature { label, celsius });
            }
        }
    }
    out
}

#[cfg(target_os = "linux")]
async fn host() -> Option<HostInfo> {
    let first = cpu_times()?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let second = cpu_times()?;
    let (busy, total) = (second.0.saturating_sub(first.0), second.1.saturating_sub(first.1));
    let cpu_percent = if total == 0 { 0.0 } else { busy as f32 * 100.0 / total as f32 };
    let load_1m = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|l| l.split_whitespace().next().and_then(|v| v.parse().ok()))
        .unwrap_or(0.0);
    let (memory_used, memory_total) = meminfo()?;
    let disk = disk().await;
    let temperatures = tokio::task::spawn_blocking(temperatures).await.unwrap_or_default();
    let temperature_c = temperatures
        .iter()
        .map(|t| t.celsius)
        .fold(None, |max: Option<f32>, c| Some(max.map_or(c, |m| m.max(c))));
    Some(HostInfo {
        cpu_percent,
        cpu_count: std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(1),
        load_1m,
        memory_used,
        memory_total,
        disk_used: disk.map(|d| d.0),
        disk_total: disk.map(|d| d.1),
        temperature_c,
        temperatures,
    })
}

#[cfg(not(target_os = "linux"))]
async fn host() -> Option<HostInfo> {
    None
}

// ---- the services ----

async fn database(db: &Database) -> (ServiceCheck, Option<StaffDbStats>) {
    let mut check = ServiceCheck::new("database", "database", "Database");
    let start = Instant::now();
    let stats = tokio::time::timeout(CHECK_TIMEOUT, db.staff_db_stats())
        .await
        .ok()
        .and_then(|r| r.ok());
    check.ok = stats.is_some();
    if check.ok {
        check.latency_ms = Some(start.elapsed().as_millis() as u64);
    } else {
        check.detail = Some("no answer".to_string());
    }
    (check, stats)
}

async fn redis() -> ServiceCheck {
    let mut check = ServiceCheck::new("redis", "redis", "Presence (Redis)");
    let start = Instant::now();
    let online = tokio::time::timeout(CHECK_TIMEOUT, super::platform::online_users())
        .await
        .ok()
        .flatten();
    check.ok = online.is_some();
    match online {
        Some(online) => {
            check.latency_ms = Some(start.elapsed().as_millis() as u64);
            check.detail = Some(format!("{online} online"));
        }
        None => check.detail = Some("no answer".to_string()),
    }
    check
}

/// The HTTP form of a configured URL (`ws://` and `wss://` become
/// `http://` and `https://`)
fn http_url(url: &str) -> Option<String> {
    let url = url.trim();
    if let Some(rest) = url.strip_prefix("wss://") {
        Some(format!("https://{rest}"))
    } else if let Some(rest) = url.strip_prefix("ws://") {
        Some(format!("http://{rest}"))
    } else if url.starts_with("http://") || url.starts_with("https://") {
        Some(url.to_string())
    } else {
        None
    }
}

/// A GET on the service's configured URL: ok is any answer below 500
async fn http(id: &str, kind: &'static str, name: &str, url: &str) -> ServiceCheck {
    probe(id, kind, name, url, false).await
}

/// The events server only answers a WebSocket handshake: a plain GET gets
/// 502 from the proxy in front of it although people are connected. Ask
/// for the upgrade over HTTP/1.1; `101 Switching Protocols` is up.
async fn events(url: &str) -> ServiceCheck {
    probe("events", "events", "Events", url, true).await
}

async fn probe(id: &str, kind: &'static str, name: &str, url: &str, websocket: bool) -> ServiceCheck {
    let mut check = ServiceCheck::new(id, kind, name);
    let Some(url) = http_url(url) else {
        check.detail = Some("not configured".to_string());
        return check;
    };
    let mut builder = reqwest::Client::builder()
        .timeout(CHECK_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none());
    if websocket {
        builder = builder.http1_only();
    }
    let Ok(client) = builder.build() else {
        check.detail = Some("no client".to_string());
        return check;
    };
    let mut request = client.get(url);
    if websocket {
        request = request
            .query(&[("version", "1"), ("format", "json")])
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
    }
    let start = Instant::now();
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            check.ok = status < 500;
            check.latency_ms = Some(start.elapsed().as_millis() as u64);
            check.detail = Some(format!("HTTP {status}"));
        }
        Err(error) => {
            check.detail = Some(if error.is_timeout() { "timed out" } else { "no answer" }.to_string());
        }
    }
    check
}

async fn voice() -> Vec<ServiceCheck> {
    super::platform::voice_per_node()
        .await
        .into_iter()
        .map(|(name, now, ms)| {
            let mut check = ServiceCheck::new(&format!("livekit:{name}"), "voice", &format!("Voice ({name})"));
            match now {
                Some(now) => {
                    check.ok = true;
                    check.latency_ms = Some(ms);
                    check.rooms = Some(now.rooms);
                    check.participants = Some(now.participants);
                    check.detail = Some(format!(
                        "{} {}, {} {}",
                        now.rooms,
                        if now.rooms == 1 { "room" } else { "rooms" },
                        now.participants,
                        if now.participants == 1 { "person" } else { "people" }
                    ));
                }
                None => check.detail = Some("no answer".to_string()),
            }
            check
        })
        .collect()
}

async fn run_checks(db: &Database) -> ServicesHealth {
    let hosts = config().await.hosts;
    let (host, (database, stats), redis, events, files, proxy, voice) = futures::join!(
        host(),
        database(db),
        redis(),
        events(&hosts.events),
        http("files", "files", "Files (Autumn)", &hosts.autumn),
        http("proxy", "proxy", "Link previews (January)", &hosts.january),
        voice(),
    );
    let started_at = super::platform::started_at();
    let now = staff_now();
    let mut services = vec![database, redis, events, files, proxy];
    services.extend(voice);
    ServicesHealth {
        generated_at: now,
        api: ApiInfo {
            version: env!("CARGO_PKG_VERSION"),
            started_at,
            uptime_s: started_at.map(|s| ((now - s).max(0) / 1000) as u64),
        },
        host,
        services,
        database_stats: stats,
    }
}

/// # Service health, checked now
///
/// Needs `platform.operations.read`.
#[get("/health/services")]
pub async fn services(db: &State<Database>, staff: StaffContext) -> Result<Json<ServicesHealth>> {
    staff.require(db, StaffPermission::OperationsRead).await?;
    if let Ok(last) = LAST.lock() {
        if let Some((at, result)) = last.as_ref() {
            if at.elapsed() < REUSE_FOR {
                return Ok(Json(result.clone()));
            }
        }
    }
    let result = run_checks(db).await;
    if let Ok(mut last) = LAST.lock() {
        *last = Some((Instant::now(), result.clone()));
    }
    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    #[test]
    fn urls_become_http_and_nothing_else() {
        assert_eq!(super::http_url("wss://events.example").as_deref(), Some("https://events.example"));
        assert_eq!(super::http_url("ws://localhost:1").as_deref(), Some("http://localhost:1"));
        assert_eq!(super::http_url("https://a.example").as_deref(), Some("https://a.example"));
        assert_eq!(super::http_url("file:///etc/passwd"), None);
    }

    #[test]
    fn sensor_readings() {
        assert_eq!(super::millidegrees("45500\n"), Some(45.5));
        assert_eq!(super::millidegrees("999999"), None);
        assert_eq!(super::millidegrees("n/a"), None);
        assert_eq!(super::sensor_label(" x86_pkg_temp\n"), "x86_pkg_temp");
        assert_eq!(super::sensor_label(""), "sensor");
    }
}
