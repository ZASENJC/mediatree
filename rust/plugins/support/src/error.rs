//! 上游失败的分类，对应 WIT 的 `scrape-error`。“没有结果”不是错误，用空值表示。

/// 上游没有给出整数秒的 `Retry-After` 时使用。
const DEFAULT_RETRY_SECS: u32 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// 建议等待的秒数。
    RateLimited(u32),
    /// 令牌被拒绝。
    Unauthorized,
    /// 不用令牌的来源拒绝访问；对外是 `upstream`，免得提示用户检查令牌。
    Blocked(String),
    Upstream(String),
    InvalidInput(String),
}

impl Error {
    /// 按状态码分类，用于 2xx 与 404 以外的响应。
    pub fn from_status(site: &str, status: u16, headers: &[(String, String)]) -> Self {
        match status {
            401 | 403 => Error::blocked(site),
            429 => Error::RateLimited(retry_after(headers)),
            _ => Error::Upstream(format!("{site} 返回状态码 {status}")),
        }
    }

    pub fn blocked(site: &str) -> Self {
        Error::Blocked(format!(
            "{site} 拒绝了访问，可能要求人机验证或限制了当前网络"
        ))
    }

    /// 宿主的原始说明可能带网址，只写日志，不放进这里。
    pub fn unreachable(site: &str) -> Self {
        Error::Upstream(format!("无法连接 {site}，或响应超时"))
    }

    pub fn malformed(site: &str) -> Self {
        Error::Upstream(format!("{site} 返回的数据无法识别"))
    }

    /// 同一次操作里的其余请求也会这样失败。
    pub fn stops(&self) -> bool {
        matches!(
            self,
            Error::RateLimited(_) | Error::Unauthorized | Error::Blocked(_)
        )
    }
}

fn retry_after(headers: &[(String, String)]) -> u32 {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
        .and_then(|(_, value)| value.trim().parse().ok())
        .unwrap_or(DEFAULT_RETRY_SECS)
}

/// 一次操作里多个请求的失败记录：后面找到结果就不算失败，没有结果才报告。
#[derive(Debug, Default)]
pub struct Failures(Option<Error>);

impl Failures {
    /// 保留最先出现的失败；被拒绝或限流的优先，它们说明了没有继续查找的原因。
    pub fn record(&mut self, error: Error) {
        if self.0.is_none() || error.stops() {
            self.0 = Some(error);
        }
    }

    pub fn any(&self) -> bool {
        self.0.is_some()
    }

    /// 已被拒绝或限流，不必再发请求。
    pub fn stopped(&self) -> bool {
        self.0.as_ref().is_some_and(Error::stops)
    }

    pub fn finish<T>(&mut self, found: Option<T>) -> Result<Option<T>, Error> {
        match (found, self.0.take()) {
            (None, Some(error)) => Err(error),
            (found, _) => Ok(found),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_is_read_from_the_headers() {
        let limited = |headers: &[(&str, &str)]| {
            let headers = headers.iter().map(|(k, v)| (k.to_string(), v.to_string()));
            Error::from_status("来源", 429, &headers.collect::<Vec<_>>())
        };
        assert_eq!(limited(&[("Retry-After", " 7 ")]), Error::RateLimited(7));
        assert_eq!(limited(&[("retry-after", "0")]), Error::RateLimited(0));
        let date = "Wed, 21 Oct 2026 07:28:00 GMT";
        for headers in [&[][..], &[("retry-after", date)], &[("retry-after", "-1")]] {
            assert_eq!(limited(headers), Error::RateLimited(DEFAULT_RETRY_SECS));
        }
    }

    #[test]
    fn a_result_outweighs_failures_and_the_first_failure_is_reported() {
        let mut failures = Failures::default();
        assert_eq!(failures.finish(None::<u8>), Ok(None));
        failures.record(Error::malformed("来源"));
        failures.record(Error::unreachable("来源"));
        assert!(failures.any() && !failures.stopped());
        assert_eq!(failures.finish(Some(1)), Ok(Some(1)));

        failures.record(Error::malformed("来源"));
        failures.record(Error::unreachable("来源"));
        assert_eq!(failures.finish(None::<u8>), Err(Error::malformed("来源")));

        failures.record(Error::malformed("来源"));
        failures.record(Error::RateLimited(3));
        assert!(failures.stopped());
        assert_eq!(failures.finish(None::<u8>), Err(Error::RateLimited(3)));
    }
}
