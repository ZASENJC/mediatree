//! DockerHub `latest` 镜像的版本，用来提醒维护者镜像没有跟上发布。

use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::Timestamp;
use mt_net::NetError;
use serde::Serialize;
use serde_json::Value;

use crate::releases::{Tier, VersionEntry};
use crate::remote::{explain, Remote};
use crate::version::{bare, Weight};

const TAG_API: &str = "https://hub.docker.com/v2/repositories/zasenjc/mediatree/tags/latest";
const TOKEN_API: &str = "https://auth.docker.io/token?service=registry.docker.io&scope=repository%3Azasenjc%2Fmediatree%3Apull";
const REGISTRY: &str = "https://registry-1.docker.io/v2/zasenjc/mediatree";
const MANIFEST_TYPES: &str = "application/vnd.oci.image.index.v1+json, \
    application/vnd.docker.distribution.manifest.list.v2+json, \
    application/vnd.oci.image.manifest.v1+json, \
    application/vnd.docker.distribution.manifest.v2+json";
const LABELS: [&str; 3] = [
    "org.opencontainers.image.version",
    "org.label-schema.version",
    "mediatree.version",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct Baseline {
    pub version: String,
    pub display_version: String,
    pub published_at: String,
    pub html_url: String,
    pub source: String,
    pub status: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

/// 没有问到版本时，第二项是给用户看的原因。
pub async fn fetch(remote: &Remote) -> (Baseline, Option<String>) {
    let mut found = Baseline {
        version: String::new(),
        display_version: "latest".to_owned(),
        published_at: String::new(),
        html_url: "https://hub.docker.com/r/zasenjc/mediatree/tags?name=latest".to_owned(),
        source: "dockerhub-latest".to_owned(),
        status: "unknown".to_owned(),
        reason: String::new(),
        digest: None,
    };
    let mut failure = None;
    match remote.json(TAG_API, &[]).await {
        Ok(tag) => {
            found.published_at = text(&tag, "last_updated");
            found.digest = Some(text(&tag, "digest"));
        }
        Err(error) => {
            found.reason = format!("DockerHub latest 元数据读取失败: {error}");
            failure = Some(explain("DockerHub", &error));
        }
    }
    match image_version(remote).await {
        Ok(version) if !version.is_empty() => {
            found.version = version;
            found.status = "ok".to_owned();
            failure = None;
        }
        Ok(_) if found.reason.is_empty() => {
            found.reason = "DockerHub latest 镜像未提供版本基线 label。".to_owned();
        }
        Ok(_) => {}
        Err(error) => {
            found.reason = format!("DockerHub latest 基线读取失败: {error}");
            tracing::warn!(reason = found.reason, "cannot read the published image");
            failure = Some(explain("DockerHub", &error));
        }
    }
    (found, failure)
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

async fn image_version(remote: &Remote) -> Result<String, NetError> {
    let token = text(&remote.json(TOKEN_API, &[]).await?, "token");
    if token.is_empty() {
        return Ok(String::new());
    }
    let bearer = format!("Bearer {token}");
    let read = |reference: String, accept: &'static str| {
        let bearer = &bearer;
        async move {
            let headers = [("accept", accept), ("authorization", bearer.as_str())];
            remote
                .json(&format!("{REGISTRY}/{reference}"), &headers)
                .await
        }
    };
    let mut manifest = read("manifests/latest".to_owned(), MANIFEST_TYPES).await?;
    if let Some(platforms) = manifest["manifests"].as_array().filter(|it| !it.is_empty()) {
        let digest = text(preferred(platforms), "digest");
        if digest.is_empty() {
            return Ok(String::new());
        }
        manifest = read(format!("manifests/{digest}"), MANIFEST_TYPES).await?;
    }
    let digest = text(&manifest["config"], "digest");
    if digest.is_empty() {
        return Ok(String::new());
    }
    let config = read(format!("blobs/{digest}"), "application/octet-stream").await?;
    Ok(labelled_version(&config["config"]))
}

/// 各平台的镜像版本相同，取一个常见的即可。
fn preferred(platforms: &[Value]) -> &Value {
    let on = |os: &str, architecture: Option<&str>| {
        platforms.iter().find(|manifest| {
            let platform = &manifest["platform"];
            platform["os"] == os && architecture.is_none_or(|it| platform["architecture"] == it)
        })
    };
    on("linux", Some("amd64"))
        .or_else(|| on("linux", Some("arm64")))
        .or_else(|| on("linux", None))
        .unwrap_or(&platforms[0])
}

fn labelled_version(config: &Value) -> String {
    let clean = |value: &str| {
        let version = value.trim();
        let unnamed = ["", "latest", "unknown"].contains(&version.to_lowercase().as_str());
        (!unnamed).then(|| bare(version).to_owned())
    };
    let labels = LABELS.iter().map(|label| &config["Labels"][*label]);
    let environment = config["Env"].as_array().into_iter().flatten();
    labels
        .filter_map(Value::as_str)
        .find_map(clean)
        .or_else(|| {
            environment
                .filter_map(Value::as_str)
                .filter_map(|variable| variable.strip_prefix("MEDIATREE_VERSION="))
                .find_map(clean)
        })
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncWarning {
    #[serde(rename = "type")]
    kind: &'static str,
    severity: &'static str,
    release_version: String,
    release_display_version: String,
    release_published_at: String,
    dockerhub_latest_version: String,
    dockerhub_latest_updated_at: String,
    evidence: &'static str,
    message: String,
    action: String,
}

/// 最新的应用包发布比 DockerHub `latest` 新时的提醒。
pub fn sync_warning(latest: &VersionEntry, hub: &Baseline) -> Option<SyncWarning> {
    let release = bare(&latest.version);
    if latest.update_type != Tier::AppPackage || release.is_empty() {
        return None;
    }
    let image = bare(&hub.version);
    let (outdated, evidence) = if image.is_empty() {
        let times = time(&latest.published_at).zip(time(&hub.published_at));
        (times.is_some_and(|(ours, hub)| ours > hub), "timestamp")
    } else {
        (Weight::of(release) > Weight::of(image), "version")
    };
    let shown = if image.is_empty() {
        "未知基线"
    } else {
        image
    };
    let display = if latest.display_version.is_empty() {
        release
    } else {
        &latest.display_version
    };
    outdated.then(|| SyncWarning {
        kind: "dockerhub-latest-outdated",
        severity: "warning",
        release_version: release.to_owned(),
        release_display_version: display.to_owned(),
        release_published_at: latest.published_at.clone(),
        dockerhub_latest_version: image.to_owned(),
        dockerhub_latest_updated_at: hub.published_at.clone(),
        evidence,
        message: format!(
            "GitHub 最新应用包 release {display} 已发布，但 DockerHub latest 仍指向 {shown}。新安装用户可能还拿不到这个版本。"
        ),
        action: format!(
            "请维护者在本地执行 scripts/push-docker-release.sh {release}，刷新 zasenjc/mediatree:latest。"
        ),
    })
}

/// 没有时区的时间按 UTC。
fn time(text: &str) -> Option<Timestamp> {
    let text = text.trim();
    text.parse().ok().or_else(|| {
        let civil: DateTime = text.parse().ok()?;
        TimeZone::UTC.to_timestamp(civil).ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 右边是 Python `_parse_remote_timestamp` 的结果，单位微秒。
    #[test]
    fn upstream_times_are_read_like_python() {
        for (text, expected) in [
            ("2026-06-08T00:00:00Z", Some(1_780_876_800_000_000)),
            (" 2026-05-13T17:47:05.912314Z ", Some(1_778_694_425_912_314)),
            ("2026-05-13T17:47:05.9Z", Some(1_778_694_425_900_000)),
            ("2026-06-08T08:00:00+08:00", Some(1_780_876_800_000_000)),
            ("2026-06-07T19:00:00-05:00", Some(1_780_876_800_000_000)),
            ("2026-06-08T00:00:00", Some(1_780_876_800_000_000)),
            ("2026-06-08 01:02:03", Some(1_780_880_523_000_000)),
            ("2026-06-08", Some(1_780_876_800_000_000)),
            ("", None),
            ("latest", None),
            ("2026-13-01T00:00:00Z", None),
            ("2026-06-08T00:00:00+99:00", None),
        ] {
            let read = time(text).map(Timestamp::as_microsecond);
            assert_eq!(read, expected, "{text:?}");
        }
    }
}
