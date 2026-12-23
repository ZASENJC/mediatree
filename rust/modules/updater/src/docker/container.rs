//! 从 `docker inspect` 读出当前容器的配置。
//!
//! 重建容器时只会带上这里读到的内容，漏掉一项，用户就会在更新后丢掉它。

use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq)]
pub struct Container {
    pub name: String,
    /// 正在使用的镜像的 ID，回滚时用它。
    pub image: String,
    pub settings: Settings,
    pub host: HostSettings,
    pub mounts: Vec<Mount>,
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
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct RestartPolicy {
    pub name: String,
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
    image: String,
    #[serde(default)]
    config: Settings,
    #[serde(default)]
    host_config: HostSettings,
    #[serde(default, deserialize_with = "or_default")]
    mounts: Vec<Mount>,
}

/// 要重新挂载的一项。具名卷的 `source` 是卷名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Replayed<'a> {
    pub source: &'a str,
    pub destination: &'a str,
    pub mode: &'a str,
}

impl std::fmt::Display for Replayed<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}:{}", self.source, self.destination)?;
        match self.mode {
            "" | "rw" => Ok(()),
            mode => write!(formatter, ":{mode}"),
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
            image: found.image,
            settings: found.config,
            host: found.host_config,
            mounts: found.mounts,
        })
    }

    fn label(&self, name: &str) -> &str {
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
                mode: &mount.mode,
            })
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
        let variables = self.settings.env.iter();
        variables.filter(|variable| !variable.starts_with("COMPOSE_FILE="))
    }

    /// `[主机地址:]主机端口:容器端口`。
    pub fn ports(&self) -> Vec<String> {
        let mut ports = Vec::new();
        for (port, bindings) in &self.host.port_bindings {
            let port = port.split('/').next().unwrap_or_default();
            for binding in bindings.as_array().into_iter().flatten() {
                let text = |key: &str| binding[key].as_str().unwrap_or_default();
                let (address, host_port) = (text("HostIp"), text("HostPort"));
                ports.push(if address.is_empty() {
                    format!("{host_port}:{port}")
                } else {
                    format!("{address}:{host_port}:{port}")
                });
            }
        }
        ports
    }

    /// `主机设备:容器设备[:权限]`。
    pub fn devices(&self) -> impl Iterator<Item = String> + '_ {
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
    }

    pub fn groups(&self) -> impl Iterator<Item = String> + '_ {
        self.host.group_add.iter().map(plain)
    }

    /// 不是默认网络时的网络名。
    pub fn network(&self) -> Option<&str> {
        let network = self.host.network_mode.as_str();
        (!["", "bridge", "default"].contains(&network)).then_some(network)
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
