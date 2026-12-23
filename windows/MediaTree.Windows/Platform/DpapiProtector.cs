using System.Security.Cryptography;
using MediaTree.Windows.Services;

namespace MediaTree.Windows.Platform;

/// <summary>Encrypts saved accounts for the current Windows user. The format matches what earlier versions wrote.</summary>
internal sealed class DpapiProtector : ICredentialProtector
{
    public byte[] Protect(byte[] data) => ProtectedData.Protect(data, optionalEntropy: null, DataProtectionScope.CurrentUser);

    public byte[] Unprotect(byte[] data) => ProtectedData.Unprotect(data, optionalEntropy: null, DataProtectionScope.CurrentUser);
}
