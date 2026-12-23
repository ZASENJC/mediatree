//! 容器接入的网络：别名、固定地址，以及第一个以外的网络。

use serde_json::Value;

use super::container::{plain, Container, BRIDGE};
use super::options::{is_empty, list, Options};
use super::replay::yaml;

/// 由 Docker 分配或算出来的内容，不是设置。
const ASSIGNED: [&str; 12] = [
    "Aliases",
    "DNSNames",
    "EndpointID",
    "Gateway",
    "GlobalIPv6Address",
    "GlobalIPv6PrefixLen",
    "IPAMConfig",
    "IPAddress",
    "IPPrefixLen",
    "IPv6Gateway",
    "MacAddress",
    "NetworkID",
];
const ADDRESSES: [(&str, &str, &str); 2] = [
    ("IPv4Address", "--ip", "ipv4_address"),
    ("IPv6Address", "--ip6", "ipv6_address"),
];

fn aliases(container: &Container, endpoint: &Value) -> Vec<String> {
    let mut aliases: Vec<_> = list(endpoint.get("Aliases")).map(plain).collect();
    // 旧版 Docker 把容器的短 ID 也列在这里。
    aliases.retain(|alias| alias != container.short_id());
    aliases
}

/// 别名与固定地址，用作 `docker create` 或 `docker network connect` 的参数。
fn arguments(container: &Container, endpoint: &Value, alias: &str) -> Vec<String> {
    let mut found = Vec::new();
    for name in aliases(container, endpoint) {
        found.extend([alias.to_owned(), name]);
    }
    for (key, flag, _) in ADDRESSES {
        let address = plain(&endpoint["IPAMConfig"][key]);
        if !["", "null"].contains(&address.as_str()) {
            found.extend([flag.to_owned(), address]);
        }
    }
    found
}

/// 网卡地址。Docker 不说明它是用户指定的还是自动生成的，所以一律保留；
/// 由 IP 算出来的除外（旧版 Docker），留着会与以后分到这个 IP 的容器相同。
fn mac(endpoint: &Value) -> Option<String> {
    let address = plain(endpoint.get("MacAddress")?);
    let derived = endpoint["IPAddress"].as_str().map(|ip| {
        let octets = ip.split('.').filter_map(|part| part.parse::<u8>().ok());
        octets.fold("02:42".to_owned(), |mac, octet| {
            format!("{mac}:{octet:02x}")
        })
    });
    (!address.is_empty() && Some(&address) != derived.as_ref()).then_some(address)
}

pub fn add(options: &mut Options, container: &Container) {
    let primary = container.primary_network();
    let custom = ![BRIDGE, "host", "none"].contains(&primary);
    if let Some(endpoint) = container.networks.get(primary) {
        let settings = arguments(container, endpoint, "--network-alias");
        options.arguments.extend(settings);
        if let Some(mac) = mac(endpoint) {
            options.arguments.extend(["--mac-address".to_owned(), mac]);
        }
        if custom {
            compose_networks(options, container, primary);
        }
    }
    // Compose 不能把服务同时接到默认的 `bridge` 和别的网络。
    if !custom && container.networks.len() > 1 && container.compose_project().is_some() {
        options
            .unsupported
            .push("NetworkSettings.Networks".to_owned());
    }
    for (name, endpoint) in &container.networks {
        let settings = endpoint.as_object().into_iter().flatten();
        let odd =
            settings.filter(|(key, value)| !ASSIGNED.contains(&key.as_str()) && !is_empty(value));
        let local = &endpoint["IPAMConfig"]["LinkLocalIPs"];
        let odd = odd.map(|(key, _)| key.as_str());
        for key in odd.chain((!is_empty(local)).then_some("LinkLocalIPs")) {
            options
                .unsupported
                .push(format!("NetworkSettings.Networks.{name}.{key}"));
        }
    }
}

fn compose_networks(options: &mut Options, container: &Container, primary: &str) {
    options.line("    networks:");
    // 这两个名字由 Compose 自动加上。
    let automatic = [container.name.as_str(), container.compose_service()];
    for (name, endpoint) in &container.networks {
        options.line(format!("      {}:", yaml(&name.as_str().into())));
        // 决定哪个是第一个网络。
        let priority = if name == primary { 1000 } else { 0 };
        options.line(format!("        priority: {priority}"));
        let mut names = aliases(container, endpoint);
        names.retain(|alias| !automatic.contains(&alias.as_str()));
        if !names.is_empty() {
            options.line(format!("        aliases: {}", yaml(&names.into())));
        }
        for (key, _, field) in ADDRESSES {
            let address = &endpoint["IPAMConfig"][key];
            if !is_empty(address) {
                options.line(format!("        {field}: {}", yaml(address)));
            }
        }
        if let Some(mac) = mac(endpoint) {
            options.line(format!("        mac_address: {}", yaml(&mac.into())));
        }
    }
}

/// 创建之后再接入其余网络：旧版 Docker 不能在创建时接入多个。
pub fn connects(container: &Container, name: &str) -> Vec<Vec<String>> {
    let primary = container.primary_network();
    let others = container
        .networks
        .iter()
        .filter(|(network, _)| *network != primary);
    let command = |(network, endpoint): (&String, &Value)| {
        let mut command = ["docker", "network", "connect"].map(str::to_owned).to_vec();
        command.extend(arguments(container, endpoint, "--alias"));
        command.extend([network.clone(), name.to_owned()]);
        command
    };
    others.map(command).collect()
}
