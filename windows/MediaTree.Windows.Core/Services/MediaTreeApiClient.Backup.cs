using System;
using System.IO;
using System.Net.Http;
using System.Threading;
using System.Threading.Tasks;
using MediaTree.Windows.Models;

namespace MediaTree.Windows.Services;

public sealed partial class MediaTreeApiClient
{
    public Task DownloadBackupAsync(string backupType, string destinationPath, CancellationToken cancellationToken = default)
        => _transport.DownloadAsync(
            () => CreateRequest(HttpMethod.Get, $"/backup?backup_type={Uri.EscapeDataString(backupType)}"),
            destinationPath,
            cancellationToken,
            ServerTransport.TransferTimeout);

    public Task<RestoreResultDto> RestoreBackupAsync(string filePath, CancellationToken cancellationToken = default)
        => _transport.SendJsonAsync<RestoreResultDto>(
            () => CreateUploadRequest("/restore/upload", filePath),
            cancellationToken,
            ServerTransport.TransferTimeout);

    private HttpRequestMessage CreateUploadRequest(string path, string filePath)
    {
        var request = CreateRequest(HttpMethod.Post, path);
        request.Content = new MultipartFormDataContent
        {
            { new StreamContent(File.OpenRead(filePath)), "file", Path.GetFileName(filePath) },
        };
        return request;
    }
}
