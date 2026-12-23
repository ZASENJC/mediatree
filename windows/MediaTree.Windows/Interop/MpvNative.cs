using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using MediaTree.Windows.Services;

namespace MediaTree.Windows.Interop;

internal static class MpvNative
{
    private const string MpvLibrary = "mpv-2";
    private const string D3D11CompositionOption = "d3d11-output-mode=composition";
    public static string MpvDllPath => Path.Combine(AppPaths.MpvDirectory, "mpv-2.dll");

    static MpvNative()
    {
        NativeLibrary.SetDllImportResolver(typeof(MpvNative).Assembly, ResolveNativeLibrary);
    }

    public static IntPtr Create()
    {
        if (!File.Exists(MpvDllPath))
        {
            throw new FileNotFoundException("Bundled mpv-2.dll was not found. Rebuild the Windows package with bundled mpv.", MpvDllPath);
        }

        var path = Environment.GetEnvironmentVariable("PATH") ?? "";
        if (!path.Contains(AppPaths.MpvDirectory, StringComparison.OrdinalIgnoreCase))
        {
            Environment.SetEnvironmentVariable("PATH", AppPaths.MpvDirectory + ";" + path);
        }

        return mpv_create();
    }

    public static void InitializeForD3D11Composition(IntPtr handle)
    {
        SetPlaybackOptions(handle);
        SetCompositionOptions(handle);
        Check(mpv_initialize(handle), "mpv_initialize");
    }

    private static void SetPlaybackOptions(IntPtr handle)
    {
        SetOption(handle, "terminal", "no");
        SetOption(handle, "idle", "yes");
        SetOption(handle, "force-window", "no");
        TrySetOption(handle, "osc", "yes");
        TrySetOption(handle, "input-default-bindings", "yes");
        TrySetOption(handle, "osd-level", "1");
        TrySetOption(handle, "osd-duration", "1200");
        TrySetOption(handle, "cursor-autohide", "1000");
        TrySetOption(handle, "script-opts", "osc-layout=bottombar,osc-seekbarstyle=bar,osc-visibility=auto");
        // mpv repeats this short series a few times. It bridges a server restart, and gives up after about 20 seconds.
        SetOption(handle, "network-timeout", "20");
        SetOption(handle, "stream-lavf-o", "reconnect=1,reconnect_streamed=1,reconnect_on_network_error=1,reconnect_delay_max=4");
        SetOption(handle, "tls-verify", "yes");
        TrySetOption(handle, "ytdl", "no");
    }

    private static void SetCompositionOptions(IntPtr handle)
    {
        SetOption(handle, "vo", "gpu-next");
        SetOption(handle, "gpu-api", "d3d11");
        SetOption(handle, "gpu-context", "d3d11");
        SetOption(handle, "d3d11-output-mode", "composition");
        SetOption(handle, "hwdec", "auto-safe");
    }

    public static void SetD3D11CompositionSize(IntPtr handle, double width, double height)
    {
        if (handle == IntPtr.Zero || width <= 0 || height <= 0)
        {
            return;
        }

        SetOption(handle, "d3d11-composition-size", $"{Math.Round(width)}x{Math.Round(height)}");
    }

    public static void Command(IntPtr handle, params string[] args)
        => WithArguments(args, pointers => Check(mpv_command(handle, pointers), $"mpv_command {args[0]}"));

    /// <summary>For commands that open something on the network, which must not hold up the caller.</summary>
    public static void CommandAsync(IntPtr handle, params string[] args)
        => WithArguments(args, pointers => Check(mpv_command_async(handle, 0, pointers), $"mpv_command_async {args[0]}"));

    private static void WithArguments(string[] args, Action<IntPtr[]> run)
    {
        var pointers = new IntPtr[args.Length + 1];
        try
        {
            for (var i = 0; i < args.Length; i++)
            {
                pointers[i] = StringToUtf8(args[i]);
            }

            run(pointers);
        }
        finally
        {
            foreach (var pointer in pointers)
            {
                if (pointer != IntPtr.Zero)
                {
                    Marshal.FreeHGlobal(pointer);
                }
            }
        }
    }

    public static double GetDouble(IntPtr handle, string name)
    {
        return mpv_get_property_double(handle, name, MpvFormat.Double, out var value) >= 0 ? value : 0;
    }

    public static long GetInt64(IntPtr handle, string name)
    {
        return mpv_get_property_int64(handle, name, MpvFormat.Int64, out var value) >= 0 ? value : 0;
    }

    public static bool GetFlag(IntPtr handle, string name)
    {
        return mpv_get_property_flag(handle, name, MpvFormat.Flag, out var value) >= 0 && value != 0;
    }

    public static string GetString(IntPtr handle, string name)
    {
        var result = mpv_get_property_string(handle, name, MpvFormat.String, out var value);
        if (result < 0 || value == IntPtr.Zero)
        {
            return "";
        }

        try
        {
            return Marshal.PtrToStringUTF8(value) ?? "";
        }
        finally
        {
            mpv_free(value);
        }
    }

    public static IntPtr GetDisplaySwapchain(IntPtr handle)
    {
        var result = mpv_get_property_int64(handle, "display-swapchain", MpvFormat.Int64, out var value);
        return result >= 0 && value != 0 ? new IntPtr(value) : IntPtr.Zero;
    }

    /// <summary>Takes the next waiting event without blocking. Only one thread at a time may call this.</summary>
    public static MpvEvent ReadEvent(IntPtr handle)
    {
        var ptr = mpv_wait_event(handle, 0);
        return ptr == IntPtr.Zero ? default : Marshal.PtrToStructure<MpvEvent>(ptr);
    }

    /// <summary>The data is only valid until the next <see cref="ReadEvent"/>.</summary>
    public static MpvEndFile ReadEndFile(MpvEvent item)
        => item.Data == IntPtr.Zero ? default : Marshal.PtrToStructure<MpvEndFile>(item.Data);

    public static void Terminate(IntPtr handle)
    {
        if (handle != IntPtr.Zero)
        {
            mpv_terminate_destroy(handle);
        }
    }

    public static void SetOption(IntPtr handle, string name, string value)
    {
        Check(mpv_set_option_string(handle, name, value), $"mpv_set_option_string {name}");
    }

    private static void TrySetOption(IntPtr handle, string name, string value)
    {
        var result = mpv_set_option_string(handle, name, value);
        if (result < 0)
        {
            ShellLogger.Error($"Optional mpv option {name} failed with mpv error {result}.");
        }
    }

    private static void Check(int code, string operation)
    {
        if (code < 0)
        {
            throw new InvalidOperationException($"{operation} failed with mpv error {code}.");
        }
    }

    private static IntPtr StringToUtf8(string value)
    {
        var bytes = Encoding.UTF8.GetBytes(value);
        var ptr = Marshal.AllocHGlobal(bytes.Length + 1);
        Marshal.Copy(bytes, 0, ptr, bytes.Length);
        Marshal.WriteByte(ptr, bytes.Length, 0);
        return ptr;
    }

    private static IntPtr ResolveNativeLibrary(string libraryName, System.Reflection.Assembly assembly, DllImportSearchPath? searchPath)
    {
        if (libraryName == MpvLibrary && File.Exists(MpvDllPath))
        {
            return NativeLibrary.Load(MpvDllPath);
        }

        return IntPtr.Zero;
    }

    [DllImport(MpvLibrary, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr mpv_create();

    [DllImport(MpvLibrary, CallingConvention = CallingConvention.Cdecl)]
    private static extern int mpv_initialize(IntPtr handle);

    [DllImport(MpvLibrary, CallingConvention = CallingConvention.Cdecl)]
    private static extern int mpv_set_option_string(IntPtr handle, [MarshalAs(UnmanagedType.LPUTF8Str)] string name, [MarshalAs(UnmanagedType.LPUTF8Str)] string data);

    [DllImport(MpvLibrary, CallingConvention = CallingConvention.Cdecl)]
    private static extern int mpv_command(IntPtr handle, IntPtr[] args);

    [DllImport(MpvLibrary, EntryPoint = "mpv_get_property", CallingConvention = CallingConvention.Cdecl)]
    private static extern int mpv_get_property_double(IntPtr handle, [MarshalAs(UnmanagedType.LPUTF8Str)] string name, MpvFormat format, out double data);

    [DllImport(MpvLibrary, EntryPoint = "mpv_get_property", CallingConvention = CallingConvention.Cdecl)]
    private static extern int mpv_get_property_flag(IntPtr handle, [MarshalAs(UnmanagedType.LPUTF8Str)] string name, MpvFormat format, out int data);

    [DllImport(MpvLibrary, EntryPoint = "mpv_get_property", CallingConvention = CallingConvention.Cdecl)]
    private static extern int mpv_get_property_int64(IntPtr handle, [MarshalAs(UnmanagedType.LPUTF8Str)] string name, MpvFormat format, out long data);

    [DllImport(MpvLibrary, EntryPoint = "mpv_get_property", CallingConvention = CallingConvention.Cdecl)]
    private static extern int mpv_get_property_string(IntPtr handle, [MarshalAs(UnmanagedType.LPUTF8Str)] string name, MpvFormat format, out IntPtr data);

    [DllImport(MpvLibrary, CallingConvention = CallingConvention.Cdecl)]
    private static extern int mpv_command_async(IntPtr handle, ulong replyUserData, IntPtr[] args);

    [DllImport(MpvLibrary, CallingConvention = CallingConvention.Cdecl)]
    private static extern IntPtr mpv_wait_event(IntPtr handle, double timeout);

    [DllImport(MpvLibrary, CallingConvention = CallingConvention.Cdecl)]
    private static extern void mpv_free(IntPtr data);

    [DllImport(MpvLibrary, CallingConvention = CallingConvention.Cdecl)]
    private static extern void mpv_terminate_destroy(IntPtr handle);
}

internal enum MpvFormat
{
    None = 0,
    String = 1,
    OsdString = 2,
    Flag = 3,
    Int64 = 4,
    Double = 5,
}

[StructLayout(LayoutKind.Sequential)]
internal struct MpvEvent
{
    public const int None = 0;
    public const int EndFile = 7;
    public const int FileLoaded = 8;

    public int EventId;
    public int Error;
    public ulong ReplyUserData;
    public IntPtr Data;
}

/// <summary>The start of <c>mpv_event_end_file</c>.</summary>
[StructLayout(LayoutKind.Sequential)]
internal struct MpvEndFile
{
    public const int EndOfFile = 0;
    public const int Failed = 4;

    public int Reason;
    public int Error;
}
