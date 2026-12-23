//! 从 `docker inspect` 读出当前容器的配置。
//!
//! 重建容器时只会带上读到的内容。没有专门字段的都收在 `rest` 里，由 [`super::options`] 逐项处理或拒绝。

use std::path::Path;

use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use super::options::list;

pub const BRIDGE: &str = "bridge";

#[derive(Debug, Clone, PartialEq)]
pub struct Container {
    pub name: String,
    pub id: String,
    /// 正在使用的镜像的 ID，回滚时用它。
    pub image: String,
    pub settings: Settings,
    pub host: HostSettings,
    pub mounts: Vec<Mount>,
    pub networks: Map<String, Value>,
    /// 旧镜像自带的 `Config`。与它相同的不是用户设的，要让新镜像的默认值生效。
    pub defaults: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Settings {
    #[serde(deserialize_with = "or_default")]
    pub env: Vec<String>,
    #[serde(deserialize_with = "or_default")]
    pub labels: Map<String, Value>,
    #[serde(deserialize_with = "or_default")]
    pub user: String,
    #[serde(deserialize_with = "or_default")]
    pub stop_timeout: i64,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct HostSettings {
    #[serde(deserialize_with = "or_default")]
    pub port_bindings: Map<String, Value>,
    #[serde(deserialize_with = "or_default")]
    pub restart_policy: RestartPolicy,
    #[serde(deserialize_with = "or_default")]
    pub network_mode: String,
    #[serde(deserialize_with = "or_default")]
    pub privileged: bool,
    #[serde(deserialize_with = "or_default")]
    pub cap_add: Vec<String>,
    #[serde(deserialize_with = "or_default")]
    pub security_opt: Vec<String>,
    /// 组名，或以数字表示的组号。
    #[serde(deserialize_with = "or_default")]
    pub group_add: Vec<Value>,
    #[serde(deserialize_with = "or_default")]
    pub init: bool,
    #[serde(deserialize_with = "or_default")]
    pub log_config: LogConfig,
    #[serde(deserialize_with = "or_default")]
    pub devices: Vec<Device>,
    #[serde(deserialize_with = "or_default")]
    pub extra_hosts: Vec<String>,
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct RestartPolicy {
    pub name: String,
    pub maximum_retry_count: u32,
}

impl std::fmt::Display for RestartPolicy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.maximum_retry_count {
            0 => formatter.write_str(&self.name),
            retries => write!(formatter, "{}:{retries}", self.name),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct LogConfig {
    #[serde(rename = "Type", deserialize_with = "or_default")]
    pub driver: String,
    #[serde(rename = "Config", deserialize_with = "or_default")]
    pub options: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Device {
    pub path_on_host: String,
    pub path_in_container: String,
    pub cgroup_permissions: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Mount {
    #[serde(rename = "Type")]
    pub kind: String,
    pub name: String,
    pub source: String,
    pub destination: String,
    pub mode: String,
    /// 能否写入。用 `--mount` 设成只读时，`Mode` 是空的。
    #[serde(rename = "RW")]
    pub writable: Option<bool>,
    pub propagation: String,
}

impl Mount {
    /// `-v` 的第三段。
    fn options(&self) -> String {
        let mut options: Vec<_> = self
            .mode
            .split(',')
            .filter(|part| !part.is_empty())
            .collect();
        if self.writable == Some(false) && !options.contains(&"ro") {
            options.push("ro");
        }
        let propagation = self.propagation.as_str();
        if !["", "rprivate"].contains(&propagation) && !options.contains(&propagation) {
            options.push(propagation);
        }
        options.join(",")
    }
}

/// Docker 把没有设置的字段写成 `null`。
fn or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Inspected {
    #[serde(default)]
    name: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    image: String,
    #[serde(default)]
    config: Settings,
    #[serde(default)]
    host_config: HostSettings,
    #[serde(default, deserialize_with = "or_default")]
    mounts: Vec<Mount>,
    #[serde(default)]
    network_settings: Networks,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Networks {
    #[serde(deserialize_with = "or_default")]
    networks: Map<String, Value>,
}

/// 要重新挂载的一项。具名卷的 `source` 是卷名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replayed<'a> {
    pub source: &'a str,
    pub destination: &'a str,
    pub options: String,
}

impl std::fmt::Display for Replayed<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:{}", self.source, self.destination)?;
        match self.options.as_str() {
            "" | "rw" => Ok(()),
            options => write!(formatter, ":{options}"),
        }
    }
}

impl Container {
    /// 解析 `docker inspect <容器>` 的输出。
    pub fn parse(inspected: &[u8]) -> Result<Self, String> {
        let containers: Vec<Inspected> =
            serde_json::from_slice(inspected).map_err(|error| error.to_string())?;
        let found = containers
            .into_iter()
            .next()
            .ok_or("no container was described")?;
        Ok(Self {
            name: found.name.trim_start_matches('/').to_owned(),
            id: found.id,
            image: found.image,
            settings: found.config,
            host: found.host_config,
            mounts: found.mounts,
            networks: found.network_settings.networks,
            defaults: Map::new(),
        })
    }

    /// 读入 `docker image inspect <旧镜像>` 的输出。
    pub fn with_defaults(mut self, inspected: &[u8]) -> Result<Self, String> {
        let mut images: Vec<Value> =
            serde_json::from_slice(inspected).map_err(|error| error.to_string())?;
        let config = images.first_mut().map(|image| image["Config"].take());
        match config {
            Some(Value::Object(config)) => self.defaults = config,
            _ => return Err("the image has no settings".to_owned()),
        }
        Ok(self)
    }

    /// 没有指定主机名时，Docker 用它作主机名和别名。
    pub fn short_id(&self) -> &str {
        self.id.get(..12).unwrap_or(&self.id)
    }

    pub fn label(&self, name: &str) -> &str {
        self.settings.labels.get(name).map_or("", as_text)
    }

    /// 由 Compose 管理时的项目名。
    pub fn compose_project(&self) -> Option<&str> {
        Some(self.label("com.docker.compose.project")).filter(|name| !name.is_empty())
    }

    pub fn compose_service(&self) -> &str {
        self.label("com.docker.compose.service")
    }

    /// 绑定挂载按源路径、具名卷按卷名重新挂载。没有名字的卷无法指回原来的数据，跳过。
    pub fn replayed_mounts(&self) -> impl Iterator<Item = Replayed<'_>> {
        self.mounts.iter().filter_map(|mount| {
            let source = match mount.kind.as_str() {
                "bind" => &mount.source,
                "volume" => &mount.name,
                _ => return None,
            };
            let destination = &mount.destination;
            // `/compose.yml` 是旧版更新器留下的。
            let skipped =
                source.is_empty() || destination.is_empty() || destination == "/compose.yml";
            (!skipped).then_some(Replayed {
                source,
                destination,
                options: mount.options(),
            })
        })
    }

    /// 是否挂载了 `socket`，也可能挂的是它所在的目录。`/var/run` 就是 `/run`。
    pub fn has_mounted(&self, socket: &Path) -> bool {
        let actual = |path: &Path| match path.strip_prefix("/var/run") {
            Ok(rest) => Path::new("/run").join(rest),
            Err(_) => path.to_owned(),
        };
        let mut mounts = self.mounts.iter();
        mounts.any(|mount| {
            let destination = actual(Path::new(&mount.destination));
            !mount.destination.is_empty() && actual(socket).starts_with(destination)
        })
    }

    pub fn named_volumes(&self) -> impl Iterator<Item = &str> {
        let volumes = self.mounts.iter().filter(|mount| mount.kind == "volume");
        volumes
            .map(|mount| mount.name.as_str())
            .filter(|name| !name.is_empty())
    }

    /// 环境变量。`COMPOSE_FILE` 是旧版更新器留下的。
    pub fn environment(&self) -> impl Iterator<Item = &String> {
        let built_in = self.defaults.get("Env").and_then(Value::as_array);
        let is_built_in = move |variable: &str| {
            let mut built_in = built_in.into_iter().flatten();
            built_in.any(|default| default == variable)
        };
        let variables = self.settings.env.iter();
        variables.filter(move |variable| {
            !variable.starts_with("COMPOSE_FILE=") && !is_built_in(variable)
        })
    }

    /// 用户加的标签。
    pub fn labels(&self) -> impl Iterator<Item = (&String, &Value)> {
        let built_in = self.defaults.get("Labels");
        let labels = self.settings.labels.iter();
        labels.filter(move |(key, value)| {
            built_in.and_then(|labels| labels.get(key.as_str())) != Some(value)
        })
    }

    /// `[主机地址:][主机端口:]容器端口[/协议]`。
    pub fn ports(&self) -> Vec<String> {
        let mut ports = Vec::new();
        for (port, bindings) in &self.host.port_bindings {
            let port = port.strip_suffix("/tcp").unwrap_or(port);
            for binding in bindings.as_array().into_iter().flatten() {
                let text = |key: &str| binding[key].as_str().unwrap_or_default();
                let (address, host_port) = (text("HostIp"), text("HostPort"));
                ports.push(match (address, host_port) {
                    ("", "") => port.to_owned(),
                    ("", _) => format!("{host_port}:{port}"),
                    _ if address.contains(':') => format!("[{address}]:{host_port}:{port}"),
                    _ => format!("{address}:{host_port}:{port}"),
                });
            }
        }
        ports
    }

    /// `主机设备:容器设备[:权限]`，以及 CDI 设备名。
    pub fn devices(&self) -> impl Iterator<Item = String> + '_ {
        let requests = list(self.host.rest.get("DeviceRequests"));
        let named = requests.filter(|request| request["Driver"] == "cdi");
        let named = named.flat_map(|request| list(request.get("DeviceIDs")).map(plain));
        let devices = self.host.devices.iter();
        devices
            .filter(|device| !device.path_on_host.is_empty())
            .map(|device| {
                let host = &device.path_on_host;
                let inside = match device.path_in_container.as_str() {
                    "" => host,
                    inside => inside,
                };
                match device.cgroup_permissions.as_str() {
                    "" | "rwm" => format!("{host}:{inside}"),
                    permissions => format!("{host}:{inside}:{permissions}"),
                }
            })
            .chain(named)
    }

    pub fn groups(&self) -> impl Iterator<Item = String> + '_ {
        self.host.group_add.iter().map(plain)
    }

    /// 不是默认网络时的网络名。
    pub fn network(&self) -> Option<&str> {
        let network = self.primary_network();
        (network != BRIDGE).then_some(network)
    }

    /// 创建容器时接入的网络。创建后可能又断开了，那就取现有的第一个。
    pub fn primary_network(&self) -> &str {
        let mode = match self.host.network_mode.as_str() {
            "" | "default" => BRIDGE,
            mode => mode,
        };
        if self.networks.contains_key(mode) || mode.starts_with("container:") {
            return mode;
        }
        self.networks.keys().next().map_or(mode, String::as_str)
    }
}

fn as_text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// 字符串原样，其他值写成 JSON。
pub fn plain(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}
