using System;
using System.Linq;

namespace MediaTree.Windows.Services;

/// <summary>Compares MediaTree versions such as <c>1.0.08</c>, <c>v1.1.02</c> or <c>1.1.0+build</c>.</summary>
public static class AppVersion
{
    /// <summary>First server release with every endpoint this client calls.</summary>
    public const string MinimumServerVersion = "1.0.15";

    public static bool TryParse(string? value, out Version version)
    {
        version = new Version(0, 0, 0);
        var text = (value ?? "").Trim().TrimStart('v', 'V');
        var end = text.IndexOfAny(['-', '+', ' ']);
        if (end >= 0)
        {
            text = text[..end];
        }

        var parts = text.Split('.');
        if (parts.Length is < 2 or > 4 || !parts.All(part => part.Length > 0 && part.All(char.IsAsciiDigit) && part.Length <= 9))
        {
            return false;
        }

        var numbers = parts.Select(int.Parse).Concat([0, 0]).Take(3).ToArray();
        version = new Version(numbers[0], numbers[1], numbers[2]);
        return true;
    }

    public static bool IsOlder(string? value, string? than)
        => TryParse(value, out var left) && TryParse(than, out var right) && left < right;
}
