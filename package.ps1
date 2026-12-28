<#
.SYNOPSIS
Assemble the Chasm desktop app and native debugger into one installation package.
.EXAMPLE
.\package.ps1
Build dist\chasm-<revision>-windows-x64\ and its .zip archive from release binaries.
#>
[CmdletBinding()]
param(
    [string]$Version,
    [switch]$NoArchive
)
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
if (-not $root) { throw 'Run package.ps1 from the Chasm checkout.' }

$assets = @('examples\mainnet\synthetic-replay.json', 'examples\web-debugger\source-replay.json',
    'examples\web-debugger\build-info.json', 'examples\web-debugger\WorkshopVault.sol')
$skill = @('SKILL.md', 'references\quickstart.md', 'references\native-workspace.md')
$skillDir = Join-Path $root '.agents\skills\chasm-bugbounty'
$nativeDir = Join-Path $root 'native-debugger\target\release'
$workerDir = Join-Path $root 'debugger'
$desktop = Join-Path $root 'target\release\chasm.exe'

function Require-PackageInput([string]$Path, [string]$Hint) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "Missing package input: $Path. $Hint" }
}

Require-PackageInput $desktop 'Run cargo build --release --bin chasm --locked from the checkout first.'
foreach ($name in @('chasm-native.exe', 'chasm-native-worker.exe')) {
    Require-PackageInput (Join-Path $nativeDir $name) 'Build native-debugger in release mode: cargo build --release -p chasm-revm-debugger --bin chasm-native --bin chasm-native-worker --locked.'
}
foreach ($asset in $assets) {
    Require-PackageInput (Join-Path $workerDir $asset) 'The offline debugger fixtures must be present in debugger/.'
}
foreach ($file in $skill) {
    Require-PackageInput (Join-Path $skillDir $file) 'The AI skill must be present in .agents/skills/chasm-bugbounty.'
}
foreach ($file in @('install.ps1', 'uninstall.ps1', 'README.md', 'LICENSE', 'native-debugger\LICENSE')) {
    Require-PackageInput (Join-Path $root $file) 'The package includes the installer, uninstaller, README and licenses from this checkout.'
}

# The programs link the Visual C++ runtime dynamically and a fresh Windows does
# not have it, so its redistributable DLLs travel beside each program.
$runtimeNames = @('msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll')
$runtimeArch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } elseif ($env:PROCESSOR_ARCHITECTURE -eq 'x86') { 'x86' } else { 'x64' }
if ($runtimeArch -eq 'x86') { $runtimeNames = @('msvcp140.dll', 'vcruntime140.dll') }
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$runtimeDir = $null
if (Test-Path -LiteralPath $vswhere -PathType Leaf) {
    $runtimeDir = & $vswhere -products '*' -latest -find "VC\Redist\MSVC\*\$runtimeArch\Microsoft.VC*.CRT" |
        Where-Object { Test-Path -LiteralPath (Join-Path $_ 'vcruntime140.dll') -PathType Leaf } | Select-Object -Last 1
}
if (-not $runtimeDir) { throw 'Missing package input: the Visual C++ redistributable DLLs. Install the C++ build tools with their redistributable component.' }
foreach ($name in $runtimeNames) { Require-PackageInput (Join-Path $runtimeDir $name) 'The Visual C++ redistributable folder is incomplete.' }

if (-not $Version) {
    $git = Get-Command git -CommandType Application -ErrorAction SilentlyContinue
    if ($git) {
        $revision = (& git -C $root rev-parse --short HEAD 2>$null)
        if ($LASTEXITCODE -ne 0 -or -not $revision) { throw 'Could not read the checkout revision from git.' }
        $revision = ([string]$revision).Trim()
        $status = & git -C $root status --porcelain --untracked-files=no 2>$null
        $dirty = ($LASTEXITCODE -eq 0 -and $status)
        $Version = if ($dirty) { "$revision-dirty" } else { $revision }
    } else {
        $Version = 'local'
    }
}
if ($Version -notmatch '^[A-Za-z0-9._-]+$') { throw 'Version must contain only letters, digits, dot, underscore or hyphen.' }

$arch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } elseif ($env:PROCESSOR_ARCHITECTURE -eq 'x86') { 'x86' } else { 'x64' }
$platform = "windows-$arch"
$packageName = "chasm-$Version-$platform"
$dist = Join-Path $root 'dist'
function Assert-NotReparse([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Refusing to package through a linked path: $Path"
    }
}
Assert-NotReparse $dist
$packageDir = Join-Path $dist $packageName
Assert-NotReparse $packageDir
if (Test-Path -LiteralPath $packageDir) { Remove-Item -LiteralPath $packageDir -Recurse -Force }
New-Item -ItemType Directory -Path (Join-Path $packageDir 'native-debugger') -Force | Out-Null

Copy-Item -LiteralPath $desktop -Destination (Join-Path $packageDir 'chasm.exe')
foreach ($name in @('chasm-native.exe', 'chasm-native-worker.exe')) {
    Copy-Item -LiteralPath (Join-Path $nativeDir $name) -Destination (Join-Path $packageDir "native-debugger\$name")
}
foreach ($name in $runtimeNames) {
    Copy-Item -LiteralPath (Join-Path $runtimeDir $name) -Destination (Join-Path $packageDir $name)
    Copy-Item -LiteralPath (Join-Path $runtimeDir $name) -Destination (Join-Path $packageDir "native-debugger\$name")
}
foreach ($asset in $assets) {
    $target = Join-Path $packageDir (Join-Path 'debugger' $asset)
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $target) | Out-Null
    Copy-Item -LiteralPath (Join-Path $workerDir $asset) -Destination $target
}
New-Item -ItemType Directory -Force -Path (Join-Path $packageDir 'skills\chasm-bugbounty\references') | Out-Null
foreach ($file in $skill) {
    Copy-Item -LiteralPath (Join-Path $skillDir $file) -Destination (Join-Path $packageDir "skills\chasm-bugbounty\$file")
}
foreach ($file in @('install.ps1', 'uninstall.ps1', 'README.md', 'LICENSE', 'native-debugger\LICENSE')) {
    Copy-Item -LiteralPath (Join-Path $root $file) -Destination (Join-Path $packageDir $file)
}

$marker = @('chasm-install-package-v1', "platform=$platform", "revision=$Version") -join "`n"
Set-Content -LiteralPath (Join-Path $packageDir 'chasm-package.txt') -Value ($marker + "`n") -Encoding Ascii -NoNewline

$sumFiles = @('chasm.exe', 'native-debugger\chasm-native.exe', 'native-debugger\chasm-native-worker.exe') +
    @($runtimeNames | ForEach-Object { $_; "native-debugger\$_" }) + @($assets | ForEach-Object { "debugger\$_" }) +
    @($skill | ForEach-Object { "skills\chasm-bugbounty\$_" })
$sumLines = foreach ($relative in $sumFiles) {
    $hash = (Get-FileHash -LiteralPath (Join-Path $packageDir $relative) -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $($relative -replace '\\', '/')"
}
Set-Content -LiteralPath (Join-Path $packageDir 'SHA256SUMS.txt') -Value (($sumLines -join "`n") + "`n") -Encoding Ascii -NoNewline

Write-Host "Package directory: $packageDir"
if (-not $NoArchive) {
    $archive = "$packageDir.zip"
    Assert-NotReparse $archive
    if (Test-Path -LiteralPath $archive) { Remove-Item -LiteralPath $archive -Force }
    $systemTar = Join-Path $env:SystemRoot 'System32\tar.exe'
    if (Test-Path -LiteralPath $systemTar -PathType Leaf) {
        & $systemTar -a -c -f $archive -C $dist $packageName
        if ($LASTEXITCODE -ne 0) { throw 'Could not create the package zip archive with tar.exe.' }
    } else {
        Compress-Archive -LiteralPath $packageDir -DestinationPath $archive -CompressionLevel Optimal
    }
    $archiveHash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath "$archive.sha256" -Value "$archiveHash  $(Split-Path -Leaf $archive)`n" -Encoding Ascii -NoNewline
    Write-Host "Package archive:   $archive"
    Write-Host "Archive SHA256:    $archiveHash"
}
