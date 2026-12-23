//! 用当前容器的配置生成创建新容器的命令。Compose 建的也一样：标签照抄，Compose 仍然认得它。

use super::container::{plain, Container};
use super::networks::connects;
use super::options::Options;
use crate::redact::quote;

const REPOSITORY: &str = "zasenjc/mediatree";

pub fn image(tag: &str) -> String {
    format!("{REPOSITORY}:{tag}")
}

/// 能否确定用户写的是 `latest`。
pub fn uses_latest(container: &Container) -> bool {
    let written = container.settings.rest.get("Image");
    let written = written.and_then(|image| image.as_str());
    written.is_some_and(|written| written == REPOSITORY || written == image("latest"))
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

/// 告诉用户怎样用自己的 Compose 文件做 `steps`，参数是 `docker compose` 和选项。
pub fn with_compose(container: &Container, steps: impl Fn(&str) -> String) -> Option<String> {
    let label = |key: &str| container.label(&format!("com.docker.compose.project.{key}"));
    let mut compose = format!("docker compose -p {}", quote(container.compose_project()?));
    let (directory, files) = (label("working_dir"), label("config_files"));
    // 旧版更新器用的文件在助手容器里，已经没有了。
    if directory.is_empty() || files.is_empty() || files == "/tmp/c.yml" {
        let steps = steps(&compose);
        return Some(format!("在宿主机进入放 Compose 文件的目录，执行：{steps}"));
    }
    for file in files.split(',') {
        compose += &format!(" -f {}", quote(file));
    }
    let (directory, steps) = (quote(directory), steps(&compose));
    Some(format!("在宿主机执行：cd {directory} && {steps}"))
}

/// 不能自动更新时怎样手动更新。`also` 是执行 `docker run` 的命令时还要做的事。
pub fn manual_advice(container: &Container, image: &str, also: &str) -> String {
    let service = quote(container.compose_service());
    let steps = with_compose(container, |compose| {
        format!("{compose} pull {service} && {compose} up -d")
    });
    match steps {
        Some(steps) => format!("请先把 Compose 文件里的镜像改成要更新的版本，再{steps}"),
        None => {
            let command = manual_command(container, image);
            format!("请在宿主机执行下面的命令，{also}：{command}")
        }
    }
}

/// `docker run` 建的容器不能自动更新时给用户照抄的命令。环境变量里有密码，先存进文件，不显示出来。
pub fn manual_command(container: &Container, image: &str) -> String {
    let name = quote(&container.name);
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
        // 否则旧容器在 Docker 重启后可能抢先启动。
        format!("docker update --restart no {name}"),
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
