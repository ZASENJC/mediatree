using System;
using System.Collections.Generic;
using System.Security.Cryptography.X509Certificates;
using System.Text;

namespace MediaTree.Windows.Services;

/// <summary>
/// mpv does not read the Windows certificate store, so it gets the trusted roots as a file.
/// The player then trusts exactly what the rest of the app trusts, including a private root the user installed.
/// </summary>
public static class TrustedRoots
{
    public static void WriteBundle(string path)
    {
        var bundle = new StringBuilder();
        var seen = new HashSet<string>(StringComparer.Ordinal);
        foreach (var location in new[] { StoreLocation.CurrentUser, StoreLocation.LocalMachine })
        {
            using var store = new X509Store(StoreName.Root, location);
            store.Open(OpenFlags.ReadOnly);
            foreach (var certificate in store.Certificates)
            {
                using (certificate)
                {
                    if (seen.Add(certificate.Thumbprint))
                    {
                        bundle.Append(certificate.ExportCertificatePem()).Append('\n');
                    }
                }
            }
        }

        AtomicFile.WriteAllText(path, bundle.ToString());
    }
}
