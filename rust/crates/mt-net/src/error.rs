/// Why a request was refused or failed.
///
/// Messages name the host only: a query string can carry an API key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    InvalidUrl,
    InvalidRequest(String),
    HostNotAllowed(String),
    AddressNotAllowed(String),
    TooManyRedirects(u32),
    TooLarge(u64),
    Timeout,
    Cancelled,
    /// Offline mode has no recording for this request.
    NotRecorded(String),
    Status(u16),
    NotAnImage,
    Upstream(String),
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl => f.write_str("请求地址无效，只支持 http 和 https"),
            Self::InvalidRequest(reason) => write!(f, "请求无效：{reason}"),
            Self::HostNotAllowed(host) => write!(f, "主机 `{host}` 不在允许访问的名单内"),
            Self::AddressNotAllowed(host) => {
                write!(
                    f,
                    "主机 `{host}` 指向本机或局域网地址，第三方插件不允许访问"
                )
            }
            Self::TooManyRedirects(limit) => write!(f, "重定向次数超过上限 {limit}"),
            Self::TooLarge(limit) => write!(f, "响应体超过上限 {limit} 字节"),
            Self::Timeout => f.write_str("请求上游超时"),
            Self::Cancelled => f.write_str("请求已取消"),
            Self::NotRecorded(key) => write!(f, "离线模式没有这个请求的录制：{key}"),
            Self::Status(status) => write!(f, "上游返回状态码 {status}"),
            Self::NotAnImage => f.write_str("上游返回的内容不是图片"),
            Self::Upstream(reason) => write!(f, "请求上游失败：{reason}"),
        }
    }
}

impl std::error::Error for NetError {}
