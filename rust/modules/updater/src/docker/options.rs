//! 其余的容器设置：一处同时给出 `docker create` 的参数和 Compose 的字段。
//!
//! 这里不认识、又不是默认值的设置都算“不能保留”，有一项就不能自动更新。

use serde_json::{Map, Value};

use super::container::{plain, Container};
use super::networks;
use super::replay::yaml;

/// `docker inspect` 的字段、`docker create` 的参数、Compose 的字段。
type Option3 = (&'static str, &'static str, &'static str);

const HOST_VALUES: [Option3; 18] = [
    ("Memory", "--memory", "mem_limit"),
    (
        "MemoryReservation",
        "--memory-reservation",
        "mem_reservation",
    ),
    ("MemorySwap", "--memory-swap", "memswap_limit"),
    ("MemorySwappiness", "--memory-swappiness", "mem_swappiness"),
    ("NanoCpus", "--cpus", "cpus"),
    ("CpuShares", "--cpu-shares", "cpu_shares"),
    ("CpuPeriod", "--cpu-period", "cpu_period"),
    ("CpuQuota", "--cpu-quota", "cpu_quota"),
    ("CpusetCpus", "--cpuset-cpus", "cpuset"),
    ("PidsLimit", "--pids-limit", "pids_limit"),
    ("ShmSize", "--shm-size", "shm_size"),
    ("ReadonlyRootfs", "--read-only", "read_only"),
    ("OomScoreAdj", "--oom-score-adj", "oom_score_adj"),
    ("IpcMode", "--ipc", "ipc"),
    ("PidMode", "--pid", "pid"),
    ("UsernsMode", "--userns", "userns_mode"),
    ("CgroupnsMode", "--cgroupns", "cgroup"),
    ("Runtime", "--runtime", "runtime"),
];
const HOST_LISTS: [Option3; 6] = [
    ("CapDrop", "--cap-drop", "cap_drop"),
    ("Dns", "--dns", "dns"),
    ("DnsOptions", "--dns-option", "dns_opt"),
    ("DnsSearch", "--dns-search", "dns_search"),
    (
        "DeviceCgroupRules",
        "--device-cgroup-rule",
        "device_cgroup_rules",
    ),
    ("Sysctls", "--sysctl", "sysctls"),
];
const CONFIG_VALUES: [Option3; 5] = [
    ("Hostname", "--hostname", "hostname"),
    ("Domainname", "--domainname", "domainname"),
    ("Tty", "--tty", "tty"),
    ("OpenStdin", "--interactive", "stdin_open"),
    ("StopSignal", "--stop-signal", "stop_signal"),
];
/// 由别处处理，或只与创建那一刻有关。`Volumes` 里的卷都在 `Mounts` 里。
const ELSEWHERE: [&str; 17] = [
    "ArgsEscaped",
    "AttachStderr",
    "AttachStdin",
    "AttachStdout",
    "Binds",
    "ConsoleSize",
    "ContainerIDFile",
    "DeviceRequests",
    "ExposedPorts",
    "Healthcheck",
    "Image",
    "MacAddress",
    "Mounts",
    "StdinOnce",
    "Tmpfs",
    "Ulimits",
    "Volumes",
];
/// 正常情况下从不为空，`--security-opt systempaths=unconfined` 会把它们清空。
const PROTECTED_PATHS: [&str; 2] = ["MaskedPaths", "ReadonlyPaths"];

#[derive(Debug, Default)]
pub struct Options {
    pub arguments: Vec<String>,
    /// 服务下的各行，已经缩进。
    pub compose: Vec<String>,
    /// 不能保留的设置，用 `docker inspect` 里的名字。
    pub unsupported: Vec<String>,
}

impl Options {
    pub fn of(container: &Container) -> Self {
        let mut options = Self::default();
        let (config, host) = (&container.settings.rest, &container.host.rest);
        for option in HOST_VALUES {
            options.value(option, host.get(option.0));
        }
        for option in HOST_LISTS {
            options.list(option.1, option.2, items(host.get(option.0)));
        }
        for option in CONFIG_VALUES {
            let set = config.get(option.0).filter(|value| {
                container.defaults.get(option.0) != Some(value) && *value != container.short_id()
            });
            // 共用别的容器的网络时，主机名也是那个容器的，不能另设。
            let shared = container.primary_network().starts_with("container:");
            options.value(option, set.filter(|_| option.0 != "Hostname" || !shared));
        }
        options.tmpfs(host);
        options.ulimits(host.get("Ulimits"));
        options.graphics(host.get("DeviceRequests"));
        options.exposed(container);
        options.health(container);
        networks::add(&mut options, container);
        options.refuse_the_rest(container);
        options
    }

    fn argument(&mut self, flag: &str, value: impl Into<String>) {
        self.arguments.extend([flag.to_owned(), value.into()]);
    }

    pub fn line(&mut self, line: impl Into<String>) {
        self.compose.push(line.into());
    }

    fn value(&mut self, (key, flag, field): Option3, value: Option<&Value>) {
        let Some(value) = value.filter(|value| !is_default(key, value)) else {
            return;
        };
        let value = match (key, value.as_f64()) {
            ("NanoCpus", Some(nanos)) => (nanos / 1e9).into(),
            _ => value.clone(),
        };
        if value == true {
            self.arguments.push(flag.to_owned());
        } else {
            self.argument(flag, plain(&value));
        }
        self.line(format!("    {field}: {}", yaml(&value)));
    }

    pub fn list(&mut self, flag: &str, field: &str, items: Vec<String>) {
        if !items.is_empty() {
            self.line(format!("    {field}:"));
        }
        for item in items {
            self.line(format!("      - {}", yaml(&item.as_str().into())));
            self.argument(flag, item);
        }
    }

    /// `--tmpfs` 与 `--mount type=tmpfs` 效果相同，都写成前者。
    fn tmpfs(&mut self, host: &Map<String, Value>) {
        let short = host.get("Tmpfs").and_then(Value::as_object);
        let mut found: Vec<_> = short
            .into_iter()
            .flatten()
            .map(|(path, options)| (path.clone(), plain(options)))
            .collect();
        for mount in list(host.get("Mounts")).filter(|mount| mount["Type"] == "tmpfs") {
            let settings = &mount["TmpfsOptions"];
            let size = settings["SizeBytes"].as_u64();
            let mode = settings["Mode"].as_u64().filter(|mode| *mode != 0);
            let options = [
                size.map(|size| format!("size={size}")),
                mode.map(|mode| format!("mode={mode:o}")),
            ];
            let options: Vec<_> = options.into_iter().flatten().collect();
            found.push((plain(&mount["Target"]), options.join(",")));
        }
        let join = |(path, options): (String, String)| match options.as_str() {
            "" => path,
            _ => format!("{path}:{options}"),
        };
        self.list("--tmpfs", "tmpfs", found.into_iter().map(join).collect());
    }

    fn ulimits(&mut self, limits: Option<&Value>) {
        for (index, limit) in list(limits).enumerate() {
            let (name, soft, hard) = (plain(&limit["Name"]), &limit["Soft"], &limit["Hard"]);
            if index == 0 {
                self.line("    ulimits:");
            }
            self.line(format!("      {name}: {{ soft: {soft}, hard: {hard} }}"));
            self.argument("--ulimit", format!("{name}={soft}:{hard}"));
        }
    }

    /// `--gpus`。CDI 设备不在这里，见 [`Container::devices`]。
    fn graphics(&mut self, requests: Option<&Value>) {
        let mut lines = Vec::new();
        for request in list(requests).filter(|request| request["Driver"] != "cdi") {
            let (driver, count) = (plain(&request["Driver"]), &request["Count"]);
            let ids: Vec<_> = list(request.get("DeviceIDs")).map(plain).collect();
            let kinds: Vec<_> = list(request["Capabilities"].get(0)).map(plain).collect();
            let mut fields = Vec::new();
            if !driver.is_empty() {
                fields.push(format!("driver={driver}"));
                lines.push(format!("driver: {}", yaml(&request["Driver"])));
            }
            if ids.is_empty() {
                fields.push(format!("count={count}"));
                lines.push(format!("count: {count}"));
            } else {
                fields.push(format!("device={}", ids.join(",")));
                lines.push(format!("device_ids: {}", yaml(&request["DeviceIDs"])));
            }
            // `gpu` 由命令行自己加上。
            let extra: Vec<_> = kinds.into_iter().filter(|kind| kind != "gpu").collect();
            if !extra.is_empty() {
                fields.push(format!("capabilities={}", extra.join(",")));
            }
            lines.push(format!(
                "capabilities: {}",
                yaml(&request["Capabilities"][0])
            ));
            // 参数是一行 CSV，带逗号的字段要用引号括起来。
            let fields: Vec<_> = fields.iter().map(|field| format!("\"{field}\"")).collect();
            self.argument("--gpus", fields.join(","));
            for (index, line) in lines.drain(..).enumerate() {
                if index == 0 && !self.compose.iter().any(|line| line == "    deploy:") {
                    let parents = ["deploy:", "resources:", "reservations:", "devices:"];
                    for (depth, parent) in parents.iter().enumerate() {
                        self.line(format!("{}{parent}", " ".repeat(4 + depth * 2)));
                    }
                }
                let bullet = if index == 0 { "- " } else { "  " };
                self.line(format!("            {bullet}{line}"));
            }
        }
        let odd = |request: &Value| {
            !is_empty(&request["Options"]) || list(request.get("Capabilities")).count() > 1
        };
        if list(requests).any(odd) {
            self.unsupported
                .push("HostConfig.DeviceRequests".to_owned());
        }
    }

    /// 只声明、不映射的端口。
    fn exposed(&mut self, container: &Container) {
        let ports = |config: &Map<String, Value>| {
            let ports = config.get("ExposedPorts").and_then(Value::as_object);
            ports
                .into_iter()
                .flat_map(Map::keys)
                .cloned()
                .collect::<Vec<_>>()
        };
        let built_in = ports(&container.defaults);
        let mut declared = ports(&container.settings.rest);
        declared.retain(|port| {
            !built_in.contains(port) && !container.host.port_bindings.contains_key(port)
        });
        self.list("--expose", "expose", declared);
    }

    /// 与镜像自带的健康检查逐项比较，只写用户改过的。
    fn health(&mut self, container: &Container) {
        let part = |config: &Map<String, Value>, key: &str| {
            let value = config.get("Healthcheck").and_then(|health| health.get(key));
            value.filter(|value| !is_empty(value)).cloned()
        };
        let changed = |key: &str| {
            let value = part(&container.settings.rest, key)?;
            (Some(&value) != part(&container.defaults, key).as_ref()).then_some(value)
        };
        let mut lines = Vec::new();
        if let Some(test) = changed("Test") {
            let words: Vec<_> = list(Some(&test)).map(plain).collect();
            match words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["NONE"] => self.arguments.push("--no-healthcheck".to_owned()),
                ["CMD-SHELL", command] => self.argument("--health-cmd", command),
                // `docker create` 没有对应的参数。
                _ if container.compose_project().is_none() => {
                    self.unsupported.push("Config.Healthcheck".to_owned());
                }
                _ => {}
            }
            lines.push(format!("      test: {}", yaml(&test)));
        }
        for (key, flag, field) in [
            ("Interval", "--health-interval", "interval"),
            ("Timeout", "--health-timeout", "timeout"),
            ("StartPeriod", "--health-start-period", "start_period"),
            ("StartInterval", "--health-start-interval", "start_interval"),
        ] {
            if let Some(value) = changed(key) {
                self.argument(flag, format!("{value}ns"));
                lines.push(format!("      {field}: {value}ns"));
            }
        }
        if let Some(retries) = changed("Retries") {
            self.argument("--health-retries", retries.to_string());
            lines.push(format!("      retries: {retries}"));
        }
        if !lines.is_empty() {
            self.line("    healthcheck:");
            self.compose.extend(lines);
        }
    }

    fn refuse_the_rest(&mut self, container: &Container) {
        let known = |key: &str, table: &[Option3]| {
            ELSEWHERE.contains(&key) || table.iter().any(|option| option.0 == key)
        };
        for (key, value) in &container.settings.rest {
            let built_in = container.defaults.get(key) == Some(value);
            if !built_in && !is_empty(value) && !known(key, &CONFIG_VALUES) {
                self.unsupported.push(format!("Config.{key}"));
            }
        }
        for (key, value) in &container.host.rest {
            let refused = if PROTECTED_PATHS.contains(&key.as_str()) {
                is_empty(value) && !container.host.privileged
            } else {
                !is_empty(value) && !known(key, &HOST_VALUES) && !known(key, &HOST_LISTS)
            };
            if refused {
                self.unsupported.push(format!("HostConfig.{key}"));
            }
        }
        for mount in list(container.host.rest.get("Mounts")) {
            self.refuse_mount_details(mount);
        }
        for mount in &container.mounts {
            let paths = [&mount.source, &mount.destination];
            // `-v` 用冒号分隔，路径里有冒号就写不出来。
            let known = ["bind", "volume", "tmpfs"].contains(&mount.kind.as_str());
            if !known || paths.iter().any(|path| path.contains(':')) {
                self.unsupported
                    .push(format!("Mounts {}", mount.destination));
            }
        }
    }

    /// `--mount` 的细项。卷已经建好，创建时用的驱动参数和标签不用再给。
    fn refuse_mount_details(&mut self, mount: &Value) {
        for (options, known) in [
            ("BindOptions", ["Propagation", "CreateMountpoint"]),
            ("VolumeOptions", ["DriverConfig", "Labels"]),
            ("TmpfsOptions", ["SizeBytes", "Mode"]),
        ] {
            for (key, value) in mount[options].as_object().into_iter().flatten() {
                if !known.contains(&key.as_str()) && !is_empty(value) {
                    let target = plain(&mount["Target"]);
                    self.unsupported.push(format!("{options}.{key} {target}"));
                }
            }
        }
    }
}

/// 列表里的各项。映射写成 `键=值`。
fn items(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Object(map)) => map
            .iter()
            .map(|(key, value)| format!("{key}={}", plain(value)))
            .collect(),
        value => list(value).map(plain).collect(),
    }
}

pub fn list(value: Option<&Value>) -> impl Iterator<Item = &Value> {
    value.and_then(Value::as_array).into_iter().flatten()
}

/// Docker 用来表示“没有设置”的值。
pub fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(on) => !on,
        Value::Number(number) => number.as_f64() == Some(0.0),
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
    }
}

fn is_default(key: &str, value: &Value) -> bool {
    is_empty(value)
        || match key {
            "ShmSize" => *value == 64 * 1024 * 1024,
            "MemorySwappiness" => *value == -1,
            "IpcMode" => value == "private" || value == "shareable",
            "CgroupnsMode" => value == "private",
            "Runtime" => value == "runc",
            _ => false,
        }
}
