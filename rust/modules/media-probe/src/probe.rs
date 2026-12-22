use std::collections::HashMap;

use mt_proc::{Pool, Spec};
use serde::{Deserialize, Serialize};

/// `media.probe@1` 的响应体。`streams` 保持 ffprobe 的顺序，下标就是内嵌字幕的轨道号。
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(crate) struct Probe {
    pub(crate) duration: f64,
    pub(crate) streams: Vec<Stream>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(crate) struct Stream {
    pub(crate) index: i64,
    pub(crate) codec_type: String,
    pub(crate) codec_name: Option<String>,
    pub(crate) channels: i64,
    pub(crate) language: Option<String>,
    pub(crate) title: Option<String>,
}

impl Probe {
    pub(crate) fn first(&self, codec_type: &str) -> Option<&Stream> {
        self.streams
            .iter()
            .find(|stream| stream.codec_type == codec_type)
    }

    fn parse(json: &[u8]) -> serde_json::Result<Self> {
        #[derive(Deserialize)]
        struct Document {
            #[serde(default)]
            format: Format,
            #[serde(default)]
            streams: Vec<RawStream>,
        }
        #[derive(Default, Deserialize)]
        struct Format {
            duration: Option<String>,
        }
        #[derive(Deserialize)]
        struct RawStream {
            #[serde(default)]
            index: i64,
            #[serde(default)]
            codec_type: String,
            codec_name: Option<String>,
            #[serde(default)]
            channels: i64,
            #[serde(default)]
            tags: HashMap<String, String>,
        }
        let document: Document = serde_json::from_slice(json)?;
        let duration = document.format.duration.and_then(|text| text.parse().ok());
        Ok(Self {
            duration: duration
                .filter(|seconds: &f64| seconds.is_finite())
                .unwrap_or(0.0),
            streams: document
                .streams
                .into_iter()
                .map(|mut raw| Stream {
                    index: raw.index,
                    codec_type: raw.codec_type,
                    codec_name: raw.codec_name,
                    channels: raw.channels,
                    language: raw.tags.remove("language"),
                    title: raw.tags.remove("title"),
                })
                .collect(),
        })
    }
}

/// 探测一个文件。失败返回 `None`，原因写进日志。
pub(crate) async fn run(pool: &Pool, path: &str) -> Option<Probe> {
    let spec = Spec::ffprobe([
        "-v",
        "quiet",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
        path,
    ]);
    let output = match pool.run(spec).await {
        Ok(output) => output,
        Err(error) => {
            tracing::warn!("媒体探测失败: {path}: {error}");
            return None;
        }
    };
    // 损坏的文件会让 ffprobe 非零退出，但它照样输出一个空对象。
    match Probe::parse(&output.stdout) {
        Ok(probe) if output.success() => Some(probe),
        Ok(_) => {
            tracing::warn!("ffprobe 无法识别文件: {path} (退出码 {:?})", output.code);
            None
        }
        Err(error) => {
            tracing::warn!("ffprobe 输出无法解析: {path}: {error}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_become_empty_values() {
        assert_eq!(Probe::parse(b"{}").unwrap(), Probe::default());
        let probe = Probe::parse(
            br#"{"streams":[{"index":3,"codec_type":"subtitle","tags":{"language":"chi"}}],
                "format":{"duration":"2.023000"}}"#,
        )
        .unwrap();
        assert_eq!(probe.duration, 2.023);
        assert_eq!(probe.streams[0].index, 3);
        assert_eq!(probe.streams[0].codec_name, None);
        assert_eq!(probe.streams[0].language.as_deref(), Some("chi"));
        assert!(probe.first("video").is_none());
    }

    #[test]
    fn a_duration_that_is_not_a_number_is_zero() {
        for text in ["N/A", "nan", "inf", ""] {
            let json = format!(r#"{{"format":{{"duration":"{text}"}}}}"#);
            assert_eq!(Probe::parse(json.as_bytes()).unwrap().duration, 0.0);
        }
    }
}
