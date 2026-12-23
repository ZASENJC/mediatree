using System.Collections.Concurrent;
using System.Net;
using System.Net.Security;
using System.Net.Sockets;
using System.Security.Authentication;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using MediaTree.Windows.Services;

namespace MediaTree.Windows.Tests;

/// <summary>Answers every request through one function, optionally behind a self-signed certificate.</summary>
internal sealed class FakeServer : IDisposable
{
    private readonly TcpListener _listener = new(IPAddress.Loopback, 0);
    private readonly Func<FakeRequest, FakeResponse> _answer;
    private readonly X509Certificate2? _certificate;

    public FakeServer(Func<FakeRequest, FakeResponse> answer, bool https = false)
    {
        _answer = answer;
        _certificate = https ? SelfSigned() : null;
        _listener.Start();
        Port = ((IPEndPoint)_listener.LocalEndpoint).Port;
        BaseUri = new Uri($"{(https ? "https" : "http")}://127.0.0.1:{Port}/");
        _ = AcceptAsync();
    }

    public int Port { get; }
    public Uri BaseUri { get; }
    public ConcurrentQueue<FakeRequest> Requests { get; } = new();

    public int Count(string path) => Requests.Count(request => request.Path == path);

    /// <summary>A port nobody listens on.</summary>
    public static int ClosedPort()
    {
        using var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        return ((IPEndPoint)listener.LocalEndpoint).Port;
    }

    public void Dispose() => _listener.Stop();

    private async Task AcceptAsync()
    {
        try
        {
            while (true)
            {
                _ = ServeAsync(await _listener.AcceptTcpClientAsync());
            }
        }
        catch (Exception ex) when (ex is SocketException or ObjectDisposedException or InvalidOperationException)
        {
        }
    }

    private async Task ServeAsync(TcpClient client)
    {
        using (client)
        {
            try
            {
                Stream stream = client.GetStream();
                if (_certificate is not null)
                {
                    var tls = new SslStream(stream);
                    await tls.AuthenticateAsServerAsync(_certificate);
                    stream = tls;
                }

                var request = await ReadAsync(stream);
                Requests.Enqueue(request);
                var response = _answer(request);
                await Task.Delay(response.Delay);
                var body = Encoding.UTF8.GetBytes(response.Body);
                var head = new StringBuilder($"HTTP/1.1 {response.Status} X\r\nContent-Type: {response.ContentType}\r\nContent-Length: {response.DeclaredLength ?? body.Length}\r\nConnection: close\r\n");
                foreach (var (name, value) in response.Headers)
                {
                    head.Append($"{name}: {value}\r\n");
                }

                await stream.WriteAsync(Encoding.ASCII.GetBytes(head.Append("\r\n").ToString()));
                await stream.WriteAsync(body);
                await stream.FlushAsync();
            }
            catch (Exception ex) when (ex is IOException or SocketException or AuthenticationException)
            {
            }
        }
    }

    private static async Task<FakeRequest> ReadAsync(Stream stream)
    {
        var head = new List<byte>();
        var one = new byte[1];
        while (!(head.Count >= 4 && head[^4] == '\r' && head[^3] == '\n' && head[^2] == '\r' && head[^1] == '\n'))
        {
            if (await stream.ReadAsync(one) == 0)
            {
                throw new IOException("closed");
            }

            head.Add(one[0]);
        }

        var lines = Encoding.ASCII.GetString(head.ToArray()).Split("\r\n", StringSplitOptions.RemoveEmptyEntries);
        var headers = lines.Skip(1).Select(line => line.Split(':', 2)).ToDictionary(pair => pair[0], pair => pair[1].Trim(), StringComparer.OrdinalIgnoreCase);
        byte[] body = [];
        if (headers.TryGetValue("Content-Length", out var length))
        {
            body = new byte[int.Parse(length)];
            await stream.ReadExactlyAsync(body);
        }
        else if (headers.ContainsKey("Transfer-Encoding"))
        {
            body = await ReadChunksAsync(stream);
        }

        var start = lines[0].Split(' ');
        var target = start[1].Split('?', 2);
        return new FakeRequest(start[0], target[0], target.ElementAtOrDefault(1) ?? "", headers, Encoding.UTF8.GetString(body));
    }

    private static async Task<byte[]> ReadChunksAsync(Stream stream)
    {
        using var reader = new StreamReader(stream, Encoding.Latin1, leaveOpen: true);
        var body = new StringBuilder();
        while (Convert.ToInt32(await reader.ReadLineAsync(), 16) is var size and > 0)
        {
            var buffer = new char[size];
            await reader.ReadBlockAsync(buffer);
            body.Append(buffer);
            await reader.ReadLineAsync();
        }

        return Encoding.Latin1.GetBytes(body.ToString());
    }

    private static X509Certificate2 SelfSigned()
    {
        using var key = RSA.Create(2048);
        var request = new CertificateRequest("CN=127.0.0.1", key, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
        var names = new SubjectAlternativeNameBuilder();
        names.AddIpAddress(IPAddress.Loopback);
        request.CertificateExtensions.Add(names.Build());
        using var certificate = request.CreateSelfSigned(DateTimeOffset.UtcNow.AddDays(-1), DateTimeOffset.UtcNow.AddDays(1));
        return new X509Certificate2(certificate.Export(X509ContentType.Pfx));
    }
}

internal sealed record FakeRequest(string Method, string Path, string Query, IReadOnlyDictionary<string, string> Headers, string Body)
{
    public string Authorization => Headers.GetValueOrDefault("Authorization", "");
}

internal sealed record FakeResponse(int Status, string Body, string ContentType = "application/json")
{
    public TimeSpan Delay { get; init; }
    public int? DeclaredLength { get; init; }
    public IReadOnlyList<(string Name, string Value)> Headers { get; init; } = [];

    public static FakeResponse Json(string body) => new(200, body);
    public static FakeResponse Detail(int status, string detail) => new(status, $$"""{"detail":"{{detail}}"}""");
    public static readonly FakeResponse NotFound = Detail(404, "Not Found");
}

/// <summary>Stands in for DPAPI: reversible, but never leaves the clear text in the file.</summary>
internal sealed class XorProtector : ICredentialProtector
{
    public byte[] Protect(byte[] data) => data.Select(value => (byte)(value ^ 0x5A)).ToArray();
    public byte[] Unprotect(byte[] data) => Protect(data);
}

internal sealed class TemporaryDirectory : IDisposable
{
    public TemporaryDirectory()
    {
        Path = Directory.CreateTempSubdirectory("mediatree-win-").FullName;
    }

    public string Path { get; }

    public string File(string name) => System.IO.Path.Combine(Path, name);

    public void Dispose() => Directory.Delete(Path, recursive: true);
}

internal static class ProtectorSetup
{
    [System.Runtime.CompilerServices.ModuleInitializer]
    internal static void Install() => MediaSourceCredentialStore.Protector = new XorProtector();
}
