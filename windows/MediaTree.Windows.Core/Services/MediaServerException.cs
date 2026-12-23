using System;
using System.IO;
using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using System.Security.Authentication;
using System.Text.Json;

namespace MediaTree.Windows.Services;

public enum ServerErrorKind
{
    Unreachable,
    Timeout,
    Certificate,
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict,
    RateLimited,
    Rejected,
    ServerError,
    BadResponse,
}

/// <summary>A failed server call. <see cref="Exception.Message"/> is written for the user.</summary>
public sealed class MediaServerException : Exception
{
    public MediaServerException(
        ServerErrorKind kind,
        string message,
        HttpStatusCode? statusCode = null,
        string detail = "",
        TimeSpan? retryAfter = null,
        Exception? innerException = null)
        : base(message, innerException)
    {
        Kind = kind;
        StatusCode = statusCode;
        Detail = detail;
        RetryAfter = retryAfter;
    }

    public ServerErrorKind Kind { get; }
    public HttpStatusCode? StatusCode { get; }
    public string Detail { get; }
    public TimeSpan? RetryAfter { get; }

    public bool IsConnectionProblem => Kind is ServerErrorKind.Unreachable or ServerErrorKind.Timeout or ServerErrorKind.Certificate;

    public static MediaServerException FromTransport(HttpRequestException ex, Uri? endpoint)
    {
        var address = Describe(endpoint);
        if (ex.HttpRequestError == HttpRequestError.SecureConnectionError || Find<AuthenticationException>(ex) is not null)
        {
            return new MediaServerException(
                ServerErrorKind.Certificate,
                $"{address} 的 HTTPS 证书不受这台电脑信任，已停止连接。请给服务器换用受信任的证书，或先把签发证书的根证书装进 Windows；局域网内也可以改用 http:// 地址。",
                innerException: ex);
        }

        var socket = Find<SocketException>(ex);
        var message = socket?.SocketErrorCode switch
        {
            SocketError.HostNotFound or SocketError.NoData or SocketError.TryAgain
                => $"找不到 {address}。请检查地址有没有写错，以及这台电脑能不能解析这个名字。",
            SocketError.ConnectionRefused
                => $"{address} 拒绝了连接。请确认 MediaTree 服务器已经启动，端口也没有写错。",
            SocketError.NetworkUnreachable or SocketError.HostUnreachable
                => $"到不了 {address}。请确认这台电脑已经联网，并且和服务器在同一个网络里。",
            _ => $"连不上 {address}。请确认服务器已经启动、网络正常。",
        };
        return new MediaServerException(ServerErrorKind.Unreachable, message, innerException: ex);
    }

    public static MediaServerException TimedOut(Uri? endpoint, Exception? inner = null)
        => new(
            ServerErrorKind.Timeout,
            $"等了很久，{Describe(endpoint)} 没有回应。请确认服务器已经启动、网络正常，然后再试一次。",
            innerException: inner);

    public static MediaServerException BadResponse(Uri? endpoint, Exception? inner = null)
        => new(
            ServerErrorKind.BadResponse,
            $"{Describe(endpoint)} 返回了看不懂的内容。请确认这个地址就是媒体服务器，并且服务器版本不是太旧。",
            innerException: inner);

    public static MediaServerException FromStatus(HttpStatusCode status, string body, TimeSpan? retryAfter = null)
    {
        var detail = ReadDetail(body);
        var suffix = string.IsNullOrWhiteSpace(detail) ? "" : $"：{detail}";
        return (int)status switch
        {
            401 => new(ServerErrorKind.Unauthorized, "登录已经失效，请重新登录。", status, detail),
            403 => new(ServerErrorKind.Forbidden, $"这个账号没有权限做这件事{suffix}", status, detail),
            404 => new(ServerErrorKind.NotFound, $"服务器上没有找到要访问的内容{suffix}", status, detail),
            409 => new(ServerErrorKind.Conflict, $"服务器现在不能执行这个操作{suffix}", status, detail),
            429 => new(ServerErrorKind.RateLimited, RateLimitMessage(detail, retryAfter), status, detail, retryAfter),
            >= 500 => new(ServerErrorKind.ServerError, $"服务器出错了（HTTP {(int)status}）{suffix}", status, detail),
            _ => new(ServerErrorKind.Rejected, $"服务器没有接受这次操作（HTTP {(int)status}）{suffix}", status, detail),
        };
    }

    private static string RateLimitMessage(string detail, TimeSpan? retryAfter)
    {
        if (!string.IsNullOrWhiteSpace(detail))
        {
            return detail;
        }

        return retryAfter is { TotalSeconds: >= 1 } wait
            ? $"尝试次数太多，请等 {Math.Ceiling(wait.TotalSeconds):0} 秒再试。"
            : "尝试次数太多，请稍后再试。";
    }

    /// <summary>Reads FastAPI-style <c>detail</c> without ever echoing an HTML page or a request body.</summary>
    private static string ReadDetail(string body)
    {
        if (string.IsNullOrWhiteSpace(body))
        {
            return "";
        }

        try
        {
            using var document = JsonDocument.Parse(body);
            if (document.RootElement.ValueKind != JsonValueKind.Object)
            {
                return "";
            }

            foreach (var name in new[] { "detail", "message", "error" })
            {
                if (document.RootElement.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.String)
                {
                    var text = (value.GetString() ?? "").Trim();
                    return text.Length <= 300 ? text : text[..300] + "…";
                }
            }
        }
        catch (JsonException)
        {
            // Not JSON: a proxy or another program answered.
        }

        return "";
    }

    private static string Describe(Uri? endpoint)
        => endpoint is null ? "服务器" : endpoint.GetLeftPart(UriPartial.Authority);

    private static T? Find<T>(Exception? ex) where T : Exception
    {
        for (var current = ex; current is not null; current = current.InnerException)
        {
            if (current is T match)
            {
                return match;
            }
        }

        return null;
    }
}
