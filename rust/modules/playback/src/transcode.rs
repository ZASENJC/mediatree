use std::io;

use axum::body::Body;
use axum::http::header::{ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_TYPE};
use axum::response::Response;
use bytes::Bytes;
use futures_util::{stream, Stream, StreamExt as _};
use mt_proc::{Running, Spec};
use mt_store::pyjson::write_float;
use sdk::web::Params;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Transcode {
    /// 视频也重新编码；否则只转音轨。
    full: bool,
    /// 秒。
    start: f64,
}

impl Transcode {
    /// `?transcode=` 非空就是转码请求，`start` 写错时从头开始。
    pub(crate) fn from_query(query: &Params) -> Option<Self> {
        let mode = query.raw("transcode").filter(|mode| !mode.is_empty())?;
        let start = query.raw("start").and_then(|text| text.trim().parse().ok());
        Some(Self {
            full: mode == "full",
            start: start
                .filter(|s: &f64| s.is_finite() && *s > 0.0)
                .unwrap_or(0.0),
        })
    }

    pub(crate) fn command(self, path: &str) -> Spec {
        let mut args: Vec<&str> = "-hide_banner -nostdin -loglevel error -fflags +genpts \
             -analyzeduration 100M -probesize 100M -y"
            .split_whitespace()
            .collect();
        let start = format!("{:.3}", self.start);
        if self.start > 0.0 {
            args.extend(["-ss", &start]);
        }
        args.extend(["-i", path]);
        args.extend("-map 0:v:0 -map 0:a:0? -sn -c:v".split(' '));
        args.extend(if self.full {
            "libx264 -preset ultrafast -crf 23".split(' ')
        } else {
            "copy".split(' ')
        });
        args.extend(
            "-c:a aac -b:a 192k -ac 2 -avoid_negative_ts make_zero \
             -movflags frag_keyframe+empty_moov+default_base_moof+faststart \
             -flush_packets 1 -f mp4 -"
                .split_whitespace(),
        );
        Spec::ffmpeg(args)
    }

    /// `running` 为 `None` 时只有响应头，`duration` 为 0 表示未知。
    pub(crate) fn respond(self, running: Option<Running>, duration: f64) -> Response {
        let mut response = Response::builder()
            .header(ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(CACHE_CONTROL, "no-store")
            .header(CONTENT_TYPE, "video/mp4");
        if duration != 0.0 {
            response = response.header("x-content-duration", repr(duration));
        }
        response
            .header("x-transcode-start", repr(self.start))
            .header("x-transcode-mode", if self.full { "full" } else { "audio" })
            .body(Body::from_stream(output(running)))
            .expect("the headers are ASCII")
    }
}

/// Python 的 `str(float)`。
fn repr(number: f64) -> String {
    let mut text = String::new();
    write_float(&mut text, number);
    text
}

/// 客户端断开时响应体被丢弃，`Running` 随之停止整个进程组。
fn output(running: Option<Running>) -> impl Stream<Item = io::Result<Bytes>> {
    stream::unfold(running, |running| async {
        let mut running = running?;
        match running.next().await {
            Some(Ok(chunk)) => Some((Ok(chunk), Some(running))),
            Some(Err(error)) => Some((Err(error), None)),
            None => {
                match running.finish().await {
                    Ok(exit) if exit.code == Some(0) => {}
                    Ok(exit) => tracing::warn!(
                        "转码异常结束: 退出码 {:?}: {}",
                        exit.code,
                        exit.stderr.as_str()
                    ),
                    Err(error) => tracing::warn!("转码异常结束: {error}"),
                }
                None
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_golden_command_lines() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../fixtures/golden/playback_subtitles/transcode.json"
        );
        let golden: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        for row in golden["rows"].as_array().unwrap() {
            let query = row["query"].as_str().unwrap();
            let transcode = Transcode::from_query(&Params::new(Some(query))).unwrap();
            assert_eq!(transcode.full, row["resolved_mode"] == "full", "{query}");
            assert_eq!(transcode.start, row["resolved_start"], "{query}");
            let command = transcode.command(golden["referenced_path"].as_str().unwrap());
            let argv: Vec<_> = std::iter::once(&command.program)
                .chain(&command.args)
                .collect();
            let wanted: Vec<_> = row["ffmpeg_argv"].as_array().unwrap().iter().collect();
            assert_eq!(argv, wanted, "{query}");
        }
    }

    // DIFF-112
    #[test]
    fn only_a_usable_start_is_applied() {
        let start = |text: &str| {
            let query = format!("transcode=full&start={text}");
            Transcode::from_query(&Params::new(Some(&query)))
                .unwrap()
                .start
        };
        assert_eq!(start("90"), 90.0);
        for text in ["", "nan", "inf", "-inf", "1,5"] {
            assert_eq!(start(text), 0.0, "{text}");
        }
        assert_eq!(
            Transcode::from_query(&Params::new(Some("transcode="))),
            None
        );
        assert_eq!(Transcode::from_query(&Params::new(Some("start=5"))), None);
    }
}
