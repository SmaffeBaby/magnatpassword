use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use std::{env, io, path::Path, time::Duration};
use tokio::{fs, time};

const METRICS: &str = "/metrics";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Copy)]
struct Cpu {
    total: u64,
    idle: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Capacity {
    total_bytes: u64,
    available_bytes: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Service {
    service: String,
    name: String,
    state: String,
    writable_bytes: Option<u64>,
    total_bytes: Option<u64>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Storage {
    image_bytes: Option<u64>,
    writable_bytes: Option<u64>,
    volume_bytes: Option<u64>,
    build_cache_bytes: Option<u64>,
    exclusive_cache_bytes: Option<u64>,
    app_image_bytes: Option<u64>,
    total_bytes: Option<u64>,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct DockerSnapshot {
    services: Option<Vec<Service>>,
    services_sampled_at: Option<DateTime<Utc>>,
    storage: Option<Storage>,
    storage_sampled_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    sampled_at: DateTime<Utc>,
    cpu_percent: Option<f64>,
    load_average: [f64; 3],
    memory: Capacity,
    disk: Capacity,
    #[serde(flatten)]
    docker: DockerSnapshot,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn parse_cpu(stat: &str) -> Result<Cpu> {
    let mut fields = stat.lines().next().unwrap_or_default().split_whitespace();
    if fields.next() != Some("cpu") {
        return Err(invalid("CPU counters unavailable").into());
    }
    let ticks = fields
        .take(8)
        .map(str::parse::<u64>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if ticks.len() < 5 {
        return Err(invalid("CPU counters unavailable").into());
    }
    Ok(Cpu {
        total: ticks.iter().sum(),
        idle: ticks[3] + ticks[4],
    })
}

async fn read_cpu() -> Result<Cpu> {
    parse_cpu(&fs::read_to_string("/proc/stat").await?)
}

fn cpu_percent(previous: Cpu, current: Cpu) -> Option<f64> {
    let total = current.total.checked_sub(previous.total)?;
    let idle = current.idle.checked_sub(previous.idle)?;
    (total > 0)
        .then(|| (100.0 * (total.saturating_sub(idle) as f64) / total as f64).clamp(0.0, 100.0))
}

fn memory(info: &str) -> Result<Capacity> {
    let read = |key| -> Result<u64> {
        let value = info
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|line| line.split_whitespace().next())
            .ok_or_else(|| invalid("Memory counters unavailable"))?;
        value
            .parse::<u64>()?
            .checked_mul(1024)
            .ok_or_else(|| invalid("Memory counter overflow").into())
    };
    Ok(Capacity {
        total_bytes: read("MemTotal:")?,
        available_bytes: read("MemAvailable:")?,
    })
}

fn capacity(path: &Path) -> Result<Capacity> {
    let disk = nix::sys::statvfs::statvfs(path)?;
    #[allow(clippy::unnecessary_cast)]
    let total = (disk.blocks() as u64)
        .checked_mul(disk.fragment_size() as u64)
        .ok_or_else(|| invalid("Disk counter overflow"))?;
    #[allow(clippy::unnecessary_cast)]
    let available = (disk.blocks_available() as u64)
        .checked_mul(disk.fragment_size() as u64)
        .ok_or_else(|| invalid("Disk counter overflow"))?;
    Ok(Capacity {
        total_bytes: total,
        available_bytes: available,
    })
}

fn size(value: &Value) -> Option<u64> {
    value.as_u64().filter(|n| *n <= 9_007_199_254_740_991)
}

fn sum_sizes<'a>(
    items: impl Iterator<Item = &'a Value>,
    get: impl Fn(&Value) -> Option<u64>,
) -> Option<u64> {
    items
        .map(get)
        .try_fold(0u64, |total, item| total.checked_add(item?))
}

fn summarize_storage(usage: &Value, containers: &[&Value]) -> Storage {
    let image_bytes = size(&usage["LayersSize"]);
    let writable_bytes = usage["Containers"]
        .as_array()
        .and_then(|rows| sum_sizes(rows.iter(), |row| size(&row["SizeRw"])));
    let volume_bytes = usage["Volumes"]
        .as_array()
        .and_then(|rows| sum_sizes(rows.iter(), |row| size(&row["UsageData"]["Size"])));
    let build_cache_bytes = usage["BuildCache"]
        .as_array()
        .and_then(|rows| sum_sizes(rows.iter(), |row| size(&row["Size"])));
    let exclusive_cache_bytes = usage["BuildCache"].as_array().and_then(|rows| {
        sum_sizes(rows.iter().filter(|row| row["Shared"] == false), |row| {
            size(&row["Size"])
        })
    });
    let app_image_bytes = containers
        .iter()
        .find(|row| {
            row["State"] == "running" && row["Labels"]["com.docker.compose.service"] == "app"
        })
        .and_then(|app| {
            usage["Images"]
                .as_array()?
                .iter()
                .find(|image| image["Id"] == app["ImageID"])
        })
        .and_then(|image| size(&image["Size"]));
    let total_bytes = [
        image_bytes,
        writable_bytes,
        volume_bytes,
        exclusive_cache_bytes,
    ]
    .into_iter()
    .try_fold(0u64, |total, item| total.checked_add(item?));
    Storage {
        image_bytes,
        writable_bytes,
        volume_bytes,
        build_cache_bytes,
        exclusive_cache_bytes,
        app_image_bytes,
        total_bytes,
    }
}

fn text<'a>(data: &'a Value, key: &str) -> &'a str {
    data[key].as_str().unwrap_or_default()
}

fn services(containers: &[&Value]) -> Vec<Service> {
    let mut rows: Vec<_> = containers
        .iter()
        .filter_map(|row| {
            let labels = &row["Labels"];
            let service = text(labels, "com.docker.compose.service");
            if service.is_empty() || labels["com.docker.compose.oneoff"] == "True" {
                return None;
            }
            let name = row["Names"]
                .as_array()
                .and_then(|names| names.first())
                .and_then(Value::as_str)
                .map(|name| name.trim_start_matches('/').to_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| text(row, "Id").chars().take(12).collect());
            Some(Service {
                service: service.to_owned(),
                name,
                state: text(row, "State").to_owned(),
                writable_bytes: size(&row["SizeRw"]),
                total_bytes: size(&row["SizeRootFs"]),
            })
        })
        .collect();
    rows.sort_by(|a, b| a.service.cmp(&b.service).then_with(|| a.name.cmp(&b.name)));
    rows
}

async fn docker_get(client: &reqwest::Client, path: &str, query: &[(&str, &str)]) -> Result<Value> {
    let mut response = client
        .get(format!("http://docker{path}"))
        .query(query)
        .send()
        .await?
        .error_for_status()?;
    // Bound the Docker payload to keep the collector within its memory limit.
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > 16 * 1024 * 1024 {
            return Err(invalid("Docker response too large").into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

async fn collect_services(
    client: &reqwest::Client,
    project: &str,
    previous: &DockerSnapshot,
) -> Result<DockerSnapshot> {
    let usage = match docker_get(client, "/system/df", &[]).await {
        Ok(data) => Some(data),
        Err(error) => {
            eprintln!("Docker disk usage: {error}");
            None
        }
    };
    let fallback;
    let containers = if let Some(rows) = usage
        .as_ref()
        .and_then(|data| data["Containers"].as_array())
    {
        rows
    } else {
        let filters =
            serde_json::json!({"label":[format!("com.docker.compose.project={project}")]})
                .to_string();
        fallback = docker_get(
            client,
            "/containers/json",
            &[("all", "true"), ("size", "true"), ("filters", &filters)],
        )
        .await?;
        fallback
            .as_array()
            .ok_or_else(|| invalid("Docker containers unavailable"))?
    };
    let containers: Vec<_> = containers
        .iter()
        .filter(|row| row["Labels"]["com.docker.compose.project"] == project)
        .collect();
    let sampled_at = Utc::now();
    let mut snapshot = previous.clone();
    snapshot.services = Some(services(&containers));
    snapshot.services_sampled_at = Some(sampled_at);
    if let Some(usage) = &usage {
        snapshot.storage = Some(summarize_storage(usage, &containers));
        snapshot.storage_sampled_at = Some(sampled_at);
    }
    Ok(snapshot)
}

async fn host_snapshot(previous_cpu: Cpu, docker: DockerSnapshot) -> Result<(Cpu, Snapshot)> {
    let (cpu, info, load) = tokio::try_join!(
        read_cpu(),
        async {
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
                fs::read_to_string("/proc/meminfo").await?,
            )
        },
        async {
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
                fs::read_to_string("/proc/loadavg").await?,
            )
        }
    )?;
    let load: Vec<f64> = load
        .split_whitespace()
        .take(3)
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()?;
    let load_average: [f64; 3] = load
        .try_into()
        .map_err(|_| invalid("Load average unavailable"))?;
    let snapshot = Snapshot {
        sampled_at: Utc::now(),
        cpu_percent: cpu_percent(previous_cpu, cpu),
        load_average,
        memory: memory(&info)?,
        disk: capacity(Path::new(METRICS))?,
        docker,
    };
    Ok((cpu, snapshot))
}

#[tokio::main]
async fn main() -> Result<()> {
    if env::args().nth(1).as_deref() == Some("--healthcheck") {
        let data: Value =
            serde_json::from_slice(&fs::read(format!("{METRICS}/snapshot.json")).await?)?;
        let sampled = data["sampledAt"]
            .as_str()
            .ok_or_else(|| invalid("Missing metrics timestamp"))?
            .parse::<DateTime<Utc>>()?;
        if (Utc::now() - sampled).num_seconds() > 60 {
            return Err(invalid("Metrics snapshot is stale").into());
        }
        return Ok(());
    }
    let project = env::var("METRICS_COMPOSE_PROJECT").unwrap_or_else(|_| "magnat-password".into());
    let client = reqwest::Client::builder()
        .unix_socket("/var/run/docker.sock")
        // Docker is reached over a local HTTP Unix socket. Do not initialize
        // a system certificate store in the minimal, network-isolated image.
        .tls_certs_only(std::iter::empty())
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let (tx, rx) = tokio::sync::watch::channel(DockerSnapshot::default());
    tokio::spawn(async move {
        let mut snapshot = DockerSnapshot::default();
        loop {
            match collect_services(&client, &project, &snapshot).await {
                Ok(value) => {
                    snapshot = value;
                    let _ = tx.send(snapshot.clone());
                }
                Err(error) => eprintln!("Docker service sizes: {error}"),
            }
            time::sleep(Duration::from_secs(120)).await;
        }
    });
    let mut previous_cpu = read_cpu().await?;
    time::sleep(Duration::from_secs(1)).await;
    loop {
        let docker = rx.borrow().clone();
        match host_snapshot(previous_cpu, docker).await {
            Ok((cpu, snapshot)) => {
                previous_cpu = cpu;
                if let Err(error) = write_snapshot(&snapshot).await {
                    eprintln!("Host metrics: {error}");
                }
            }
            Err(error) => eprintln!("Host metrics: {error}"),
        }
        time::sleep(Duration::from_secs(15)).await;
    }
}

async fn write_snapshot(snapshot: &Snapshot) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let temporary = format!("{METRICS}/snapshot.json.tmp");
    fs::write(&temporary, serde_json::to_vec(snapshot)?).await?;
    fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o644)).await?;
    fs::rename(&temporary, format!("{METRICS}/snapshot.json")).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn cpu_and_memory_match_linux_counters() {
        let first = parse_cpu("cpu  10 0 5 80 5 0 0 0 0 0\n").unwrap();
        let second = parse_cpu("cpu  20 0 5 90 5 0 0 0 0 0\n").unwrap();
        assert_eq!(cpu_percent(first, second), Some(50.0));
        assert_eq!(
            memory("MemTotal: 10 kB\nMemAvailable: 4 kB\n")
                .unwrap()
                .available_bytes,
            4096
        );
    }
    #[test]
    fn storage_preserves_unknown_sizes_and_counts_exclusive_cache() {
        let data = json!({"LayersSize":100,"Containers":[{"SizeRw":10}],"Volumes":[{"UsageData":{"Size":20}}],"BuildCache":[{"Shared":true,"Size":50},{"Shared":false,"Size":30}],"Images":[{"Id":"app","Size":70}]});
        let app = json!({"State":"running","ImageID":"app","Labels":{"com.docker.compose.service":"app"}});
        let storage = summarize_storage(&data, &[&app]);
        assert_eq!(storage.total_bytes, Some(160));
        assert_eq!(storage.build_cache_bytes, Some(80));
        assert_eq!(storage.app_image_bytes, Some(70));
        assert_eq!(
            summarize_storage(&json!({"LayersSize":10}), &[]).total_bytes,
            None
        );
    }
}
