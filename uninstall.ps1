# Chasm uninstaller for Windows
[CmdletBinding()]
param([switch]$WorkerOnly, [switch]$DryRun)
$ErrorActionPreference = 'Stop'
$installDir = Join-Path $env:LOCALAPPDATA 'Chasm'
$binary = Join-Path $installDir 'chasm.exe'
$worker = Join-Path $installDir 'debugger'
$nativeWorker = Join-Path $installDir 'native-debugger'
if (-not $WorkerOnly) { Write-Host "Binary: $binary" }
Write-Host "Managed worker: $worker"
Write-Host "Managed native debugger: $nativeWorker"
if ($DryRun) { return }

# Windows PowerShell 5.1 can follow nested junctions during recursive removal.
function Remove-WorkerTree([string]$Path) {
    foreach ($item in Get-ChildItem -LiteralPath $Path -Force) {
        if ($item.PSIsContainer) {
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { [IO.Directory]::Delete($item.FullName) }
            else { Remove-WorkerTree $item.FullName }
        } else { Remove-Item -LiteralPath $item.FullName -Force }
    }
    [IO.Directory]::Delete($Path)
}
# A plain leaf below a junction can still point outside the intended installation.
# Reject linked ancestors before touching either worker or the desktop binary.
$current = [IO.Path]::GetFullPath($installDir)
while ($current) {
    $item = Get-Item -LiteralPath $current -Force -ErrorAction SilentlyContinue
    if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Refusing to uninstall through a linked path: $current"
    }
    $parent = [IO.Directory]::GetParent($current)
    $current = if ($parent) { $parent.FullName } else { $null }
}
$parentItem = Get-Item -LiteralPath $installDir -Force -ErrorAction SilentlyContinue
$workerItem = Get-Item -LiteralPath $worker -Force -ErrorAction SilentlyContinue
if ($workerItem) {
    $markerPath = Join-Path $worker '.chasm-installed'
    $managed = $workerItem.PSIsContainer -and -not ($workerItem.Attributes -band [IO.FileAttributes]::ReparsePoint)
    if ($managed) {
        $marker = Get-Item -LiteralPath $markerPath -Force -ErrorAction SilentlyContinue
        $managed = $marker -and -not $marker.PSIsContainer -and -not ($marker.Attributes -band [IO.FileAttributes]::ReparsePoint) -and
            $marker.Length -gt 0 -and $marker.Length -lt 64 -and (Get-Content -LiteralPath $markerPath -Raw).Trim() -ceq 'chasm-desktop-worker-v1'
    }
    if ($managed) {
        Remove-WorkerTree $worker
        Write-Host 'Removed the worker.'
    } elseif ($WorkerOnly) { throw "Not an installer-managed worker: $worker" }
    else { Write-Warning "Left unrecognized directory or link untouched: $worker" }
}
$nativeItem = Get-Item -LiteralPath $nativeWorker -Force -ErrorAction SilentlyContinue
if ($nativeItem) {
    $markerPath = Join-Path $nativeWorker '.chasm-installed'
    $managed = $nativeItem.PSIsContainer -and -not ($nativeItem.Attributes -band [IO.FileAttributes]::ReparsePoint)
    if ($managed) {
        $marker = Get-Item -LiteralPath $markerPath -Force -ErrorAction SilentlyContinue
        $managed = $marker -and -not $marker.PSIsContainer -and -not ($marker.Attributes -band [IO.FileAttributes]::ReparsePoint) -and
            $marker.Length -gt 0 -and $marker.Length -lt 64 -and (Get-Content -LiteralPath $markerPath -Raw).Trim() -ceq 'chasm-native-debugger-v1'
    }
    if ($managed) {
        Remove-WorkerTree $nativeWorker
        Write-Host 'Removed the native debugger.'
    } elseif ($WorkerOnly) { throw "Not an installer-managed native debugger: $nativeWorker" }
    else { Write-Warning "Left unrecognized directory or link untouched: $nativeWorker" }
}
if ($WorkerOnly) { return }

$binaryItem = Get-Item -LiteralPath $binary -Force -ErrorAction SilentlyContinue
if ($binaryItem) {
    if ($binaryItem.PSIsContainer -or ($binaryItem.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Refusing to remove non-regular binary: $binary"
    }
    Remove-Item -LiteralPath $binary -Force
}
# Visual C++ runtime DLLs that an installation package placed beside the binary.
foreach ($name in @('msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll')) {
    $item = Get-Item -LiteralPath (Join-Path $installDir $name) -Force -ErrorAction SilentlyContinue
    if ($item -and -not $item.PSIsContainer) { Remove-Item -LiteralPath $item.FullName -Force }
}
if ($parentItem -and -not (Get-ChildItem -LiteralPath $installDir -Force)) { [IO.Directory]::Delete($installDir) }
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (($userPath -split ';') -contains $installDir) {
    $newPath = (($userPath -split ';') | Where-Object { $_ -ne $installDir }) -join ';'
    [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
    Write-Host 'Removed Chasm from user PATH.'
}
Write-Host 'Workspace data and wallets were not touched.'
