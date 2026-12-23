//! 用当前容器的配置生成新容器：Compose 文件，或 `docker create` 的参数。

use serde_json::Value;

use super::container::{plain, Container};
use super::networks::connects;
use super::options::Options;
use crate::redact::quote;

const REPOSITORY: &str = "zasenjc/mediatree";

pub fn image(tag: &str) -> String {
    format!("{REPOSITORY}:{tag}")
}

/// JSON 也是 YAML。Compose 会把 `$` 当作变量，字面的要写两个。
pub fn yaml(value: &Value) -> String {
    value.to_string().replace('$', "$$")
}

fn quoted(text: impl AsRef<str>) -> String {
    yaml(&text.as_ref().into())
}

/// 有这一行时，网络逐个写在 `networks` 里。
const NETWORKS: &str = "    networks:";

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

    fn external(&mut self, key: &str, names: Vec<&str>) {
        if !names.is_empty() {
            self.line(format!("\n{key}:"));
        }
        for name in names {
            self.line(format!("  {}:\n    external: true", quoted(name)));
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
    let options = Options::of(container);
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
    yaml.field("restart", &host.restart_policy.to_string());
    if !host.port_bindings.is_empty() {
        yaml.line("    ports:");
        for port in container.ports() {
            yaml.line(format!("      - \"{port}\""));
        }
    }
    let mounts = container.replayed_mounts();
    yaml.list("volumes", mounts.map(|mount| quoted(mount.to_string())));
    yaml.list("environment", container.environment().map(quoted));
    let network = container.primary_network();
    if options.compose.iter().any(|line| line == NETWORKS) {
        // 已经逐个写在 `networks` 里。
    } else if container.network().is_some() || !container.networks.is_empty() {
        yaml.field("network_mode", network);
    }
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
    // Compose 自己的标签由它重新加上。
    let labels = container.labels();
    let labels: Vec<_> = labels
        .filter(|(key, _)| !key.starts_with("com.docker.compose."))
        .collect();
    if !labels.is_empty() {
        yaml.line("    labels:");
    }
    for (key, value) in labels {
        yaml.line(format!("      {}: {}", quoted(key), quoted(plain(value))));
    }
    let networked = options.compose.iter().any(|line| line == NETWORKS);
    yaml.0.extend(options.compose);

    // 不在顶层声明，`docker compose up` 会直接报错；`external` 保证用的是原来的卷和网络。
    let networks = container.networks.keys().map(String::as_str);
    yaml.external("volumes", container.named_volumes().collect());
    yaml.external("networks", networks.filter(|_| networked).collect());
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

/// 创建新容器的命令，含真实的环境变量，写日志前必须脱敏。
pub fn create_command(container: &Container, name: &str, image: &str) -> Vec<String> {
    command(container, &["docker", "create"], name, image)
}

/// 不能自动更新时给用户照抄的命令。环境变量里有密码，先存进文件，不显示出来。
pub fn manual_command(container: &Container, image: &str) -> String {
    let name = quote(&container.name);
    if let Some(project) = container.compose_project() {
        let label = |key: &str| container.label(&format!("com.docker.compose.project.{key}"));
        let mut compose = format!("docker compose -p {}", quote(project));
        // 上一次自动更新用的文件在助手容器里，已经没有了。
        let files = label("config_files").split(',');
        for file in files.filter(|file| !file.is_empty() && !file.starts_with("/tmp/")) {
            compose += &format!(" -f {}", quote(file));
        }
        let (directory, service) = (label("working_dir"), quote(container.compose_service()));
        let directory = quote(if directory.is_empty() { "." } else { directory });
        return format!("cd {directory} && {compose} pull {service} && {compose} up -d {service}");
    }
    let variables = format!("{}.env", container.name);
    let mut without_variables = container.clone();
    without_variables.settings.env.clear();
    let start = ["docker", "run", "-d", "--env-file", &variables];
    let run = command(&without_variables, &start, &container.name, image);
    let mut steps = vec![
        format!("docker pull {image}"),
        format!(
            "docker inspect -f '{{{{range .Config.Env}}}}{{{{println .}}}}{{{{end}}}}' {name} > {}",
            quote(&variables)
        ),
        format!("docker stop {name}"),
        format!(
            "docker rename {name} {}",
            quote(&format!("{}_old", container.name))
        ),
    ];
    let shell = |command: &Vec<String>| {
        let parts: Vec<_> = command.iter().map(|part| quote(part)).collect();
        parts.join(" ")
    };
    steps.push(shell(&run));
    steps.extend(connects(container, &container.name).iter().map(shell));
    steps.join(" && ")
}

fn command(container: &Container, start: &[&str], name: &str, image: &str) -> Vec<String> {
    let (settings, host) = (&container.settings, &container.host);
    let log = &host.log_config;
    let assigned = |(key, value)| format!("{key}={}", plain(value));
    let mut command = Arguments(start.iter().map(|part| (*part).to_owned()).collect());
    command.option("--name", name);
    command.option("--restart", &host.restart_policy.to_string());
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
    // 管理工具靠标签认出容器。
    command.each("-l", container.labels().map(assigned));
    command.0.extend(Options::of(container).arguments);
    command.0.push(image.to_owned());
    command.0
}
