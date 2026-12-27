# What Blood's linker does not write into ZLO.exe: that it is a program with a window (Windows would otherwise open a
# console beside it), its icon, and the name and version that Explorer, Task Manager and Windows' own questions show.
# Used by ..\build-windows.ps1.

if (-not ('ZloStamp' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
public static class ZloStamp {
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr BeginUpdateResourceW(string file, bool deleteExisting);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool UpdateResourceW(IntPtr update, IntPtr type, IntPtr name, ushort language, byte[] data, uint size);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool EndUpdateResourceW(IntPtr update, bool discard);
    // `types`, `names` and `data` go together; the manifest that is there stays.
    public static void Write(string file, int[] types, int[] names, byte[][] data) {
        IntPtr update = BeginUpdateResourceW(file, false);
        if (update == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error());
        bool good = false;
        try {
            for (int i = 0; i < data.Length; i++)
                if (!UpdateResourceW(update, (IntPtr)types[i], (IntPtr)names[i], 0x0409, data[i], (uint)data[i].Length))
                    throw new Win32Exception(Marshal.GetLastWin32Error());
            good = true;
        } finally {
            if (!EndUpdateResourceW(update, !good) && good) throw new Win32Exception(Marshal.GetLastWin32Error());
        }
    }
}
'@
}

# One block of a version resource: its length, the length of its value, whether that is text, its name, the value and
# the blocks inside, each part beginning at a multiple of four.
function New-VersionBlock([string]$key, [byte[]]$value, [int]$length, [int]$text, [byte[][]]$inside) {
    $out = New-Object IO.MemoryStream
    $write = New-Object IO.BinaryWriter $out
    $pad = { while ($out.Length % 4) { $write.Write([byte]0) } }
    $write.Write([uint16]0); $write.Write([uint16]$length); $write.Write([uint16]$text)
    $write.Write([Text.Encoding]::Unicode.GetBytes($key + "`0"))
    & $pad
    if ($value.Length) { $write.Write($value) }
    foreach ($one in $inside) { & $pad; $write.Write($one) }
    $write.Flush()
    $bytes = $out.ToArray()
    [BitConverter]::GetBytes([uint16]$bytes.Length).CopyTo($bytes, 0)
    , $bytes
}

function New-VersionResource([string]$version) {
    $parts = @($version.Split('.') | ForEach-Object { [int]$_ })
    while ($parts.Count -lt 4) { $parts += 0 }
    $high = [uint32]($parts[0] * 65536 + $parts[1]); $low = [uint32]($parts[2] * 65536 + $parts[3])
    $fixed = New-Object IO.MemoryStream
    $write = New-Object IO.BinaryWriter $fixed
    # VS_FIXEDFILEINFO: its mark and form, the file's and the product's version, no flags, a program for Windows NT.
    foreach ($n in [uint32]4277077181, [uint32]65536, $high, $low, $high, $low, [uint32]63, [uint32]0, [uint32]262148, [uint32]1, [uint32]0, [uint32]0, [uint32]0) { $write.Write([uint32]$n) }
    $write.Flush()
    $none = New-Object byte[] 0
    $words = @()
    foreach ($pair in @('CompanyName', 'ZLO'), @('FileDescription', 'ZLO'), @('FileVersion', $version), @('InternalName', 'ZLO'), @('OriginalFilename', 'ZLO.exe'), @('ProductName', 'ZLO'), @('ProductVersion', $version)) {
        $words += , (New-VersionBlock $pair[0] ([Text.Encoding]::Unicode.GetBytes($pair[1] + "`0")) ($pair[1].Length + 1) 1 @())
    }
    # US English in UTF-16, said once in each half.
    $table = New-VersionBlock '040904b0' $none 0 1 $words
    $strings = New-VersionBlock 'StringFileInfo' $none 0 1 @(, $table)
    $language = New-VersionBlock 'Translation' ([byte[]](0x09, 0x04, 0xb0, 0x04)) 4 0 @()
    $vars = New-VersionBlock 'VarFileInfo' $none 0 1 @(, $language)
    , (New-VersionBlock 'VS_VERSION_INFO' $fixed.ToArray() 52 0 @($strings, $vars))
}

function Set-ZloStamp([string]$Path, [string]$Icon, [string]$Version) {
    # Subsystem in the program's header: 2 is a window, 3 a console.
    $bytes = [IO.File]::ReadAllBytes($Path)
    $pe = [BitConverter]::ToInt32($bytes, 60)
    if ([BitConverter]::ToUInt32($bytes, $pe) -ne 0x4550 -or [BitConverter]::ToUInt16($bytes, $pe + 24) -ne 0x20b) { throw "stamp: $Path is no 64-bit program" }
    $bytes[$pe + 24 + 68] = 2
    [IO.File]::WriteAllBytes($Path, $bytes)

    # An .ico is a list of pictures; in a program each is a resource of its own (3) and the list another (14), whose
    # entries end in the picture's number in place of its place in the file.
    $ico = [IO.File]::ReadAllBytes($Icon)
    $count = [BitConverter]::ToUInt16($ico, 4)
    $list = New-Object byte[] (6 + 14 * $count)
    [Array]::Copy($ico, $list, 6)
    $types = @(); $names = @(); $data = @()
    for ($i = 0; $i -lt $count; $i++) {
        $entry = 6 + 16 * $i
        [Array]::Copy($ico, $entry, $list, 6 + 14 * $i, 12)
        [BitConverter]::GetBytes([uint16]($i + 1)).CopyTo($list, 6 + 14 * $i + 12)
        $picture = New-Object byte[] ([BitConverter]::ToInt32($ico, $entry + 8))
        [Array]::Copy($ico, [BitConverter]::ToInt32($ico, $entry + 12), $picture, 0, $picture.Length)
        $types += 3; $names += $i + 1; $data += , $picture
    }
    $types += 14; $names += 1; $data += , $list
    $types += 16; $names += 1; $data += , (New-VersionResource $Version)
    [ZloStamp]::Write($Path, [int[]]$types, [int[]]$names, [byte[][]]$data)
}
