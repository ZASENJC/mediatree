//! 用当前容器的配置生成新容器：Compose 文件，或 `docker run` 的参数。

use super::container::{plain, Container};

const REPOSITORY: &str = "zasenjc/mediatree";

pub fn image(tag: &str) -> String {
    format!("{REPOSITORY}:{tag}")
}

/// YAML 双引号字符串。
fn quoted(text: impl AsRef<str>) -> String {
    let text = text.as_ref().replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{text}\"")
}

struct Yaml(Vec<String>);

impl Yaml {
    fn line(&mut self, line: impl Into<String>) {
        self.0.push(line.into());
    }

    /// 服务下的一个列表，没有内容时不写。
    fn list(&mut self, key: &str, items: impl IntoIterator<Item = String>) {
        let mut items = items.into_iter().peekable();
        if items.peek().is_some() {
            self.line(format!("    {key}:"));
        }
        for item in items {
            self.line(format!("      - {item}"));
        }
    }

    fn field(&mut self, key: &str, value: &str) {
        if !value.is_empty() {
            self.line(format!("    {key}: {}", quoted(value)));
        }
    }
}

/// 只含这一个服务的 Compose 文件，内容是真实的环境变量，不能写进日志。
pub fn compose_file(container: &Container, image: &str) -> String {
    let (settings, host) = (&container.settings, &container.host);
    let service = match (container.compose_service(), container.name.as_str()) {
        ("", "") => "mediatree",
        ("", name) => name,
        (service, _) => service,
    };
    let mut yaml = Yaml(Vec::new());
    yaml.line("services:");
    yaml.line(format!("  {service}:"));
    yaml.line(format!("    image: {image}"));
    yaml.field("container_name", &container.name);
    yaml.field("restart", &host.restart_policy.name);
    if !host.port_bindings.is_empty() {
        yaml.line("    ports:");
        for port in container.ports() {
            yaml.line(format!("      - \"{port}\""));
        }
    }
    let mounts = container.replayed_mounts();
    yaml.list("volumes", mounts.map(|mount| quoted(mount.to_string())));
    yaml.list("environment", container.environment().map(quoted));
    yaml.field("network_mode", container.network().unwrap_or_default());
    if host.privileged {
        yaml.line("    privileged: true");
    }
    yaml.list("cap_add", host.cap_add.iter().cloned());
    yaml.field("user", &settings.user);
    yaml.list("group_add", container.groups().map(quoted));
    yaml.list("security_opt", host.security_opt.iter().map(quoted));
    if host.init {
        yaml.line("    init: true");
    }
    if settings.stop_timeout != 0 {
        yaml.line(format!(
            "    stop_grace_period: \"{}s\"",
            settings.stop_timeout
        ));
    }
    yaml.list("devices", container.devices().map(quoted));
    yaml.list("extra_hosts", host.extra_hosts.iter().map(quoted));
    logging(&mut yaml, container);

    // 不在顶层声明具名卷，`docker compose up` 会直接报错；`external` 保证用的是原来的卷。
    let mut volumes = container.named_volumes().peekable();
    if volumes.peek().is_some() {
        yaml.line("");
        yaml.line("volumes:");
    }
    for volume in volumes {
        yaml.line(format!("  {}:", quoted(volume)));
        yaml.line("    external: true");
    }
    yaml.0.join("\n") + "\n"
}

fn logging(yaml: &mut Yaml, container: &Container) {
    let log = &container.host.log_config;
    if ["", "json-file"].contains(&log.driver.as_str()) && log.options.is_empty() {
        return;
    }
    yaml.line("    logging:");
    if !log.driver.is_empty() {
        yaml.line(format!("      driver: {}", quoted(&log.driver)));
    }
    if !log.options.is_empty() {
        yaml.line("      options:");
    }
    for (key, value) in &log.options {
        yaml.line(format!("        {key}: {}", quoted(plain(value))));
    }
}

struct Arguments(Vec<String>);

impl Arguments {
    fn each(&mut self, flag: &str, values: impl IntoIterator<Item = String>) {
        for value in values {
            self.0.extend([flag.to_owned(), value]);
        }
    }

    /// 值为空时不写。
    fn option(&mut self, flag: &str, value: &str) {
        self.each(flag, (!value.is_empty()).then(|| value.to_owned()));
    }

    fn switch(&mut self, flag: &str, on: bool) {
        self.0.extend(on.then(|| flag.to_owned()));
    }
}

/// `docker run` 的完整参数，含真实的环境变量，写日志前必须脱敏。
pub fn run_command(container: &Container, image: &str) -> Vec<String> {
    let (settings, host) = (&container.settings, &container.host);
    let log = &host.log_config;
    let assigned = |(key, value)| format!("{key}={}", plain(value));
    let mut command = Arguments(["docker", "run", "-d"].map(str::to_owned).into());
    command.option("--name", &container.name);
    command.option("--restart", &host.restart_policy.name);
    command.each("-p", container.ports());
    let mounts = container.replayed_mounts();
    command.each("-v", mounts.map(|mount| mount.to_string()));
    command.each("-e", container.environment().cloned());
    command.option("--network", container.network().unwrap_or_default());
    command.switch("--privileged", host.privileged);
    command.each("--cap-add", host.cap_add.iter().cloned());
    command.option("--user", &settings.user);
    command.each("--group-add", container.groups());
    command.each("--security-opt", host.security_opt.iter().cloned());
    command.switch("--init", host.init);
    let stop_timeout = (settings.stop_timeout != 0).then(|| settings.stop_timeout.to_string());
    command.each("--stop-timeout", stop_timeout);
    command.each("--device", container.devices());
    command.each("--add-host", host.extra_hosts.iter().cloned());
    if log.driver != "json-file" {
        command.option("--log-driver", &log.driver);
    }
    command.each("--log-opt", log.options.iter().map(assigned));
    // 保留全部标签，管理工具靠它们认出容器。
    command.each("-l", settings.labels.iter().map(assigned));
    command.0.push(image.to_owned());
    command.0
}
