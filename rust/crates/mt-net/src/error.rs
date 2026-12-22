/// Why a request was refused or failed, in words the user can act on.
///
/// Messages name hosts only: a query string can carry an API key. System errors and the
/// proxy's address, which may include a password, never appear in them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    InvalidUrl,
    InvalidRequest(String),
    HostNotAllowed(String),
    /// An allowed origin redirected to one outside the allowlist.
    RedirectNotAllowed {
        from: String,
        to: String,
        /// The user configured `from`, so they can configure `to` instead.
        configured: bool,
    },
    AddressNotAllowed {
        host: String,
        /// A proxy is set, so this machine may be unable to resolve names correctly.
        doubtful: bool,
    },
    TooManyRedirects(u32),
    TooLarge(u64),
    Timeout,
    /// `host` sent no response.
    Unanswered {
        host: String,
        why: Unanswered,
        proxy: Proxy,
    },
    /// The response from this host broke off.
    Interrupted(String),
    /// Offline mode has no recording for this request.
    NotRecorded(String),
    Status(u16),
    NotAnImage,
    Upstream(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unanswered {
    Unresolved,
    Unconnected,
    Closed,
    Late,
}

/// What became of the proxy in the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proxy {
    Unset,
    Used,
    /// Uploaded plugins connect directly, so that addresses can be checked.
    Skipped,
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl => f.write_str("请求地址无效，只支持 http 和 https"),
            Self::InvalidRequest(reason) => write!(f, "请求无效：{reason}"),
            Self::HostNotAllowed(host) => write!(f, "主机 `{host}` 不在允许访问的名单内"),
            Self::RedirectNotAllowed {
                from,
                to,
                configured,
            } => {
                write!(f, "`{from}` 跳转到了 `{to}`，后者不在允许访问的名单内")?;
                if *configured {
                    write!(f, "。请在设置里直接填写最终地址 `{to}`")?;
                }
                Ok(())
            }
            Self::AddressNotAllowed { host, doubtful } => {
                write!(
                    f,
                    "主机 `{host}` 指向本机或局域网地址，上传的插件不允许访问"
                )?;
                if *doubtful {
                    f.write_str("。也可能是域名解析结果不正确")?;
                }
                Ok(())
            }
            Self::TooManyRedirects(limit) => write!(f, "重定向次数超过上限 {limit}"),
            Self::TooLarge(limit) => write!(f, "响应体超过上限 {limit} 字节"),
            Self::Timeout => f.write_str("请求上游超时"),
            Self::Unanswered { host, why, proxy } => unanswered(f, host, *why, *proxy),
            Self::Interrupted(host) => write!(f, "主机 `{host}` 的响应没有传完就中断了"),
            Self::NotRecorded(key) => write!(f, "离线模式没有这个请求的录制：{key}"),
            Self::Status(status) => write!(f, "上游返回状态码 {status}"),
            Self::NotAnImage => f.write_str("上游返回的内容不是图片"),
            Self::Upstream(reason) => write!(f, "请求上游失败：{reason}"),
        }
    }
}

fn unanswered(
    f: &mut std::fmt::Formatter<'_>,
    host: &str,
    why: Unanswered,
    proxy: Proxy,
) -> std::fmt::Result {
    match why {
        Unanswered::Unresolved => write!(f, "无法解析主机 `{host}` 的地址，请检查网络连接"),
        Unanswered::Unconnected => write!(f, "无法连接主机 `{host}`，请检查网络连接"),
        Unanswered::Closed => write!(f, "主机 `{host}` 没有响应就断开了连接，请检查网络连接"),
        Unanswered::Late => write!(f, "主机 `{host}` 没有及时响应，请检查网络连接"),
    }?;
    f.write_str(match proxy {
        Proxy::Unset => "",
        Proxy::Used => "和代理设置",
        Proxy::Skipped => "。上传的插件不使用系统代理，请改用透明代理（TUN）",
    })
}

impl std::error::Error for NetError {}
