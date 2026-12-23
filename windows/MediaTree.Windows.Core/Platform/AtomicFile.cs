using System;
using System.IO;

namespace MediaTree.Windows.Platform;

public static class AtomicFile
{
    /// <summary>Replaces a file in one step, so a crash or full disk never leaves half of it behind.</summary>
    public static void WriteAllText(string path, string content)
    {
        var directory = Path.GetDirectoryName(path);
        if (!string.IsNullOrWhiteSpace(directory))
        {
            Directory.CreateDirectory(directory);
        }

        var temporary = $"{path}.{Guid.NewGuid():N}.tmp";
        try
        {
            File.WriteAllText(temporary, content);
            File.Move(temporary, path, overwrite: true);
        }
        finally
        {
            File.Delete(temporary);
        }
    }

    public static void KeepDamagedCopy(string path)
    {
        try
        {
            File.Copy(path, $"{path}.damaged", overwrite: true);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            ShellLogger.Error(ex, "Could not keep a copy of the damaged file.");
        }
    }
}
