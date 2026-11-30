using System.Runtime.InteropServices;
using System.Security.Cryptography.X509Certificates;

namespace EditorHelper.Services.Install;

public enum SignatureState { Trusted, Unsigned, Invalid }

public sealed record SignatureInfo(SignatureState State, string? Publisher)
{
    /// <summary>Подпись в порядке: Windows доверяет издателю.</summary>
    public bool IsTrusted => State == SignatureState.Trusted;
}

/// <summary>
/// Проверка цифровой подписи установщика средствами Windows (WinVerifyTrust, как в
/// свойствах файла). Ничего не обходит: результат только показывается пользователю
/// перед запуском, а UAC и SmartScreen работают как обычно.
/// </summary>
internal static class InstallerSignature
{
    public static SignatureInfo Check(string path)
    {
        string? publisher = null;
        try
        {
            var certificate = new X509Certificate2(X509Certificate.CreateFromSignedFile(path));
            publisher = certificate.GetNameInfo(X509NameType.SimpleName, false);
        }
        catch { /* подписи нет */ }

        var status = Verify(path);
        if (status == 0) return new SignatureInfo(SignatureState.Trusted, publisher);
        // TRUST_E_NOSIGNATURE и родственные: файл просто не подписан
        if (status is unchecked((int)0x800B0100) or unchecked((int)0x800B0003) or unchecked((int)0x800B0001))
            return new SignatureInfo(SignatureState.Unsigned, null);
        return new SignatureInfo(SignatureState.Invalid, publisher);
    }

    private static int Verify(string path)
    {
        var fileInfo = new WINTRUST_FILE_INFO
        {
            cbStruct = (uint)Marshal.SizeOf<WINTRUST_FILE_INFO>(),
            pcwszFilePath = path
        };
        var filePtr = Marshal.AllocHGlobal(Marshal.SizeOf<WINTRUST_FILE_INFO>());
        try
        {
            Marshal.StructureToPtr(fileInfo, filePtr, false);
            var data = new WINTRUST_DATA
            {
                cbStruct = (uint)Marshal.SizeOf<WINTRUST_DATA>(),
                dwUIChoice = 2,            // WTD_UI_NONE
                fdwRevocationChecks = 0,   // WTD_REVOKE_NONE: без сети, чтобы не зависать офлайн
                dwUnionChoice = 1,         // WTD_CHOICE_FILE
                pFile = filePtr,
                dwStateAction = 0,
                dwProvFlags = 0x00000080   // WTD_CACHE_ONLY_URL_RETRIEVAL
            };
            var action = new Guid("00AAC56B-CD44-11d0-8CC2-00C04FC295EE"); // WINTRUST_ACTION_GENERIC_VERIFY_V2
            return WinVerifyTrust(IntPtr.Zero, ref action, ref data);
        }
        catch
        {
            return unchecked((int)0x80004005);
        }
        finally
        {
            Marshal.FreeHGlobal(filePtr);
        }
    }

    [DllImport("wintrust.dll", CharSet = CharSet.Unicode)]
    private static extern int WinVerifyTrust(IntPtr hwnd, ref Guid action, ref WINTRUST_DATA data);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct WINTRUST_FILE_INFO
    {
        public uint cbStruct;
        [MarshalAs(UnmanagedType.LPWStr)] public string pcwszFilePath;
        public IntPtr hFile;
        public IntPtr pgKnownSubject;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct WINTRUST_DATA
    {
        public uint cbStruct;
        public IntPtr pPolicyCallbackData;
        public IntPtr pSIPClientData;
        public uint dwUIChoice;
        public uint fdwRevocationChecks;
        public uint dwUnionChoice;
        public IntPtr pFile;
        public uint dwStateAction;
        public IntPtr hWVTStateData;
        public IntPtr pwszURLReference;
        public uint dwProvFlags;
        public uint dwUIContext;
        public IntPtr pSignatureSettings;
    }
}
