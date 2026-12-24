# Builds the app on Windows: app\windows.ps1 [-Out FOLDER] [-FFmpeg ffmpeg.exe] [-Installer]
#
# Needs Blood 0.0.22 or later and LLVM on the path, and the C++ build tools of Visual Studio. Puts
# meetily.exe into the folder, with FFmpeg, which the app records and imports with, and Microsoft's
# C++ runtime, which the app and its engines need. -Installer makes a setup program of them beside
# the folder. That needs NSIS 3 on the path.
param([string]$Out = "$PSScriptRoot\..\build\windows", [string]$FFmpeg, [switch]$Installer)
$ErrorActionPreference = 'Stop'
$program = Join-Path (New-Item -ItemType Directory -Force $Out).FullName 'meetily.exe'
if (-not $env:BLOOD_CC) { $env:BLOOD_CC = (Get-Command clang).Source }
Push-Location "$PSScriptRoot\.."
try { blood build --release meetily.app.main -o $program } finally { Pop-Location }
if ($LASTEXITCODE) { throw 'The build failed.' }

# Packages can't ask the linker for a program without a console, so this changes that afterwards.
$bytes = [IO.File]::ReadAllBytes($program)
$header = [BitConverter]::ToInt32($bytes, 0x3C)
$bytes[$header + 0x5C] = 2
[IO.File]::WriteAllBytes($program, $bytes)

# The icon, one resource for each size and one that lists them.
Add-Type -Namespace Meetily -Name Resource -MemberDefinition @'
[DllImport("kernel32", CharSet = CharSet.Unicode, SetLastError = true)] public static extern IntPtr BeginUpdateResourceW(string file, bool delete);
[DllImport("kernel32", SetLastError = true)] public static extern bool UpdateResourceW(IntPtr update, IntPtr type, IntPtr name, ushort language, byte[] data, int size);
[DllImport("kernel32", SetLastError = true)] public static extern bool EndUpdateResourceW(IntPtr update, bool discard);
'@
$ico = [IO.File]::ReadAllBytes((Resolve-Path "$PSScriptRoot\..\..\frontend\src-tauri\icons\icon.ico"))
$count = [BitConverter]::ToUInt16($ico, 4)
$list = [Collections.Generic.List[byte]]::new([byte[]]$ico[0..5])
$update = [Meetily.Resource]::BeginUpdateResourceW($program, $false)
for ($i = 0; $i -lt $count; $i++) {
    $entry = 6 + 16 * $i
    $size = [BitConverter]::ToInt32($ico, $entry + 8)
    $from = [BitConverter]::ToInt32($ico, $entry + 12)
    $image = [byte[]]::new($size)
    [Array]::Copy($ico, $from, $image, 0, $size)
    if (-not [Meetily.Resource]::UpdateResourceW($update, 3, $i + 1, 0, $image, $size)) { throw 'Could not add the icon.' }
    $list.AddRange([byte[]]$ico[$entry..($entry + 11)])
    $list.AddRange([BitConverter]::GetBytes([uint16]($i + 1)))
}
$ok = [Meetily.Resource]::UpdateResourceW($update, 14, 1, 0, $list.ToArray(), $list.Count)
if (-not ([Meetily.Resource]::EndUpdateResourceW($update, $false) -and $ok)) { throw 'Could not add the icon.' }

if (-not $FFmpeg) { $FFmpeg = (Get-Command ffmpeg -ErrorAction SilentlyContinue).Source }
if ($FFmpeg) { Copy-Item $FFmpeg (Join-Path $Out 'ffmpeg.exe') } else { Write-Warning 'There is no ffmpeg.exe, so the app will look for one on the path.' }

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$tools = & $vswhere -latest -products * -property installationPath
$runtime = Get-ChildItem "$tools\VC\Redist\MSVC\*\x64" -Directory | Sort-Object { [version]$_.Parent.Name } | Select-Object -Last 1
foreach ($name in 'msvcp140', 'vcruntime140', 'vcruntime140_1', 'vcomp140') {
    $file = Get-ChildItem "$($runtime.FullName)\Microsoft.VC*\$name.dll" | Select-Object -First 1
    if (-not $file) { throw "There is no $name.dll to go with the app." }
    Copy-Item $file.FullName $Out
}
Write-Host "Built $program"

if ($Installer) {
    $from = (Resolve-Path $Out).Path
    $version = [regex]::Match((Get-Content -Raw "$PSScriptRoot\app.blood"), 'VERSION: str = "([\d.]+)"').Groups[1].Value
    $setup = Join-Path (Split-Path $from) "meetily-blood-$version-setup.exe"
    $list = New-TemporaryFile
    Get-ChildItem $from -File | ForEach-Object { "Delete `"`$INSTDIR\$($_.Name)`"" } | Set-Content -Encoding utf8 $list
    $icon = (Resolve-Path "$PSScriptRoot\..\..\frontend\src-tauri\icons\icon.ico").Path
    makensis /V2 "/DFROM=$from" "/DOUT=$setup" "/DVERSION=$version" "/DICON=$icon" "/DLIST=$list" "$PSScriptRoot\windows.nsi"
    $code = $LASTEXITCODE
    Remove-Item $list
    if ($code) { throw 'The installer could not be built.' }
    Write-Host "Built $setup"
}
