//! 容器接入的网络：别名、固定地址，以及第一个以外的网络。

use serde_json::Value;

use super::container::{plain, Container};
use super::options::{is_empty, list, Options};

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

fn aliases(container: &Container, endpoint: &Value) -> Vec<String> {
    let mut aliases: Vec<_> = list(endpoint.get("Aliases")).map(plain).collect();
    // 旧版 Docker 把容器的短 ID 也列在这里。
    aliases.retain(|alias| alias != container.short_id());
    aliases
}

/// 别名与固定地址，键是 `docker create --network 名=值,…` 里的写法。
fn endpoint_settings(container: &Container, endpoint: &Value) -> Vec<(&'static str, String)> {
    let aliases = aliases(container, endpoint).into_iter();
    let mut found: Vec<_> = aliases.map(|alias| ("alias", alias)).collect();
    for (key, name) in [("IPv4Address", "ip"), ("IPv6Address", "ip6")] {
        let address = &endpoint["IPAMConfig"][key];
        if !is_empty(address) {
            found.push((name, plain(address)));
        }
    }
    found
}

/// 网卡地址。Docker 不说明它是用户指定的还是自动生成的，所以一律保留。旧版 Docker 由 IP
/// 算出来的除外，留着会与以后分到这个 IP 的容器相同；IP 固定时不会，用户也常这样写。
fn mac(endpoint: &Value) -> Option<String> {
    let address = plain(endpoint.get("MacAddress")?);
    let derived = endpoint["IPAddress"].as_str().map(|ip| {
        let octets = ip.split('.').filter_map(|part| part.parse::<u8>().ok());
        octets.fold("02:42".to_owned(), |mac, octet| {
            format!("{mac}:{octet:02x}")
        })
    });
    let fixed = !is_empty(&endpoint["IPAMConfig"]["IPv4Address"]);
    let kept = fixed || Some(&address) != derived.as_ref();
    (!address.is_empty() && kept).then_some(address)
}

/// 第一个以外的网络。
fn others(container: &Container) -> impl Iterator<Item = (&String, &Value)> {
    let primary = container.primary_network();
    let networks = container.networks.iter();
    networks.filter(move |(name, _)| *name != primary)
}

pub fn add(options: &mut Options, container: &Container) {
    if let Some(endpoint) = container.networks.get(container.primary_network()) {
        for (key, value) in endpoint_settings(container, endpoint) {
            let flag = if key == "alias" { "network-alias" } else { key };
            options.argument(&format!("--{flag}"), value);
        }
        if let Some(mac) = mac(endpoint) {
            options.argument("--mac-address", mac);
        }
    }
    // 其余网络的网卡地址只能在创建时指定，需要 Docker 25；更旧的 Docker 上没有要保留的。
    for (name, endpoint) in others(container) {
        let Some(mac) = mac(endpoint) else { continue };
        let settings = endpoint_settings(container, endpoint);
        let fields = [("name", name.clone()), ("mac-address", mac)];
        let fields = fields.into_iter().chain(settings);
        // 参数是一行 CSV。
        let fields: Vec<_> = fields
            .map(|(key, value)| format!("\"{key}={value}\""))
            .collect();
        options.argument("--network", fields.join(","));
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

/// 创建之后再接入剩下的网络：旧版 Docker 不能在创建时接入多个。
pub fn connects(container: &Container, name: &str) -> Vec<Vec<String>> {
    let left = others(container).filter(|(_, endpoint)| mac(endpoint).is_none());
    let command = |(network, endpoint): (&String, &Value)| {
        let mut command = ["docker", "network", "connect"].map(str::to_owned).to_vec();
        for (key, value) in endpoint_settings(container, endpoint) {
            command.extend([format!("--{key}"), value]);
        }
        command.extend([network.clone(), name.to_owned()]);
        command
    };
    left.map(command).collect()
}
